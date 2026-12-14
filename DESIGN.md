# tolo design

tolo sends files and directories from one peer to another over
[libp2p-rtc](https://github.com/free-network/libp2p-rtc). The sender gets an invite code; whoever
has the code downloads straight from the sender, directly or through a relay, until the invite
runs out.

- **CLI:** `tolo`, in Rust. Drives the user's running `rtc-node` over its WebSocket protocol.
- **Browser:** <https://free-network.github.io/tolo/>. Runs its own node in the page with the
  browser SDK, [`@libp2p-rtc/web`](https://github.com/free-network/libp2p-rtc/tree/trunk/web).

Both can send and receive, and speak the same wire protocol to each other.

## Flow

```
sender                                                   receiver
tolo send ./photos --downloads 3
  ├ connect to rtc-node (CLI) / start in-page node (web)
  ├ hash files, register /tolo/1/<id>
  └ print invite: tolo1.<peer>.<id>.<token> ──▶ tolo recv <invite>
                                                            ├ connect to rtc-node / start node
                                                            └ open(peer, /tolo/1/<id>, {hint?})
            ◀─────────────── hello {token} ──────────────────┤
            ├─────────────── manifest ──────────────────────▶│
            ◀─────────────── get {file, offset} ─────────────┤  one file at a time
            ├─────────────── data … data ───────────────────▶│  verify BLAKE3, rename
            ◀─────────────── done ───────────────────────────┤  sender counts a download
```

The sender's tool must keep running: nothing is uploaded anywhere. libp2p-rtc picks the path
(direct, hole-punched, relayed, Tor) and keeps the channel alive across changes of path.

## Invite code

```
tolo1.<peer id>.<id>.<token>            short (default), ~92 characters
tolo1.<peer id>.<id>.<token>.<hint>     long (--long, and always with --onion), ~610 characters
```

- `peer id`: the sender's PeerId (base58, as libp2p prints it). `open` needs it, and reading it
  out of the hint would mean decoding a signed envelope.
- `id`: 8 random bytes, base64url without padding. Names the invite's protocol (see *Wire
  protocol*). Random, not derived from the token: every peer connected to the sender sees it.
- `token`: 16 random bytes, base64url without padding. Authorizes downloads of this invite. It
  never leaves the sender's process except inside the invite.
- `hint` (long form): the sender node's hint (`rtc1.…`) as `get_node_hint` / `node.hint` returns
  it. It contains dots, so it comes last: split on the first four dots only.

A short invite has the receiver's node find the sender by peer id (libp2p-rtc's gossipsub and
DHT records). Those take a few seconds to spread after the sender's node starts (longer for a
browser's), and its first ones may lack the relay circuits it gets later, so the receiver
retries `not_found` and `dial_failed` every 3 s for a minute, saying so. The hint saves that lookup, and is the
only way to reach an onion-only sender: onion-only nodes connect only over Tor, so their
records can't be relied on. `--onion` therefore always prints the long form.

As a link: `https://free-network.github.io/tolo/#<invite>`. The fragment never reaches the web
server. `tolo recv` accepts the bare code or the link.

Word codes (magic-wormhole style) would need a rendezvous record in libp2p-rtc's DHT, which
rtc-node doesn't offer to apps, and a PAKE against guessing: not planned.

The channel is authenticated end to end to the sender's PeerId (Noise / TLS, also through
relays), so the token travels in the clear inside it, and files need no extra encryption.

## Invite lifetime

The sender sets `--downloads N` (default 1) and `--expires D` (default 24h). The invite is
dead when either runs out or the sender stops; state lives only in the sender's process.

- A receiver is identified by its PeerId. The CLI's comes from rtc-node, the browser's persists in
  localStorage, so both stay the same across retries.
- A new receiver is admitted while `completed + in progress < N`. A receiver in progress that has
  had no open channel for 10 min loses its place.
- A receiver counts as done when it sends `done`. It may reconnect and resume until then, and
  download again after, without taking another place.

## Wire protocol: `/tolo/1`

