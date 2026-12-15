# Contributing

1. Before pushing, run these checks locally: `cargo fmt --check`,
   `cargo build --locked`, `cargo test --locked`, and
   `cargo clippy --locked --all-targets -- -D warnings`.
2. Add a test for what you change. Prefer unit tests next to the code.
3. Keep commits small, with a message in the style of `git log`: a lowercase
   sentence saying what changes and why.
4. A change to the host/client protocol (`src/protocol.rs`) that an older peer
   would misread must bump `PROTOCOL_VERSION`; see [STABILITY.md](STABILITY.md).
5. Add a line under "Unreleased" in [CHANGELOG.md](CHANGELOG.md).

Report security problems as described in [SECURITY.md](SECURITY.md).
