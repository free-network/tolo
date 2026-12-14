//! `tolo send`: hash the files, register `/tolo/1`, print the invite and serve downloads until
//! the invite runs out (DESIGN.md, *Invite lifetime*, *Wire protocol*).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, ensure, Context, Result};

use crate::invite::{Id, Invite, Token};
use crate::node::{ChanEvent, Channel, Node};
use crate::proto::{protocol, FileEntry, Msg, CHUNK, VERSION};

/// A receiver in progress without an open channel for this long loses its place.
const IDLE: Duration = Duration::from_secs(10 * 60);

pub struct Options {
    pub paths: Vec<PathBuf>,
    pub downloads: usize,
    pub expires: Duration,
    pub long: bool,
}

struct Source {
    path: PathBuf,
    entry: FileEntry,
    modified: SystemTime,
}

pub struct Share {
    files: Vec<Source>,
    dirs: Vec<String>,
}

impl Share {
    /// Walks `paths`: a file is sent under its name, a directory as itself and its contents.
    pub fn scan(paths: &[PathBuf]) -> Result<Share> {
        let mut share = Share { files: Vec::new(), dirs: Vec::new() };
        let mut top = std::collections::HashSet::new();
        for path in paths {
            let name = path.canonicalize().with_context(|| format!("{}", path.display()))?;
            let name = name.file_name().and_then(|n| n.to_str()).with_context(|| format!("{}: no usable name", path.display()))?;
            ensure!(top.insert(name.to_owned()), "two of the paths are named {name}");
            share.add(path, name.to_owned())?;
        }
        ensure!(!share.files.is_empty() || !share.dirs.is_empty(), "nothing to send");
        Ok(share)
    }

    fn add(&mut self, path: &Path, rel: String) -> Result<()> {
        let meta = std::fs::symlink_metadata(path).with_context(|| format!("{}", path.display()))?;
        if meta.is_symlink() {
            eprintln!("tolo: skipping symlink {}", path.display());
        } else if meta.is_dir() {
            let mut children: Vec<_> = std::fs::read_dir(path)?.collect::<std::io::Result<_>>()?;
            children.sort_by_key(|c| c.file_name());
            if children.is_empty() {
                self.dirs.push(rel.clone());
            }
            for child in children {
                let name = child.file_name();
                let name = name.to_str().with_context(|| format!("{}: name isn't UTF-8", child.path().display()))?;
                self.add(&child.path(), format!("{rel}/{name}"))?;
            }
        } else if meta.is_file() {
            let hash = hash_file(path)?;
            self.files.push(Source {
                path: path.to_owned(),
                entry: FileEntry { path: rel, size: meta.len(), hash: hash.as_bytes().to_vec(), exec: is_exec(&meta) },
                modified: meta.modified()?,
            });
        } else {
            eprintln!("tolo: skipping {}: not a file or directory", path.display());
        }
        Ok(())
    }

    fn manifest(&self) -> Msg {
        Msg::Manifest { files: self.files.iter().map(|f| f.entry.clone()).collect(), dirs: self.dirs.clone() }
    }

    fn total(&self) -> u64 {
        self.files.iter().map(|f| f.entry.size).sum()
    }
}

pub fn hash_file(path: &Path) -> Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(std::fs::File::open(path)?).with_context(|| format!("hashing {}", path.display()))?;
    Ok(hasher.finalize())
}

