//! `cargo xtask package` and `cargo xtask bundle-ffmpeg`.
//!
//! Packaging is deliberately thin: `packaging/<os>.toml` is the source of truth for
//! `cargo-packager`, and this module only selects the file for the host OS and forwards
//! extra arguments. `bundle-ffmpeg` copies an LGPL shared FFmpeg build into
//! `packaging/ffmpeg/stage/` so the installer configs can pick the libraries up.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Shared-library stems that make up the LGPL FFmpeg runtime.
const FFMPEG_LIBRARIES: &[&str] = &[
    "avcodec",
    "avdevice",
    "avfilter",
    "avformat",
    "avutil",
    "swresample",
    "swscale",
];

/// Runs `cargo packager` with the config for the host operating system.
///
/// Extra `args` are forwarded verbatim, so `cargo xtask package --formats app` and
/// `cargo xtask package --out-dir dist` keep working.
pub(crate) fn run(args: &[String]) -> Result<()> {
    let config = package_config(env::consts::OS)?;
    if !config.is_file() {
        bail!(
            "packaging config `{}` is missing; run this task from the ScreenFast repository",
            config.display()
        );
    }

    let status = Command::new("cargo")
        .arg("packager")
        .arg("--config")
        .arg(&config)
        .arg("--release")
        .args(args)
        .status()
        .context(
            "could not run `cargo packager`; install it with \
             `cargo install cargo-packager --locked`",
        )?;

    if !status.success() {
        bail!("cargo-packager failed with {status}");
    }

    Ok(())
}

/// Stages the LGPL FFmpeg shared libraries for the installer configs.
pub(crate) fn bundle_ffmpeg_from_args(args: &[String]) -> Result<()> {
    let source = ffmpeg_source(args)?;
    let stage = bundle_ffmpeg(&source)?;
    println!("staged FFmpeg libraries in {}", stage.display());
    Ok(())
}

/// Returns `packaging/<os>.toml` for a [`std::env::consts::OS`] value.
fn package_config(os: &str) -> Result<PathBuf> {
    let name = match os {
        "linux" => "linux.toml",
        "macos" => "macos.toml",
        "windows" => "windows.toml",
        other => bail!("no packaging config for `{other}`"),
    };

    Ok(repo_root()?.join("packaging").join(name))
}

/// Resolves the directory passed with `--from <dir>` or `--from=<dir>`, falling back
/// to `FFMPEG_LIB_DIR`.
fn ffmpeg_source(args: &[String]) -> Result<PathBuf> {
    let mut source = env::var_os("FFMPEG_LIB_DIR").map(PathBuf::from);
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(path) = arg.strip_prefix("--from=") {
            source = Some(PathBuf::from(path));
        } else if arg == "--from" {
            let path = iter.next().context(
                "`--from` needs a directory after it, for example `--from target/ffmpeg/lib`",
            )?;
            source = Some(PathBuf::from(path));
        } else {
            bail!("unknown bundle-ffmpeg argument `{arg}`; use `--from <dir>`");
        }
    }

    source.context(
        "pass the FFmpeg library directory with `--from <dir>` or set `FFMPEG_LIB_DIR` \
         (for example the `lib` folder of an LGPL shared build)",
    )
}

/// Copies every FFmpeg shared library from `source` into `packaging/ffmpeg/stage/`.
///
/// Returns the staging directory. Existing contents are replaced so a rerun cannot
/// leave libraries from another platform behind.
pub(crate) fn bundle_ffmpeg(source: &Path) -> Result<PathBuf> {
    if !source.is_dir() {
        bail!(
            "FFmpeg library directory `{}` does not exist",
            source.display()
        );
    }

    let stage = repo_root()?.join("packaging/ffmpeg/stage");
    if stage.exists() {
        fs::remove_dir_all(&stage)
            .with_context(|| format!("could not clear `{}`", stage.display()))?;
    }
    fs::create_dir_all(&stage)
        .with_context(|| format!("could not create `{}`", stage.display()))?;

    let mut names = fs::read_dir(source)
        .with_context(|| format!("could not read `{}`", source.display()))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("could not list `{}`", source.display()))?;
    names.sort();

    let mut copied = 0_usize;
    for name in names {
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_ffmpeg_library(name) {
            continue;
        }

        let from = source.join(name);
        let to = stage.join(name);
        copy_library(&from, &to)
            .with_context(|| format!("could not stage `{}`", from.display()))?;
        copied += 1;
    }

    if copied == 0 {
        bail!(
            "no FFmpeg shared libraries found in `{}`; expected libavcodec/libavutil \
             (or avcodec-*.dll on Windows)",
            source.display()
        );
    }

    // Copy the LGPL FFmpeg executable itself when the build provides one, so
    // recording/export work on a fresh Windows install with no FFmpeg on
    // PATH (the app resolves the bundled `ffmpeg.exe` next to its own exe
    // first). On Windows the archive's `bin/` is `FFMPEG_LIB_DIR` itself; on
    // Linux/macOS the binary sits in the sibling `bin/` directory.
    let mut staged_executable = false;
    for name in ["ffmpeg.exe", "ffmpeg"] {
        let Some(from) = [Some(source.to_path_buf()), sibling_bin(source)]
            .into_iter()
            .flatten()
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
        else {
            continue;
        };
        copy_library(&from, &stage.join(name))
            .with_context(|| format!("could not stage `{}`", from.display()))?;
        staged_executable = true;
    }
    if staged_executable {
        println!("staged the FFmpeg executable in {}", stage.display());
    }

    fs::write(
        stage.join("README.txt"),
        "Shared FFmpeg libraries staged by `cargo xtask bundle-ffmpeg`.\n\
         They are dynamically linked LGPL builds (no GPL components).\n\
         Licences and the source offer are in ../THIRD_PARTY_LICENSES.md.\n",
    )
    .with_context(|| format!("could not write `{}`", stage.join("README.txt").display()))?;

    Ok(stage)
}

