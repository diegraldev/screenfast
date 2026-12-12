#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]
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

    init_logging();

    tracing::info!(version = env!("CARGO_PKG_VERSION"), "ScreenFast starting");
    ezdit_app::app::run();
}

/// Initialises `tracing` output.
///
/// The release Windows build runs with the `windows` subsystem, so it has no
/// console for `stderr`/`stdout` to land on. On Windows the formatted log is
/// therefore tee'd to `%LOCALAPPDATA%\ScreenFast\screenfast.log` (in addition
/// to `stderr`, which debug builds still show in their console); if the file
/// cannot be opened the writer falls back to `stderr` alone.
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    #[cfg(target_os = "windows")]
    {
        let writer = LogMakeWriter::new();
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(writer)
            .init();
    }
    #[cfg(not(target_os = "windows"))]
    {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

/// Opens `%LOCALAPPDATA%\ScreenFast\screenfast.log` for appending.
///
/// Best-effort: any failure (no `LOCALAPPDATA`, directory cannot be created,
/// file locked) yields `None` and logging falls back to `stderr`.
#[cfg(target_os = "windows")]
fn open_log_file() -> Option<std::fs::File> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    let dir = std::path::PathBuf::from(local_app_data).join("ScreenFast");
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let path = dir.join("screenfast.log");
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(file) => Some(file),
        Err(error) => {
            eprintln!("ScreenFast: could not open log file {path:?}: {error}");
            None
        }
    }
}

/// `MakeWriter` that tees every log line to the log file (when open) and to
/// `stderr`. The file is written first so a missing console on release
/// Windows can never lose a log line.
#[cfg(target_os = "windows")]
struct LogMakeWriter {
    file: Option<std::fs::File>,
}

#[cfg(target_os = "windows")]
impl LogMakeWriter {
    fn new() -> Self {
        Self {
            file: open_log_file(),
        }
    }
}

#[cfg(target_os = "windows")]
struct LogWriter {
    file: Option<std::fs::File>,
    stderr: std::io::Stderr,
}

#[cfg(target_os = "windows")]
impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(file) = self.file.as_mut() {
            // Best-effort: a failed log write must never break the app.
            let _ = file.write_all(buf);
        }
        // Best-effort: release Windows has no console behind stderr.
        let _ = self.stderr.write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
        let _ = self.stderr.flush();
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl<'a> tracing_subscriber::fmt::writer::MakeWriter<'a> for LogMakeWriter {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter {
            // `try_clone` duplicates the handle (shared file offset), so each
            // event's writer appends after the previous event's bytes.
            file: self.file.as_ref().and_then(|file| file.try_clone().ok()),
            stderr: std::io::stderr(),
        }
    }
}
