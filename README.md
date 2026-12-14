# tolo

Send files and folders peer to peer over [libp2p-rtc](https://github.com/free-network/libp2p-rtc).
Nothing is uploaded anywhere: the receiver downloads straight from the sender, directly or through a
relay, encrypted end to end, and resumes where it stopped.

- **Browser:** <https://free-network.github.io/tolo/>. Pick files, share the link.
- **CLI:** `tolo`, next to a running [`rtc-node`](https://github.com/free-network/libp2p-rtc#readme).

```sh
tolo send ./photos                  # prints an invite and its link
tolo recv tolo1.12D3KooW….Xy9…      # or the link; -o DIR, --force
```

`--downloads N` and `--expires 24h` limit an invite; `--long` puts the sender's addresses in it so
the first connection is faster; `--onion` sends or receives from a Tor-only identity, so the other
side never learns your IP. The sender has to keep running (or keep the tab open) until the
receivers are done.

How it works, the invite format and the wire protocol: [DESIGN.md](DESIGN.md).

## Build and test

```sh
cargo build --release                       # target/release/tolo
cargo test                                  # needs rtc-node on PATH, or RTC_NODE
cargo test --test e2e -- --ignored          # --onion over the live Tor network
cd web && npm ci && npm run dev             # the site
cd web && npx playwright test               # browser ↔ CLI end to end
```

## License

MIT, see [LICENSE](LICENSE).
