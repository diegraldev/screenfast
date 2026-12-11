# Contributing

ezdit is a local-first desktop video editor. Keep changes small, scoped and verified.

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

## Branches and PRs

- Branch from `main`: `rs-<task>-<slug>` (for example `rs-t3.2-timeline-snapping`).
- One task = one branch = one PR. Read your task card and [AGENTS.md](../AGENTS.md) first.
- Before pushing:

  ```bash
  cargo fmt --all
  cargo clippy --workspace --all-targets -- -D warnings
  cargo nextest run --workspace
  cargo deny check
  ```

- Rebase on `origin/main` before opening the PR. For `Cargo.lock` conflicts take `origin/main` and
  re-run `cargo check`.
- PR body: what / why / how verified / new dependencies with licences. Public API changes in
  `ezdit-core` or `ezdit-model` need an RFC paragraph.
- CI must be green (`ci-ok`). Reviews are advisory because agents share one account. Do **not**
  merge your own PR; the reviewer agent squash-merges.

## Code rules

- Rust 2024. Pure crates use `#![forbid(unsafe_code)]`; `unsafe` only in FFI modules with a
  `// SAFETY:` comment.
- No `unwrap`/`expect`/`panic!` outside tests. Errors are `thiserror` enums with one actionable
  sentence in `Display`; log with `tracing` and surface to the UI.
- Pure logic lives in the pure crates and has tests. Ported behaviour keeps its golden fixture in
  `fixtures/golden/`.
- Performance-sensitive code respects the budgets in AGENTS.md; a counting-allocator test guards the
  render loop and the audio callback.
- UI work is a pure `view` of state. Read `crates/ezdit-app/RUNE_API.md`; do not crawl Rune's source.

## UI checks without a display

```bash
cargo run -p ezdit -- --tree /tmp/tree.json --settle
cargo run -p ezdit -- --script /tmp/events.json --frames 60 --every 6 --strip /tmp/strip.png
cargo run -p ezdit -- --snap /tmp/ezdit.png --at 0.4 --size 1280x800
```

Prefer the element tree and scripted input over screenshots. One or two PNGs per task is the budget.

## Adding a dependency

Add it to `[workspace.dependencies]` only through the orchestrator, or to your crate's
`Cargo.toml` with `workspace = true` when the entry already exists. Note the licence and why it is
needed in the PR. GPL/AGPL is never acceptable; `cargo deny check` enforces the allow-list.
