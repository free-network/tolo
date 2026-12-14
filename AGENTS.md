# tolo — agent instructions

Rules for any AI agent (Claude Code, Codex, Copilot, …) working in this repository.

## DESIGN.md stays current with the code

[`DESIGN.md`](DESIGN.md) describes how tolo works: the invite format, invite lifetime, the
`/tolo/1` wire protocol, receiving rules, the CLI and the browser app. A change that alters any
of those updates DESIGN.md in the *same* change. Where DESIGN.md and the code disagree, the code
wins: fix the doc.

The CLI (Rust) and the browser app (TypeScript) implement the wire protocol separately, so a
protocol change lands in both, with DESIGN.md, in one change.

## Upstream

tolo is built on [libp2p-rtc](https://github.com/free-network/libp2p-rtc): its `PROTOCOL.md`
specifies rtc-node's client protocol the CLI speaks, and `web/README.md` the browser SDK. Check
behaviour there rather than guessing.
