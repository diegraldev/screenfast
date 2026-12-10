#![forbid(unsafe_code)]
//! `ScreenFast` desktop application entry point: a Rune shell over the ezdit engine.
//!
//! The headless CLI (`screenfast project|media|clip|…`, `--help`, `--version`)
//! is dispatched here *before* any Rune/GPU/Wayland startup, so agent-driven
//! invocations pay zero GUI overhead. With no CLI arguments (or the Rune dev
//! flags `--snap`/`--tree`/`--script`, or a `.ezdit` bundle path) the GUI
//! launches exactly as before.

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    if ezdit_app::cli::should_run_cli(&argv) {
        std::process::exit(ezdit_app::cli::main_entry(&argv));
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    tracing::info!(version = env!("CARGO_PKG_VERSION"), "ScreenFast starting");
    ezdit_app::app::run();
}
