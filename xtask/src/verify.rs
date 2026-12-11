//! `cargo xtask verify` (alias `check`) and `cargo xtask install-hooks`.
//!
//! `verify` is the single local CI gate: formatting, clippy, the test suite and the licence and
//! advisory audit, in fail-fast order, with every step's wall-clock time printed. CI runs the
//! same commands, so a green local run means the same code should pass remotely.
//!
//! `install-hooks` points git at the committed `.githooks/` directory so the fast `pre-push`
//! gate runs `verify --quick` before anything leaves the machine.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result, bail};

/// Packages `verify --quick` tests.
///
/// These are the fast pure and automation crates: no GPU, audio device, FFmpeg or network.
pub(crate) const QUICK_PACKAGES: &[&str] = &[
    "ezdit-core",
    "ezdit-model",
    "ezdit-scene",
    "ezdit-autoedit",
    "ezdit-telemetry",
    "ezdit-editor",
    "ezdit-storage",
    "xtask",
];

/// Flags accepted by `verify`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Options {
    /// Test only [`QUICK_PACKAGES`] instead of the whole workspace.
    pub(crate) quick: bool,
    /// Skip the `cargo deny check` step.
    pub(crate) skip_deny: bool,
}

impl Options {
    /// Parses `--quick` and `--skip-deny`; any other flag is rejected.
    pub(crate) fn parse(args: &[String]) -> Result<Self> {
        let mut options = Self::default();
        for arg in args {
            match arg.as_str() {
                "--quick" => options.quick = true,
                "--skip-deny" => options.skip_deny = true,
                other => {
                    bail!("unknown verify argument `{other}`; use `--quick` and/or `--skip-deny`")
                }
            }
        }
        Ok(options)
    }
}