#[cfg(unix)]
fn is_exec(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_exec(_: &std::fs::Metadata) -> bool {
    false
}

/// Who may download: at most `limit` receivers, completed or in progress (DESIGN.md, *Invite
/// lifetime*). A receiver that completed may download again without taking another place.
struct Admission {
    limit: usize,
    deadline: Instant,
    completed: HashSet<String>,
    /// In progress: open channels, and since when none is open.
    active: HashMap<String, (usize, Instant)>,
}

impl Admission {
    fn admit(&mut self, peer: &str, now: Instant) -> std::result::Result<(), Msg> {
        if now >= self.deadline {
            return Err(Msg::error("expired", "this invite has expired"));
        }
        self.active.retain(|_, (open, since)| *open > 0 || now.duration_since(*since) < IDLE);
        if let Some((open, _)) = self.active.get_mut(peer) {
            *open += 1;
            return Ok(());
        }
        if !self.completed.contains(peer) && self.completed.len() + self.active.len() >= self.limit {
            return Err(Msg::error("used_up", "this invite has no downloads left"));
        }
        self.active.insert(peer.to_owned(), (1, now));
        Ok(())
    }

    fn left(&mut self, peer: &str, completed: bool, now: Instant) {
        if completed {
            self.active.remove(peer);
            self.completed.insert(peer.to_owned());
        } else if let Some((open, since)) = self.active.get_mut(peer) {
            *open -= 1;
            *since = now;
        }
    }

    fn finished(&self, now: Instant) -> bool {
        let open = self.active.values().any(|(open, _)| *open > 0);
        !open && (self.completed.len() >= self.limit || now >= self.deadline)
    }
}

pub async fn run(node_url: &str, token: Option<&str>, onion: bool, options: Options) -> Result<()> {
    ensure!(options.downloads > 0, "--downloads must be at least 1");
    eprintln!("tolo: hashing…");
    let share = Arc::new(Share::scan(&options.paths)?);
    let (node, identity, mut incoming) = Node::connect(node_url, token, onion).await?;
    let (mut id, mut secret): (Id, Token) = Default::default();
    getrandom::fill(&mut id).and_then(|()| getrandom::fill(&mut secret)).map_err(|e| anyhow::anyhow!("no OS randomness: {e}"))?;
    node.register(&protocol(&id)).await?;
    let invite = Invite { peer: identity.peer_id.clone(), id, token: secret, hint: (options.long || onion).then(|| identity.hint.clone()) };
    eprintln!(
        "tolo: sending {} files, {} bytes; {} download(s) within {}",
        share.files.len(),
        share.total(),
        options.downloads,
        humantime::format_duration(options.expires)
    );
    if onion {
        eprintln!("tolo: the onion service can take a few minutes to become reachable");
    }
    println!("{invite}");
    println!("{}", invite.link());

    let admission = Arc::new(Mutex::new(Admission {
        limit: options.downloads,
        deadline: Instant::now() + options.expires,
        completed: HashSet::new(),
        active: HashMap::new(),
    }));
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            channel = incoming.recv() => {
                let channel = channel.context("lost the connection to rtc-node")?;
                let (share, admission) = (share.clone(), admission.clone());
                tokio::spawn(async move { serve(channel, &share, &admission, &secret).await });
            }
            _ = tick.tick() => {
                let admission = admission.lock().unwrap();
                if admission.finished(Instant::now()) {
                    if admission.completed.len() >= admission.limit {
                        eprintln!("tolo: all downloads done");
                    } else {
                        eprintln!("tolo: the invite expired");
                    }
                    return Ok(());
                }
            }
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
    }
}

async fn serve(mut channel: Channel, share: &Share, admission: &Mutex<Admission>, secret: &Token) {
    let peer = channel.peer.clone();
    let mut admitted = false;
    let result = session(&mut channel, share, admission, secret, &mut admitted).await;
    let completed = matches!(result, Ok(true));
    match result {
        Ok(true) => eprintln!("tolo: {peer} finished"),
        Ok(false) => {}
        Err(e) => {
            eprintln!("tolo: {peer}: {e:#}");
            if let Some(msg) = e.downcast_ref::<Refused>() {
                let _ = channel.send(&msg.0.encode()).await;
            }
        }
    }
    channel.close().await;
    if admitted {
        admission.lock().unwrap().left(&peer, completed, Instant::now());
        if completed {
            let a = admission.lock().unwrap();
            eprintln!("tolo: {} of {} receivers done", a.completed.len(), a.limit);
        }
    }
}

