#![forbid(unsafe_code)]

//! Repository automation entry point.
//!
//! Run with `cargo xtask <task>`. Tasks are added by the cards that need them:
//!
//! - `generate-sfx` validates the real recorded `assets/sounds/{click,typing}.wav` (T5.2).
//! - `package` builds the platform installer (T5.1).
//! - `bundle-ffmpeg` stages the LGPL FFmpeg dynamic libraries (T5.1).

mod package;
mod sfx;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  generate-sfx    validate the real recorded assets/sounds/click.wav and typing.wav
  package         build the platform installer
  bundle-ffmpeg   stage the LGPL FFmpeg dynamic libraries
";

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

    match task.as_deref() {
        Some("generate-sfx") => {
            let dir = workspace_root().join("assets/sounds");
            sfx::generate(&dir)
                .with_context(|| format!("could not generate sounds in {}", dir.display()))
        }
        Some("package") => package::run(&rest),
        Some("bundle-ffmpeg") => package::bundle_ffmpeg_from_args(&rest),
        Some("-h" | "--help" | "help") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => {
            eprint!("{USAGE}");
            bail!("unknown xtask task `{other}`")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::USAGE;

    #[test]
    fn usage_lists_every_task() {
        for task in ["generate-sfx", "package", "bundle-ffmpeg"] {
            assert!(USAGE.contains(task), "usage is missing the `{task}` task");
        }
    }
}
