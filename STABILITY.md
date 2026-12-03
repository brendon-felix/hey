# Stability

From 1.0, hey follows [Semantic Versioning](https://semver.org). Before 1.0, a
minor version (0.x) may break anything below, and says so in the changelog.

## Stable

Breaking one of these needs a new major version, after a deprecation warning
in an earlier minor release where that is possible.

| Interface | Rule |
| --- | --- |
| Command-line flags and exit status | Not removed or changed in meaning. |
| Slash commands | Not removed or renamed; new ones may appear. |
| Config keys in `defaults.toml` | Not removed or changed in meaning. Unknown keys are an error, so a typo is found; new keys have defaults. |
| `--json` events (`hey --json`, `hey --serve` streams) | Fields are not removed or retyped. New events and fields may appear, so readers ignore what they do not know. |
| Host/client protocol | Carries `PROTOCOL_VERSION` (header `x-hey-protocol`). Changes an older peer would misread bump it, and a host and client with different versions refuse each other, saying which to update. Peers older than the header are accepted. |
| On-disk data (conversation logs, memories, checkpoints, the token file) | A newer hey reads what an older one wrote. A format that cannot be read that way is migrated on first use, after keeping a copy. |
| Agent Skills, `AGENTS.md`, agent types | As their own specifications and the README describe them. |

## Not covered

- The look of terminal output, colours, wording of messages and notices.
- Tool names and arguments the model sees may be refined; they are not an
  interface for scripts.
- Log contents, the outline (`/outline`, Ctrl+X) and the Markdown conversation files' layout beyond the
  front matter.
- Anything the README marks experimental.

## Supported platforms

Linux, macOS and Windows on x86_64 and aarch64, built and tested in CI on the
latest stable Rust. Windows runs built-in tools through PowerShell or cmd and
has had the least use.

## Known packaging caveat

hey depends on a fork of crossterm (see `[patch.crates-io]` in `Cargo.toml`)
that backports a cursor-position fix merged upstream in
crossterm-rs/crossterm#1024 but not yet released. A `[patch]` is ignored by
`cargo install hey-rs`, which builds against crossterm 0.29.0 and can draw
the prompt on a stale row after a late terminal reply; building from the
repository or a release binary has the fix. The patch is dropped once
crossterm publishes a release containing it.
