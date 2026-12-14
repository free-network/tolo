//! `tolo recv`: download an invite into a directory, resuming from part files (DESIGN.md,
//! *Receiving*).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};

use crate::invite::Invite;
use crate::node::{ChanEvent, Channel, Node, RtcError};
use crate::proto::{protocol, FileEntry, Msg, VERSION};
use crate::send::hash_file;

const PART: &str = ".tolo-part";
/// How long to keep looking for a sender nobody knows yet.
const FIND_FOR: Duration = Duration::from_secs(60);

pub struct Options {
    pub invite: String,
    pub out: PathBuf,
    pub force: bool,
}

/// Checks a path from the sender: relative, `/`-separated, and creatable on every OS.
pub fn safe_path(path: &str) -> Result<PathBuf> {
    const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let mut out = PathBuf::new();
    for part in path.split('/') {
        let bad = |why: &str| anyhow::anyhow!("the sender sent an unsafe path {path:?}: {why}");
        if part.is_empty() || part == "." || part == ".." {
            return Err(bad("empty, `.` or `..` segment"));
        }
        if part.chars().any(|c| c.is_control() || "\\:<>\"|?*".contains(c)) {
            return Err(bad("a character Windows can't use"));
        }
        if part.ends_with(['.', ' ']) {
            return Err(bad("ends in a dot or space"));
        }
        let stem = part.split('.').next().unwrap_or_default().to_ascii_uppercase();
        let numbered = (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit();
        if RESERVED.contains(&stem.as_str()) || numbered {
            return Err(bad("a name Windows reserves"));
        }
        if part.ends_with(PART) {
            return Err(bad("tolo's own part-file suffix"));
        }
        out.push(part);
    }
    Ok(out)
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(PART);
    PathBuf::from(name)
}

pub async fn run(node_url: &str, token: Option<&str>, onion: bool, options: Options) -> Result<()> {
    let invite = Invite::parse(&options.invite)?;
    if !onion && invite.hint.as_deref().is_some_and(onion_only) {
        eprintln!("tolo: the sender is onion-only; we reach it over Tor, but it learns our addresses. --onion avoids that.");
    }
    let (node, identity, _incoming) = Node::connect(node_url, token, onion).await?;
    eprintln!("tolo: connecting to {}…", invite.peer);
    let mut channel = open(&node, &identity, &invite).await?;
    channel.send(&Msg::Hello { v: VERSION, token: invite.token.to_vec() }.encode()).await?;
    let (files, dirs) = match next(&mut channel).await? {
        Msg::Manifest { files, dirs } => (files, dirs),
        other => bail!("expected a manifest, got {other:?}"),
    };
    download(&mut channel, &files, &dirs, &options.out, options.force).await?;
    channel.send(&Msg::Done.encode()).await?;
    channel.close().await;
    // Until the sender closes too: `done` must reach it before we go.
    while let Some(event) = channel.recv().await {
        if matches!(event, ChanEvent::Eof | ChanEvent::Closed(_)) {
            break;
        }
    }
    Ok(())
}

/// Opens the invite's channel. A sender is found through records that take a few seconds to
/// spread after its node starts, and its first ones may lack the relay circuits it gets later,
/// so `not_found` and `dial_failed` are retried for a while.
async fn open(node: &Node, identity: &crate::node::Identity, invite: &Invite) -> Result<Channel> {
    let started = Instant::now();
    loop {
        let error = match node.open(&invite.peer, &protocol(&invite.token), invite.hint.as_deref(), identity).await {
            Ok(channel) => return Ok(channel),
            Err(e) => e,
        };
        match error.downcast_ref::<RtcError>().map(|e| e.code.as_str()) {
            Some("not_found" | "dial_failed") if started.elapsed() < FIND_FOR => {
                eprintln!("tolo: can't reach the sender yet ({error:#}); trying again…");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            Some("not_found" | "dial_failed") => {
                return Err(error.context("can't reach the sender: is their tolo still running? A long invite (--long) connects faster"))
            }
            Some("unsupported_protocol") => return Err(error.context("the sender isn't sharing this invite (any more)")),
            _ => return Err(error),
        }
    }
}

async fn download(channel: &mut Channel, files: &[FileEntry], dirs: &[String], out: &Path, force: bool) -> Result<()> {
    let total: u64 = files.iter().map(|f| f.size).sum();
    eprintln!("tolo: {} files, {} bytes", files.len(), total);
    for entry in files {
        ensure!(entry.hash.len() == 32, "malformed manifest: hash of {:?}", entry.path);
    }
    let dests = files.iter().map(|f| safe_path(&f.path).map(|p| out.join(p))).collect::<Result<Vec<_>>>()?;
    let dir_dests = dirs.iter().map(|d| safe_path(d).map(|p| out.join(p))).collect::<Result<Vec<_>>>()?;

    // What's there already: the same file is skipped, a different one is a conflict.
    let mut todo = Vec::new();
    let mut conflicts = Vec::new();
    for (index, (entry, dest)) in files.iter().zip(&dests).enumerate() {
        match std::fs::symlink_metadata(dest) {
            Ok(meta) if meta.is_file() && meta.len() == entry.size && hash_file(dest)?.as_bytes()[..] == entry.hash[..] => {}
            Ok(_) if !force => conflicts.push(dest.display().to_string()),
            _ => todo.push(index),
        }
    }
    if !conflicts.is_empty() {
        bail!("these already exist and differ from what's being sent (--force overwrites):\n  {}", conflicts.join("\n  "));
    }

    for dir in &dir_dests {
        std::fs::create_dir_all(dir).with_context(|| format!("{}", dir.display()))?;
    }
    let mut progress = Progress { total, done: total - todo.iter().map(|&i| files[i].size).sum::<u64>(), shown: Instant::now() };
    for index in todo {
        fetch(channel, index, &files[index], &dests[index], &mut progress).await?;
    }
    eprintln!("tolo: done, {} bytes in {}", total, out.display());
    Ok(())
}

struct Progress {
    total: u64,
    done: u64,
    shown: Instant,
}

impl Progress {
    fn add(&mut self, n: u64) {
        self.done += n;
        if self.shown.elapsed() >= Duration::from_secs(1) {
            self.shown = Instant::now();
            eprintln!("tolo: {}%", self.done * 100 / self.total.max(1));
        }
    }
}

async fn fetch(channel: &mut Channel, index: usize, entry: &FileEntry, dest: &Path, progress: &mut Progress) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("{}", parent.display()))?;
    }
    let part = part_path(dest);
    for attempt in 0..2 {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&part).with_context(|| format!("{}", part.display()))?;
        let mut offset = file.metadata()?.len();
        if offset > entry.size {
            file.set_len(0)?;
            offset = 0;
        }
        progress.add(offset);
        if offset < entry.size {
            channel.send(&Msg::Get { file: index, offset }.encode()).await?;
        }
        while offset < entry.size {
            match next(channel).await? {
                Msg::Data { file: f, offset: o, bytes } if f == index && o == offset && o + bytes.len() as u64 <= entry.size && !bytes.is_empty() => {
                    file.write_all(&bytes)?;
                    offset += bytes.len() as u64;
                    progress.add(bytes.len() as u64);
                }
                other => bail!("unexpected message from the sender: {}", short(&other)),
            }
        }
        file.sync_all()?;
        drop(file);
        if hash_file(&part)?.as_bytes()[..] == entry.hash[..] {
            // Windows' rename doesn't replace an existing file (--force).
            if dest.exists() {
                std::fs::remove_file(dest)?;
            }
            std::fs::rename(&part, dest)?;
            set_exec(dest, entry.exec)?;
            return Ok(());
        }
        std::fs::remove_file(&part)?;
        progress.done -= entry.size;
        if attempt == 0 {
            eprintln!("tolo: {} didn't match its hash; fetching it again", entry.path);
        }
    }
    bail!("{} doesn't match its hash after fetching it twice", entry.path)
}