/// Runs the local CI gate from the workspace `root`.
pub(crate) fn run(root: &Path, options: &Options) -> Result<()> {
    let total = Instant::now();

    step("fmt", || cargo(root, &["fmt", "--all", "--check"]))?;

    step("clippy", || {
        cargo(
            root,
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "-q",
                "--",
                "-D",
                "warnings",
            ],
        )
    })?;

    let label = if options.quick {
        "tests (quick)"
    } else {
        "tests (workspace)"
    };
    step(label, || tests(root, options))?;

    if options.skip_deny {
        println!("skipping `cargo deny check` (--skip-deny)");
    } else {
        step("deny", || deny(root))?;
    }

    println!(
        "verify: all steps passed in {:.2}s",
        total.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Points git at the committed hooks and makes `.githooks/pre-push` executable.
pub(crate) fn install_hooks(root: &Path) -> Result<()> {
    let status = Command::new("git")
        .args(["config", "core.hooksPath", ".githooks"])
        .current_dir(root)
        .status()
        .context("could not run `git config core.hooksPath .githooks`")?;
    if !status.success() {
        bail!("`git config core.hooksPath .githooks` failed with {status}");
    }

    let hook = root.join(".githooks/pre-push");
    if !hook.is_file() {
        bail!(
            "`{}` is missing; the pre-push hook must be committed",
            hook.display()
        );
    }
    make_executable(&hook)?;

    println!(
        "hooks installed: core.hooksPath=.githooks, {} is executable",
        hook.display()
    );
    Ok(())
}

/// Runs one named step, printing its name first and its wall-clock time when it finishes.
fn step<T>(name: &str, action: impl FnOnce() -> Result<T>) -> Result<T> {
    println!("==> {name}");
    let started = Instant::now();
    let result = action();
    let elapsed = started.elapsed().as_secs_f64();

    match result {
        Ok(value) => {
            println!("<== {name} ok ({elapsed:.2}s)");
            Ok(value)
        }
        Err(error) => {
            eprintln!("<== {name} failed ({elapsed:.2}s)");
            Err(error)
        }
    }
}

/// Builds the argument list for the test step.
///
/// `--quick` restricts the run to [`QUICK_PACKAGES`]; otherwise the whole workspace is tested.
/// `cargo-nextest` is preferred when installed, with `cargo test` as the fallback.
fn test_args(options: &Options, nextest: bool) -> Vec<String> {
    let mut args = if nextest {
        vec!["nextest".to_owned(), "run".to_owned()]
    } else {
        vec!["test".to_owned()]
    };

    if options.quick {
        for package in QUICK_PACKAGES {
            args.push("-p".to_owned());
            args.push((*package).to_owned());
        }
    } else {
        args.push("--workspace".to_owned());
    }

    if nextest {
        args.push("--status-level".to_owned());
        args.push("fail".to_owned());
    } else {
        args.push("-q".to_owned());
    }

    args
}

/// Runs the test step for the selected scope.
fn tests(root: &Path, options: &Options) -> Result<()> {
    cargo(root, &test_args(options, on_path("cargo-nextest")))
}

/// Runs `cargo deny check`, with an actionable message when the tool is missing.
fn deny(root: &Path) -> Result<()> {
    if !on_path("cargo-deny") {
        bail!("`cargo-deny` is not on PATH; install it with `cargo install cargo-deny --locked`");
    }
    cargo(root, &["deny", "check"])
}

/// Runs cargo with `args` in `root`, inheriting stdio.
fn cargo<S: AsRef<OsStr>>(root: &Path, args: &[S]) -> Result<()> {
    let program = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    run_command(root, &program, args)
}

/// Runs `program` with `args` in `root`, failing on a non-zero exit status.
fn run_command<S: AsRef<OsStr>>(root: &Path, program: &OsStr, args: &[S]) -> Result<()> {
    let rendered = args
        .iter()
        .map(|arg| arg.as_ref().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");

    let status = Command::new(program)
        .args(args)
        .current_dir(root)
        .status()
        .with_context(|| format!("could not run `{} {rendered}`", program.to_string_lossy()))?;

    if !status.success() {
        bail!(
            "`{} {rendered}` failed with {status}",
            program.to_string_lossy()
        );
    }
    Ok(())
}

/// True when `program` names a file on `PATH` (`.exe` included for Windows).
fn on_path(program: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|dir| {
        is_file_at(&dir.join(program)) || is_file_at(&dir.join(format!("{program}.exe")))
    })
}

/// True when `path` exists and is a regular file.
fn is_file_at(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Gives `path` the standard `0755` script permissions on Unix.
#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs::metadata(path)
        .with_context(|| format!("could not read `{}`", path.display()))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .with_context(|| format!("could not make `{}` executable", path.display()))
}

/// On Windows the executable bit does not exist, so there is nothing to set.
#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_root;

    #[test]
    fn parses_flags() {
        let quick = Options::parse(&["--quick".to_owned()]).expect("--quick parses");
        assert!(quick.quick);
        assert!(!quick.skip_deny);

        let both = Options::parse(&["--quick".to_owned(), "--skip-deny".to_owned()])
            .expect("both flags parse");
        assert!(both.quick);
        assert!(both.skip_deny);

        assert!(Options::parse(&["--fast".to_owned()]).is_err());
    }

    #[test]
    fn quick_packages_are_workspace_packages() {
        let root = workspace_root();
        for package in QUICK_PACKAGES {
            let manifest = if *package == "xtask" {
                root.join("xtask/Cargo.toml")
            } else {
                root.join("crates").join(package).join("Cargo.toml")
            };
            assert!(
                manifest.is_file(),
                "{} is not a workspace package",
                manifest.display()
            );
        }
    }

    #[test]
    fn quick_tests_name_every_package() {
        let args = test_args(
            &Options {
                quick: true,
                skip_deny: false,
            },
            true,
        );
        assert_eq!(&args[..2], ["nextest", "run"]);
        assert_eq!(args.last().map(String::as_str), Some("fail"));
        assert!(args.iter().any(|arg| arg == "--status-level"));
        for package in QUICK_PACKAGES {
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "-p" && pair[1] == *package),
                "quick args omit `{package}`"
            );
        }
        assert!(!args.iter().any(|arg| arg == "--workspace"));
    }

    #[test]
    fn workspace_tests_fall_back_to_cargo_test() {
        let args = test_args(&Options::default(), false);
        assert_eq!(args.first().map(String::as_str), Some("test"));
        assert!(args.iter().any(|arg| arg == "--workspace"));
        assert!(args.iter().any(|arg| arg == "-q"));
        assert!(!args.iter().any(|arg| arg == "-p"));
    }

    #[test]
    fn unknown_program_is_not_on_path() {
        assert!(!on_path("ezdit-definitely-not-a-real-tool"));
    }

    #[test]
    fn pre_push_hook_is_committed() {
        let hook = workspace_root().join(".githooks/pre-push");
        assert!(hook.is_file(), "{} is missing", hook.display());
    }
}
