//! CLI ↔ CLI end to end: a relay (the DHT everyone bootstraps from) and one rtc-node per side,
//! all on loopback, with fresh identities. Needs `rtc-node` on PATH, or `RTC_NODE`.
//!
//! Shelling out on purpose: the binaries are what's under test.

use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Net {
    dir: tempfile::TempDir,
    children: Vec<Child>,
    relay: String,
}

impl Drop for Net {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if let Some(value) = check() {
            return value;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out waiting for {what}");
}

impl Net {
    fn start() -> Net {
        let mut net = Net { dir: tempfile::tempdir().unwrap(), children: Vec::new(), relay: String::new() };
        let port = free_port();
        let listen = format!("/ip4/127.0.0.1/tcp/{port}");
        net.node("relay", &["--is-relay", "--port", &port.to_string(), "--listen", &listen, "--external-addr", &listen, "--auto-relay", "false"]);
        let addrs = net.dir.path().join("relay").join("addrs");
        net.relay = until("the relay's address", || {
            let text = std::fs::read_to_string(&addrs).ok()?;
            text.lines().next().filter(|l| !l.is_empty()).map(str::to_owned)
        });
        net
    }

    /// Starts an rtc-node; returns its WebSocket URL.
    fn node(&mut self, name: &str, extra: &[&str]) -> String {
        let ws = format!("127.0.0.1:{}", free_port());
        let bin = std::env::var("RTC_NODE").unwrap_or_else(|_| "rtc-node".into());
        let mut args: Vec<String> = ["--ws-listen", &ws, "--dns", "false", "--upnp", "false", "--mdns", "false", "--nodetrust", "false"]
            .iter()
            .chain(&["--auto-update", "false", "--crash-reports", "false", "--report", "false", "--probe", "false"])
            .map(|s| s.to_string())
            .collect();
        args.extend(["--state-dir".into(), self.dir.path().join(name).display().to_string()]);
        args.extend(extra.iter().map(|s| s.to_string()));
        let child = Command::new(&bin)
            .args(&args)
            .env("RUST_LOG", std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("starting {bin}: {e} (set RTC_NODE)"));
        self.children.push(child);
        until(&format!("{name}'s node"), || TcpStream::connect(&ws).ok());
        format!("ws://{ws}")
    }

    fn user(&mut self, name: &str) -> String {
        let relay = self.relay.clone();
        self.node(name, &["--listen", "/ip4/127.0.0.1/tcp/0", "--bootstrap", &relay, "--reservations", "1"])
    }
}

/// `tolo send`, running; its invite.
fn send(node: &str, args: &[&str]) -> (Child, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tolo"))
        .args(["--node", node, "send"])
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut invite = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut invite).unwrap();
    assert!(invite.starts_with("tolo1."), "no invite: {invite:?}");
    (child, invite.trim().to_owned())
}

fn recv(node: &str, invite: &str, out: &Path, extra: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_tolo"))
        .args(["--node", node, "recv", invite, "-o"])
        .arg(out)
        .args(extra)
        .output()
        .unwrap();
    eprintln!("recv: {}", String::from_utf8_lossy(&output.stderr));
    output
}

fn wait_exit(child: &mut Child) -> bool {
    until("the sender to exit", || child.try_wait().unwrap()).success()
}

fn tree(root: &Path) -> PathBuf {
    let src = root.join("src").join("photos");
    std::fs::create_dir_all(src.join("empty-dir")).unwrap();
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("empty.txt"), "").unwrap();
    std::fs::write(src.join("sub").join("small.txt"), "hello").unwrap();
    // A few MiB of noise: many `data` messages, more than one channel window.
    let big: Vec<u8> = (0..5_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("run.sh"), "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(src.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    src
}

fn same(a: &Path, b: &Path) {
    for rel in ["empty.txt", "sub/small.txt", "big.bin", "run.sh"] {
        assert_eq!(std::fs::read(a.join(rel)).unwrap(), std::fs::read(b.join(rel)).unwrap(), "{rel}");
    }
    assert!(b.join("empty-dir").is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(std::fs::metadata(b.join("run.sh")).unwrap().permissions().mode() & 0o111, 0, "exec bit");
    }
    let leftovers: Vec<_> = walk(b).into_iter().filter(|p| p.to_string_lossy().ends_with(".tolo-part")).collect();
    assert!(leftovers.is_empty(), "part files left: {leftovers:?}");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).unwrap().flat_map(|e| {
        let path = e.unwrap().path();
        if path.is_dir() { walk(&path) } else { vec![path] }
    }).collect()
}