One libp2p-rtc channel per download, on the invite's own protocol `/tolo/1/<id>`, `<id>` in hex.
One rtc-node registers a protocol for one session only, so a shared name would let only one
`tolo send` run per machine (and one share per tab); with the id, each invite has its own, and
opening a finished invite fails with libp2p's `unsupported_protocol`, which the receiver reports
as "not shared any more".

Registered protocols are public: identify lists them to every connected peer (relays, mesh
peers, DHT neighbours). So the id is random rather than derived from the token, and grants
nothing: `hello` still needs the token. What peers learn is that the node shares with tolo, how
many invites it has open and for how long. A derived id would also become an offline guessing
oracle if tokens were ever short (word codes).

Framing `messages` (reliable, ordered,
survives connection changes; 16 MiB per message, a window of 16 messages / 4 MiB). Each message
is one CBOR map with a `t` field.

| dir | `t` | fields |
|---|---|---|
| R→S | `hello` | `v: 1`, `token: bytes(16)` |
| S→R | `manifest` | `files: [{path, size, hash: bytes(32), exec: bool}]`, `dirs: [path]` |
| R→S | `get` | `file: index`, `offset: u64` |
| S→R | `data` | `file`, `offset`, `bytes` (256 KiB, the last one shorter) |
| R→S | `done` | |
| S→R | `error` | `code`, `message`; the sender closes the channel after it |

- `path`: relative, `/`-separated, UTF-8. `dirs` lists only empty directories.
- `hash`: BLAKE3 of the whole file, computed by the sender before it prints the invite.
- After `manifest` the receiver sends `get` for one file at a time; the sender answers with
  `data` until `size` bytes have gone. 256 KiB messages keep the 4 MiB window full. Empty files
  need no `get`.
- `done` ends the download; the sender counts it and closes.
- Error codes: `bad_token`, `expired`, `used_up`, `bad_request`, `changed` (a file's size or
  mtime differs from when it was hashed), `io`.
- A sender that receives an unknown `v` answers `error` `bad_request`. A future version is a new
  protocol name (`/tolo/2`).

The manifest must fit one message: roughly 100k files. Past that, split it into pages.

## Receiving

- **Paths are untrusted.** The receiver rejects absolute paths, empty segments, `.` and `..`,
  backslashes, drive letters, and names Windows can't create (`CON`, `NUL`, trailing dots or
  spaces, …), and refuses the whole manifest if any path fails.
- Each file is written to `<path>.tolo-part` and renamed once its BLAKE3 matches. On mismatch
  the part file is deleted and the file fetched once more from 0; a second mismatch fails the
  download.
- **Resume:** a file already at `<path>` with the manifest's size and hash is skipped. A part
  file resumes with `get` at its length. The hash check at the end catches part files left by a
  different invite.
- An existing `<path>` that differs from the manifest stops the download before anything is
  written, listing the conflicts; `--force` overwrites.
- `exec` sets the executable bit where the OS has one.
- Symlinks aren't sent (the sender skips them with a warning), nor ownership or timestamps.

## CLI

```
tolo send <path>... [--downloads N] [--expires D] [--long]   # prints the invite and the link
tolo recv <invite|link> [-o DIR] [--force]
  --node ws://127.0.0.1:7700   # rtc-node to use
  --token T                    # for an rtc-node that isn't on this machine
  --onion                      # use a Tor-only identity: the peer never learns our IP
```

- Connects to `<node>/v3` (subprotocol `libp2p-rtc.v3`), `hello` with `app: "tolo"`,
  `scopes: {protocols: ["/tolo/"]}` and `auth.fsNonce`, and answers the `fs` challenge from
  rtc-node's `auth-cookie`: no prompt, nothing stored. With `--token` it sends `auth.token`
  instead. See libp2p-rtc's PROTOCOL.md, *Version 3*.
- `--onion` asks `hello` for `regular: false, onionOnly: true`: the session gets its own
  Tor-only node, with a peer id and onion address made for it (libp2p-rtc PROTOCOL.md,
  *Version 2*). Sending, the invite's hint carries only the onion address, so the receiver never
  sees the sender's IP; the onion service takes up to a few minutes to become reachable, and
  tolo prints the invite at once and says so. Receiving, the sender never sees the receiver's
  IP. The identity is forgotten when tolo exits, so an onion receiver that restarts is a new
  receiver to the sender (it still resumes from its part files, but takes a new place in
  `--downloads`).