/// The `bin/` directory next to a library directory (`lib/`), where an
/// LGPL FFmpeg build keeps its executable. `None` when `source` has no parent.
fn sibling_bin(source: &Path) -> Option<PathBuf> {
    source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.join("bin"))
}

/// True for a shared-library file name of one of the FFmpeg libraries we ship.
fn is_ffmpeg_library(name: &str) -> bool {
    if let Some(stem) = name.strip_suffix(".dll") {
        return versioned_stem(stem, '-');
    }
    if let Some(stem) = name.strip_suffix(".dylib") {
        return versioned_stem(stem, '.');
    }
    if let Some((stem, version)) = name.split_once(".so") {
        let version = version.strip_prefix('.').unwrap_or(version);
        return ffmpeg_root(stem) && (version.is_empty() || valid_version(version));
    }
    false
}

/// Checks `libavcodec[.<version>]` / `avcodec[-<version>]` style stems.
fn versioned_stem(stem: &str, separator: char) -> bool {
    let base = stem.strip_prefix("lib").unwrap_or(stem);
    let Some(root) = base.split([separator, '.']).next() else {
        return false;
    };
    if !FFMPEG_LIBRARIES.contains(&root) {
        return false;
    }

    let Some(rest) = base[root.len()..].strip_prefix(separator) else {
        return base == root;
    };
    valid_version(rest)
}

/// True when `stem` is exactly one of `lib<ffmpeg library>` (optionally prefixed).
fn ffmpeg_root(stem: &str) -> bool {
    stem.strip_prefix("lib")
        .unwrap_or(stem)
        .split('.')
        .next()
        .is_some_and(|root| FFMPEG_LIBRARIES.contains(&root))
}

/// `61`, `59.1.100` and similar numeric soname versions.
fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Copies a library, recreating Unix symlinks (sonames) instead of duplicating files.
fn copy_library(from: &Path, to: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(from)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, to)?;
            return Ok(());
        }
        #[cfg(not(unix))]
        {
            let _ = target;
        }
    }

    fs::copy(from, to)?;
    Ok(())
}

/// Repository root, derived from this crate's manifest directory.
fn repo_root() -> Result<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .map(Path::to_path_buf)
        .context("xtask lives inside the repository, so it needs a parent directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_one_config_per_supported_os() {
        for os in ["linux", "macos", "windows"] {
            let path = package_config(os).expect("supported OS");
            assert_eq!(
                path.file_name().and_then(|name| name.to_str()),
                Some(&*format!("{os}.toml"))
            );
        }
        assert!(package_config("freebsd").is_err());
    }

    #[test]
    fn recognises_ffmpeg_shared_libraries() {
        for name in [
            "libavcodec.so.61",
            "libavcodec.so",
            "libavutil.so.59.1.0",
            "libavcodec.61.dylib",
            "avcodec-61.dll",
            "avutil-59.dll",
        ] {
            assert!(is_ffmpeg_library(name), "{name} should be staged");
        }

        for name in [
            "libavcodec.a",
            "libavcodec.so.txt",
            "ffmpeg",
            "libx264.so.164",
            "avcodec.lib",
            "README.txt",
        ] {
            assert!(!is_ffmpeg_library(name), "{name} should be ignored");
        }
    }

    #[test]
    fn parses_both_from_forms() {
        let spaced =
            ffmpeg_source(&["--from".to_owned(), "/tmp/lib".to_owned()]).expect("spaced form");
        assert_eq!(spaced, PathBuf::from("/tmp/lib"));

        let joined = ffmpeg_source(&["--from=/tmp/lib".to_owned()]).expect("joined form");
        assert_eq!(joined, PathBuf::from("/tmp/lib"));
    }

    #[test]
    fn sibling_bin_finds_the_executable_directory() {
        assert_eq!(
            sibling_bin(Path::new("/tmp/ffmpeg/lib")),
            Some(PathBuf::from("/tmp/ffmpeg/bin"))
        );
        // On Windows the library dir already is `bin/`, so the sibling is the
        // same directory again; the copy loop deduplicates naturally.
        assert_eq!(
            sibling_bin(Path::new("/tmp/ffmpeg/bin")),
            Some(PathBuf::from("/tmp/ffmpeg/bin"))
        );
        assert_eq!(sibling_bin(Path::new("lib")), None);
    }

    #[test]
    fn rejects_unknown_arguments() {
        assert!(ffmpeg_source(&["--src=/tmp/lib".to_owned()]).is_err());
    }
}
