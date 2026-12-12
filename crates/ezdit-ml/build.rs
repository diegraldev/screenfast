//! macOS linker workaround for `ort-sys` CoreML (`@available`) checks.
//!
//! Prebuilt `ort-sys` (`2.0.0-rc.15`) CoreML objects reference
//! `___isPlatformVersionAtLeast`, which lives in Apple Clang's
//! `libclang_rt.osx.a`. Release LTO can strip Rust std's weak definition, so
//! link `clang_rt.osx` explicitly when targeting macOS.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let cc = std::env::var("CC").unwrap_or_else(|_| String::from("clang"));
    let Some(base) = clang_lib_dir(&cc) else {
        return;
    };
    println!("cargo:rustc-link-search=native={base}/lib/darwin");
    println!("cargo:rustc-link-lib=clang_rt.osx");
}

fn clang_lib_dir(cc: &str) -> Option<String> {
    if let Ok(output) = Command::new(cc).arg("--print-search-dirs").output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(base) = stdout
            .lines()
            .find_map(|line| line.strip_prefix("libraries: ="))
            .map(|value| value.split(':').next().unwrap_or(value).trim())
            .filter(|value| !value.is_empty())
        {
            return Some(base.to_owned());
        }
    }
    if let Ok(output) = Command::new(cc).arg("--print-resource-dir").output()
        && output.status.success()
    {
        let dir = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !dir.is_empty() {
            return Some(dir);
        }
    }
    None
}
