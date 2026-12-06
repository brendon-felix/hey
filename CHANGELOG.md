# Changelog

Versions follow [Semantic Versioning](https://semver.org). See
[STABILITY.md](STABILITY.md) for what counts as the public interface.

## Unreleased

- A host and its clients announce a protocol version (`x-hey-protocol`) and
  refuse one that differs, with a message saying which side to update.
  Peers from 0.4 and before announce none and are still accepted.
- CI on Linux, macOS and Windows (fmt, clippy, tests, audit), and tagged
  releases attach binaries.
- Fixed every clippy warning; `cargo clippy -- -D warnings` is clean.
- Added SECURITY.md, CONTRIBUTING.md and STABILITY.md.
- Show the full, wrapped plan before asking for approval in the terminal.
- Load up to 12 stock tool schemas directly, discover the rest on demand, and
  give built-ins priority over equivalent MCP tools.
- Preserve deferred tool arguments under strict tool schemas and keep machine
  routing out of host-only calls such as `spawn_agents`.
- Give each working subagent its own terminal preview, with its label in the
  header instead of on every activity line.
- Sync Git projects without a remote over the hey connection after explicit
  approval of the seed commit; keep host tasks in separate worktrees.
- Keep streamed previews out of interactive scrollback without hiding warnings,
  and show the latest todo list after the answer.

## 0.4.0

- Calls can name machines whose clients join a conversation after it started.
- Project discovery matches remotes across clients and merges duplicates.
- One config file serves a host and its clients: `[on.NAME]` overlays.
- Built-in tools run on Windows.
- MCP servers connect with `server/discover`, falling back to `initialize`.

Earlier versions: see the
[GitHub releases](https://github.com/brendon-felix/hey/releases).