/// An `error` message for the receiver.
#[derive(Debug)]
struct Refused(Msg);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Msg::Error { code, message } => write!(f, "refused: {message} ({code})"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for Refused {}

fn refuse(code: &str, message: impl Into<String>) -> anyhow::Error {
    Refused(Msg::error(code, message)).into()
}

/// Serves one channel; `Ok(true)` once the receiver sent `done`.
async fn session(channel: &mut Channel, share: &Share, admission: &Mutex<Admission>, secret: &Token, admitted: &mut bool) -> Result<bool> {
    match next(channel).await? {
        Some(Msg::Hello { v, token }) => {
            if v != VERSION {
                return Err(refuse("bad_request", format!("unsupported version {v}")));
            }
            // Constant time: the token is the only secret here.
            if token.len() != secret.len() || token.iter().zip(secret).fold(0, |acc, (a, b)| acc | (a ^ b)) != 0 {
                return Err(refuse("bad_token", "wrong invite token"));
            }
        }
        Some(_) => return Err(refuse("bad_request", "expected hello")),
        None => return Ok(false),
    }
    admission.lock().unwrap().admit(&channel.peer, Instant::now()).map_err(|m| anyhow::Error::from(Refused(m)))?;
    *admitted = true;
    eprintln!("tolo: {} connected", channel.peer);
    channel.send(&share.manifest().encode()).await?;

    loop {
        match next(channel).await? {
            Some(Msg::Get { file, offset }) => {
                let source = share.files.get(file).ok_or_else(|| refuse("bad_request", format!("no file {file}")))?;
                if offset > source.entry.size {
                    return Err(refuse("bad_request", "offset past the end of the file"));
                }
                send_file(channel, file, source, offset).await?;
            }
            Some(Msg::Done) => return Ok(true),
            Some(_) => return Err(refuse("bad_request", "expected get or done")),
            None => return Ok(false),
        }
    }
}

async fn send_file(channel: &Channel, index: usize, source: &Source, mut offset: u64) -> Result<()> {
    let changed = || refuse("changed", format!("{} changed since it was shared", source.entry.path));
    let meta = std::fs::metadata(&source.path).map_err(|e| refuse("io", e.to_string()))?;
    if meta.len() != source.entry.size || meta.modified().ok() != Some(source.modified) {
        return Err(changed());
    }
    let mut file = std::fs::File::open(&source.path).map_err(|e| refuse("io", e.to_string()))?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0; CHUNK];
    while offset < source.entry.size {
        let want = CHUNK.min((source.entry.size - offset) as usize);
        // ponytail: blocking reads on the runtime; spawn_blocking if many receivers stall each other.
        file.read_exact(&mut buf[..want]).map_err(|_| changed())?;
        let msg = Msg::Data { file: index, offset, bytes: buf[..want].to_vec() };
        channel.send(&msg.encode()).await?;
        offset += want as u64;
    }
    Ok(())
}

/// The next message, or `None` when the receiver went away.
async fn next(channel: &mut Channel) -> Result<Option<Msg>> {
    match channel.recv().await {
        Some(ChanEvent::Data(bytes)) => Msg::decode(&bytes).map(Some).map_err(|_| refuse("bad_request", "malformed message")),
        Some(ChanEvent::Eof) | None => Ok(None),
        Some(ChanEvent::Closed(None)) => Ok(None),
        Some(ChanEvent::Closed(Some(e))) => bail!("channel closed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission() {
        let t0 = Instant::now();
        let mut a = Admission { limit: 2, deadline: t0 + Duration::from_secs(3600), completed: HashSet::new(), active: HashMap::new() };
        assert!(a.admit("a", t0).is_ok());
        assert!(a.admit("a", t0).is_ok(), "the same receiver comes back");
        assert!(a.admit("b", t0).is_ok());
        assert!(a.admit("c", t0).is_err(), "two places, both taken");
        a.left("a", false, t0);
        a.left("a", false, t0);
        assert!(a.admit("c", t0 + Duration::from_secs(60)).is_err(), "a keeps its place for a while");
        assert!(a.admit("c", t0 + IDLE).is_ok(), "then loses it");
        a.left("b", true, t0);
        assert!(a.admit("d", t0).is_err(), "b completed, c in progress");
        a.left("c", true, t0);
        assert!(a.finished(t0));
        assert!(a.admit("b", t0).is_ok(), "b completed: it may fetch again");
        assert!(a.admit("d", t0).is_err());
        a.left("b", true, t0);
        assert_eq!(a.completed.len(), 2);
        let mut e = Admission { limit: 5, deadline: t0, completed: HashSet::new(), active: HashMap::new() };
        assert!(matches!(e.admit("a", t0), Err(Msg::Error { code, .. }) if code == "expired"));
    }

    #[test]
    fn scans_trees() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("photos");
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/b.txt"), "bb").unwrap();
        std::fs::write(root.join("a.txt"), "").unwrap();
        let share = Share::scan(&[root]).unwrap();
        let paths: Vec<_> = share.files.iter().map(|f| f.entry.path.as_str()).collect();
        assert_eq!(paths, ["photos/a.txt", "photos/sub/b.txt"]);
        assert_eq!(share.dirs, ["photos/empty"]);
        assert_eq!(share.files[1].entry.hash, blake3::hash(b"bb").as_bytes());
    }
}