#[cfg(unix)]
fn set_exec(path: &Path, exec: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if exec {
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(perms.mode() | (perms.mode() & 0o444) >> 2);
        std::fs::set_permissions(path, perms)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_exec(_: &Path, _: bool) -> Result<()> {
    Ok(())
}

fn short(msg: &Msg) -> String {
    match msg {
        Msg::Data { file, offset, bytes } => format!("data for file {file} at {offset} ({} bytes)", bytes.len()),
        Msg::Error { code, message } => format!("{message} ({code})"),
        other => format!("{other:?}"),
    }
}

/// The next message; the sender's `error`s and a closed channel are errors.
async fn next(channel: &mut Channel) -> Result<Msg> {
    match channel.recv().await {
        Some(ChanEvent::Data(bytes)) => match Msg::decode(&bytes)? {
            Msg::Error { code, message } => bail!("the sender refused: {message} ({code})"),
            msg => Ok(msg),
        },
        Some(ChanEvent::Closed(Some(e))) => bail!("the channel closed: {e}"),
        _ => bail!("the sender closed the channel"),
    }
}

/// Whether a hint names only onion addresses. The hint is a signed envelope whose payload is
/// JSON with the addresses as text, so they show in the decoded bytes.
fn onion_only(hint: &str) -> bool {
    let Some(bytes) = hint.strip_prefix("rtc1.").and_then(|b| data_encoding::BASE64URL_NOPAD.decode(b.as_bytes()).ok()) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    text.contains("/onion3/") && !["/ip4/", "/ip6/", "/dns"].iter().any(|p| text.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_paths() {
        assert_eq!(safe_path("a/b c/d.txt").unwrap(), Path::new("a").join("b c").join("d.txt"));
        assert!(safe_path("cone/x").is_ok());
        assert!(safe_path("con.d/x").is_err(), "reserved with any extension");
        for bad in [
            "", "/etc/passwd", "a//b", "a/../b", "..", "./a", "a\\b", "C:/x", "a/b:c", "nul", "NUL.txt", "com1",
            "Lpt9.log", "a/b.", "a/b ", "x\u{0}y", "a.tolo-part", "a/\u{7}",
        ] {
            assert!(safe_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn onion_hints() {
        let hint = |json: &str| format!("rtc1.{}", data_encoding::BASE64URL_NOPAD.encode(json.as_bytes()));
        assert!(onion_only(&hint(r#"{"addrs":["/onion3/abc:443"]}"#)));
        assert!(!onion_only(&hint(r#"{"addrs":["/onion3/abc:443","/ip4/1.2.3.4/tcp/1"]}"#)));
        assert!(!onion_only("rtc1.!!"));
    }
}
