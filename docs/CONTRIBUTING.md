# Contributing

ezdit is a local-first desktop video editor. Solo trunk-based development on `main`: small commits,
each one verified. Conventions and the definition of done live in [AGENTS.md](../AGENTS.md).

## Setup

```bash
rustup show                 # installs the pinned toolchain from rust-toolchain.toml
cargo run -p ezdit          # build and launch
```

Platform prerequisites (FFmpeg development libraries, PipeWire/Wayland, ALSA, Vulkan, Xcode or the
MSVC toolchain) are listed in the [README](../README.md#build-from-source) and in
[`.github/workflows/ci.yml`](../.github/workflows/ci.yml).

Useful tools:

```bash
rustup component add clippy rustfmt
cargo install cargo-nextest cargo-deny   # or use the CI actions
```

## Verify before pushing

```bash
cargo xtask verify           # fmt, clippy, nextest, cargo deny — the full definition of done
cargo xtask verify --quick   # fast pure-crate gate (<15 s)
cargo xtask install-hooks    # wire .githooks/pre-push to run verify --quick
```

## UI checks without a display

```bash
cargo run -p ezdit -- --tree /tmp/tree.json --settle
cargo run -p ezdit -- --script /tmp/events.json --frames 60 --every 6 --strip /tmp/strip.png
cargo run -p ezdit -- --snap /tmp/ezdit.png --at 0.4 --size 1280x800
```

Prefer the element tree and scripted input over screenshots. One or two PNGs per change is the
budget.

## Dependencies and licences

Dependencies are declared once in `[workspace.dependencies]` and consumed with `workspace = true`.
GPL/AGPL is never acceptable; `cargo deny check` (part of `cargo xtask verify`) enforces the
allow-list. See [AGENTS.md](../AGENTS.md) for the full dependency and licence policy.