- Without `--onion`, the regular identity with Tor as last resort (`tor: "auto"`). An invite
  whose hint has only onion addresses is still received over Tor, but the receiver's regular
  identity reveals its addresses to the sender; tolo says so and suggests `--onion`.
- No running rtc-node: tolo exits with an error saying how to start one. It doesn't start or
  bundle one.
- Sends `data` as channel credit allows; the receiver writes as it reads, so memory stays at a
  window's worth.
- Progress on stderr; the invite and link alone on stdout, so `tolo send x | …` works.
- Runs on Linux, macOS and Windows: paths through `std::path`, part-file renames that work on
  Windows (replace the target explicitly).

## Browser

A static site built with Astro (`web/`), on GitHub Pages, TypeScript, using `@libp2p-rtc/web`.
The SDK isn't bundled: the page imports it at runtime from libp2p-rtc's site
(`https://free-network.github.io/libp2p-rtc/web/dist/index.js`), the same origin as ours, so its
wasm and proof-of-work worker load as built. `?sdk=` and `?bootstrap=` (repeatable) point it at
another build and other relays, for tests. Messages are CBOR via cbor-x (plain maps, untagged
byte strings, as ciborium writes them), hashes BLAKE3 via hash-wasm.

- `RtcNode.start()` on load; identity and known peers persist in localStorage.
- **Send:** pick files or a folder (`<input type=file multiple>`, `webkitdirectory`) or drop them.
  The page hashes them (BLAKE3, in wasm), registers the invite's protocol and shows the invite link with a
  copy button, and a "long link" switch that adds the hint. The invite lives as long as the tab.
- Both sides list the files: the sender what it picked, with sizes; the receiver the manifest,
  each file waiting, at some percent, done, or already there.
- **Receive:** opening a link with `#tolo1.…` starts the download.
  - With the File System Access API (`showDirectoryPicker`, Chromium): writes into the chosen
    directory with the same part files, resume and checks as the CLI.
  - Without it (Firefox, Safari): each file is collected in memory and saved as a download. No
    resume, and files must fit in memory. Upgrade path: stream through a service worker.
- A browser node can't listen or punch holes, so a browser on either end means a relay circuit
  (on both ends: relay to relay). Relays limit a circuit to 256 MiB and 1 h by default; the
  channel resumes on a new circuit when one ends, at the cost of relay credit, which the node
  earns and pays by itself.
- Browsers have no Tor: an invite whose hint has only onion addresses (sent with `--onion`)
  can't be received in the browser, and the page says to use the CLI.

## Repository

```
Cargo.toml, src/   the CLI
web/               the site (deployed to GitHub Pages by CI)
tests/             CLI end-to-end tests
web/e2e/           browser ↔ CLI end-to-end tests (Playwright)
.github/workflows/ci.yml   tests on every push; deploys the site from trunk
```

## Testing

- Unit tests (`cargo test`): invite parsing, the wire format, admission, path checks (hostile
  manifests), tree scanning.
- CLI ↔ CLI end to end (`tests/e2e.rs`): a relay and one rtc-node per user on loopback, fresh
  identities. A tree with an empty file, an empty directory, an executable and a 5 MB file, over
  a short and a long invite; a resumed part file and a corrupt one; a conflict without and with
  `--force`; a wrong token; the sender stopping after `--downloads` and at `--expires`. Needs
  `rtc-node` on PATH or `RTC_NODE`.
- `--onion` on both ends over the live Tor network: `cargo test --test e2e -- --ignored`.
- Browser ↔ CLI end to end with Playwright, both directions (`web/e2e/`).
- CI runs the CLI tests on Linux, macOS and Windows, and the browser tests on Linux.

## Later

- Verified partial chunks (BLAKE3/bao) instead of checking whole files at the end.
- One-to-many: libp2p-rtc's replicator streams carry one upload to many receivers, but drop
  frames for slow ones; it would need a repair path on top.
