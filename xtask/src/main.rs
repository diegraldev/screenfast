#![forbid(unsafe_code)]

//! Repository automation entry point.
//!
//! Run with `cargo xtask <task>`. Tasks:
//!
//! - `generate-sfx` validates the real recorded `assets/sounds/{click,typing}.wav` (T5.2)
//!   and regenerates the synthesised countdown/camera/zoom studio sounds.
//! - `package` builds the platform installer (T5.1).
//! - `bundle-ffmpeg` stages the LGPL FFmpeg dynamic libraries (T5.1).
//! - `verify` (alias `check`) runs the local CI gate: fmt, clippy, tests, `cargo deny`.
//! - `install-hooks` makes git run `.githooks/pre-push` before every push.

mod package;
mod sfx;
mod verify;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  generate-sfx    validate recorded click/typing sounds; synthesize countdown/camera/zoom sounds
  package         build the platform installer
  bundle-ffmpeg   stage the LGPL FFmpeg dynamic libraries
  verify          run fmt, clippy, tests and `cargo deny check` (alias: check)
  install-hooks   make git run .githooks/pre-push before every push

verify:
  cargo xtask verify [--quick] [--skip-deny]
    --quick       test only the fast pure/automation crates
    --skip-deny   skip `cargo deny check`
";

/// One `cargo xtask` task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Task {
    /// Validate the bundled recorded sounds.
    GenerateSfx,
    /// Build the platform installer.
    Package,
    /// Stage the LGPL FFmpeg dynamic libraries.
    BundleFfmpeg,
    /// Run the local CI gate.
    Verify,
    /// Point git at the committed hooks.
    InstallHooks,
    /// Print the usage text.
    Help,
}

/// Maps a task name (`None` when no argument was given) to a [`Task`].
fn parse_task(task: Option<&str>) -> Result<Task> {
    match task {
        Some("generate-sfx") => Ok(Task::GenerateSfx),
        Some("package") => Ok(Task::Package),
        Some("bundle-ffmpeg") => Ok(Task::BundleFfmpeg),
        Some("verify" | "check") => Ok(Task::Verify),
        Some("install-hooks") => Ok(Task::InstallHooks),
        Some("-h" | "--help" | "help") | None => Ok(Task::Help),
        Some(other) => bail!("unknown xtask task `{other}`"),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let task = args.next();
    let rest: Vec<String> = args.collect();
    let root = workspace_root();

    let task = match parse_task(task.as_deref()) {
        Ok(task) => task,
        Err(error) => {
            eprint!("{USAGE}");
            return Err(error);
        }
    };

    match task {
        Task::GenerateSfx => {
            let dir = root.join("assets/sounds");
            sfx::generate(&dir)
                .with_context(|| format!("could not generate sounds in {}", dir.display()))
        }
        Task::Package => package::run(&rest),
        Task::BundleFfmpeg => package::bundle_ffmpeg_from_args(&rest),
        Task::Verify => verify::run(&root, &verify::Options::parse(&rest)?),
        Task::InstallHooks => verify::install_hooks(&root),
        Task::Help => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Task, USAGE, parse_task};

    #[test]
    fn usage_lists_every_task() {
        for task in [
            "generate-sfx",
            "package",
            "bundle-ffmpeg",
            "verify",
            "install-hooks",
        ] {
            assert!(USAGE.contains(task), "usage is missing the `{task}` task");
        }
        assert!(
            USAGE.contains("check"),
            "usage is missing the `check` alias"
        );
        assert!(
            USAGE.contains("--skip-deny"),
            "usage is missing the verify flags"
        );
    }

    #[test]
    fn parses_every_task() {
        for (name, task) in [
            ("generate-sfx", Task::GenerateSfx),
            ("package", Task::Package),
            ("bundle-ffmpeg", Task::BundleFfmpeg),
            ("verify", Task::Verify),
            ("check", Task::Verify),
            ("install-hooks", Task::InstallHooks),
            ("help", Task::Help),
        ] {
            assert_eq!(parse_task(Some(name)).ok(), Some(task), "parsing `{name}`");
        }

        assert_eq!(parse_task(None).ok(), Some(Task::Help));
        assert!(parse_task(Some("unknown-task")).is_err());
    }
}