#[test]
fn transfers() {
    let mut net = Net::start();
    let (alice, bob, carol) = (net.user("alice"), net.user("bob"), net.user("carol"));
    let src = tree(net.dir.path());

    // Short invite: bob finds alice by peer id.
    let (mut sender, invite) = send(&alice, &[src.to_str().unwrap(), "--downloads", "2"]);
    assert!(invite.len() < 100, "{invite}");
    let out = net.dir.path().join("bob-out");
    assert!(recv(&bob, &invite, &out, &[]).status.success());
    same(&src, &out.join("photos"));

    // Again into the same place: everything is there, nothing to fetch.
    assert!(recv(&bob, &invite, &out, &[]).status.success());
    assert!(!wait_exit_soon(&mut sender), "bob counts once: one place left");

    // A wrong token is refused; a wrong id names an invite nobody shares.
    let flip = |part: &str| if part.starts_with('A') { part.replacen('A', "B", 1) } else { format!("A{}", &part[1..]) };
    let parts: Vec<&str> = invite.split('.').collect();
    for (wrong, says) in [
        (format!("{}.{}.{}.{}", parts[0], parts[1], parts[2], flip(parts[3])), "bad_token"),
        (format!("{}.{}.{}.{}", parts[0], parts[1], flip(parts[2]), parts[3]), "isn't sharing this invite"),
    ] {
        let refused = recv(&carol, &wrong, &net.dir.path().join("nothing"), &[]);
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains(says), "{wrong}");
    }

    // Carol resumes a part file, refetches a corrupt one, and needs --force over a different file.
    let out = net.dir.path().join("carol-out").join("photos");
    std::fs::create_dir_all(out.join("sub")).unwrap();
    let big = std::fs::read(src.join("big.bin")).unwrap();
    std::fs::write(out.join("big.bin.tolo-part"), &big[..1_000_000]).unwrap();
    std::fs::write(out.join("run.sh.tolo-part"), "garbage").unwrap();
    std::fs::write(out.join("sub").join("small.txt"), "different").unwrap();
    let conflict = recv(&carol, &invite, out.parent().unwrap(), &[]);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("--force"));
    assert!(recv(&carol, &invite, out.parent().unwrap(), &["--force"]).status.success());
    same(&src, &out);

    // Two downloads done: the sender stops, and the invite with it.
    assert!(wait_exit(&mut sender));
    assert!(!recv(&carol, &invite, &net.dir.path().join("late"), &[]).status.success());

    // A long invite carries the hint.
    let (mut sender, invite) = send(&alice, &[src.join("sub").join("small.txt").to_str().unwrap(), "--long"]);
    assert!(invite.contains(".rtc1."), "{invite}");
    let out = net.dir.path().join("long-out");
    assert!(recv(&bob, &invite, &out, &[]).status.success());
    assert_eq!(std::fs::read(out.join("small.txt")).unwrap(), b"hello");
    assert!(wait_exit(&mut sender));
}

#[test]
fn expires() {
    let mut net = Net::start();
    let alice = net.user("alice");
    let file = net.dir.path().join("a.txt");
    std::fs::write(&file, "a").unwrap();
    let (mut sender, _) = send(&alice, &[file.to_str().unwrap(), "--expires", "2s"]);
    assert!(wait_exit(&mut sender), "an unused invite ends when it expires");
}

fn wait_exit_soon(child: &mut Child) -> bool {
    std::thread::sleep(Duration::from_secs(2));
    child.try_wait().unwrap().is_some()
}

/// Onion-only on both ends, over the live Tor network: `cargo test --test e2e -- --ignored`.
#[test]
#[ignore]
fn onion() {
    let mut net = Net::start();
    let (alice, bob) = (net.user("alice"), net.user("bob"));
    let file = net.dir.path().join("secret.txt");
    std::fs::write(&file, "over tor").unwrap();
    let mut sender = Command::new(env!("CARGO_BIN_EXE_tolo"))
        .args(["--node", &alice, "--onion", "send", file.to_str().unwrap()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut invite = String::new();
    BufReader::new(sender.stdout.as_mut().unwrap()).read_line(&mut invite).unwrap();
    assert!(invite.contains(".rtc1."), "--onion always gives the long form: {invite}");
    let out = net.dir.path().join("out");
    // The onion service takes a few minutes to publish.
    let deadline = Instant::now() + Duration::from_secs(600);
    while !recv(&bob, invite.trim(), &out, &["--onion"]).status.success() {
        assert!(Instant::now() < deadline, "no download over Tor in 10 min");
        std::thread::sleep(Duration::from_secs(15));
    }
    assert_eq!(std::fs::read(out.join("secret.txt")).unwrap(), b"over tor");
    assert!(wait_exit(&mut sender));
}
