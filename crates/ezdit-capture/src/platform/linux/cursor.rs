//! Cursor telemetry from the portal's `SPA_META_Cursor`.
//!
//! The ScreenCast portal can hide the pointer from the pixels and describe its position in stream
//! metadata instead ([`CursorMetadataMode::Metadata`]). That metadata is what the recorder feeds
//! into input telemetry, so a take on a compositor that emits it gets exact cursor positions
//! without pixel analysis.
//!
//! Not every compositor emits the metadata it advertises in every configuration
//! (niri does, since 26.04 with PipeWire >= 1.4.8 and a correctly sized meta
//! request). In that case
//! [`CursorTelemetry::needs_vision_fallback`] reports `true`, the capture thread runs the
//! cursor-vision detector on the captured pixels itself (see `pipewire_capture`), and the
//! resulting [`CursorTelemetry::vision_samples`] re-anchor the relative evdev track exactly
//! like SPA samples do. Vision hand-off stops as soon as real SPA samples arrive.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::info;

/// Which portal cursor mode the stream negotiated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CursorMetadataMode {
    /// The portal did not report a mode.
    #[default]
    Unknown,
    /// The pointer is hidden from the pixels and described by buffer metadata.
    Metadata,
    /// The pointer is hidden from the pixels and not described at all.
    Hidden,
    /// The compositor burned the pointer into the pixels.
    Embedded,
}

impl CursorMetadataMode {
    /// Returns `true` when the stream is expected to carry `SPA_META_Cursor` buffers.
    #[must_use]
    pub const fn uses_metadata(self) -> bool {
        matches!(self, Self::Metadata)
    }
}

/// One cursor position sampled from PipeWire metadata.
///
/// `x`/`y` are normalized to the captured surface (`0..=1`), which is what telemetry fusion
/// stores. `screen_x`/`screen_y` keep the absolute compositor position for diagnostics and for
/// matching against global input events.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSample {
    /// Seconds from the first captured frame.
    pub t: f64,
    /// Normalized horizontal position on the captured surface.
    pub x: f64,
    /// Normalized vertical position on the captured surface.
    pub y: f64,
    /// Absolute horizontal position in compositor pixels.
    pub screen_x: f64,
    /// Absolute vertical position in compositor pixels.
    pub screen_y: f64,
    /// Whether the buffer carried a valid cursor id; `false` means only the position was updated.
    pub visible: bool,
    /// Cursor shape when known: classified from the `SPA_META_Cursor` bitmap on
    /// metadata streams, or the vision matcher's shape on pixel-recovered
    /// samples. `None` when neither source could name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<ezdit_core::CursorShape>,
}

#[derive(Default)]
struct CursorState {
    mode: CursorMetadataMode,
    samples: Vec<CursorSample>,
    vision: Vec<CursorSample>,
    last: Option<(f64, f64, bool, Option<ezdit_core::CursorShape>)>,
    last_vision: Option<(f64, f64, Option<ezdit_core::CursorShape>)>,
}

/// A cloneable handle to the cursor samples collected during a take.
///
/// The capture thread writes; the shell keeps a handle and reads after `stop`, or polls during
/// the take to preview the pointer overlay.
#[derive(Clone, Default)]
pub struct CursorTelemetry {
    state: Arc<Mutex<CursorState>>,
}

impl CursorTelemetry {
    /// Creates an empty collector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears samples, the dedupe keys and the mode so the next take starts empty.
    pub(crate) fn reset(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.mode = CursorMetadataMode::Unknown;
            state.samples.clear();
            state.vision.clear();
            state.last = None;
            state.last_vision = None;
        }
    }

    /// Clears samples collected before recording began, keeping the negotiated mode.
    pub(crate) fn begin_take(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.samples.clear();
            state.vision.clear();
            state.last = None;
            state.last_vision = None;
        }
    }

    /// Records the negotiated mode.
    pub(crate) fn set_mode(&self, mode: CursorMetadataMode) {
        if let Ok(mut state) = self.state.lock() {
            state.mode = mode;
        }
    }

    /// Appends one sample, skipping repeats of the previous position and shape.
    pub(crate) fn push(&self, sample: CursorSample) {
        if let Ok(mut state) = self.state.lock() {
            let key = (sample.x, sample.y, sample.visible, sample.shape);
            if state.last == Some(key) {
                return;
            }
            state.last = Some(key);
            state.samples.push(sample);
        }
    }

    /// Appends one cursor-vision detection, skipping repeats of the previous position and shape.
    pub(crate) fn push_vision(&self, sample: CursorSample) {
        if let Ok(mut state) = self.state.lock() {
            let key = (sample.x, sample.y, sample.shape);
            if state.last_vision == Some(key) {
                return;
            }
            state.last_vision = Some(key);
            state.vision.push(sample);
        }
    }

    /// Copies the cursor-vision detections collected so far without clearing them.
    #[must_use]
    pub fn vision_samples(&self) -> Vec<CursorSample> {
        self.state
            .lock()
            .map_or_else(|_| Vec::new(), |state| state.vision.clone())
    }

    /// The most recent cursor-vision detection, for erasing the burned-in native cursor
    /// from following frames at capture time.
    #[must_use]
    pub fn latest_vision(&self) -> Option<CursorSample> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.vision.last().copied())
    }

    /// Returns `true` once at least one SPA metadata sample has arrived.
    ///
    /// The vision hand-off in the capture thread keys off this: vision runs only while the
    /// compositor has sent no metadata at all.
    #[must_use]
    pub fn has_samples(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| !state.samples.is_empty())
    }

    /// Returns the negotiated cursor mode.
    #[must_use]
    pub fn mode(&self) -> CursorMetadataMode {
        self.state
            .lock()
            .map_or(CursorMetadataMode::Unknown, |state| state.mode)
    }

    /// Copies every sample collected so far without clearing it.
    #[must_use]
    pub fn samples(&self) -> Vec<CursorSample> {
        self.state
            .lock()
            .map_or_else(|_| Vec::new(), |state| state.samples.clone())
    }

    /// Removes and returns every sample collected so far.
    #[must_use]
    pub fn take(&self) -> Vec<CursorSample> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |mut state| std::mem::take(&mut state.samples),
        )
    }

    /// Returns `true` when the take needs pixel-based cursor recovery.
    ///
    /// That is the case when metadata was not negotiated, or when it was negotiated but the
    /// compositor never sent a sample (niri does this today).
    #[must_use]
    pub fn needs_vision_fallback(&self) -> bool {
        match self.state.lock() {
            Ok(state) => !state.mode.uses_metadata() || state.samples.is_empty(),
            Err(_) => true,
        }
    }
}

/// Normalizes a stream-relative cursor position to `0..=1` on the captured surface.
///
/// Returns `None` when the portal has not reported a surface size yet.
pub(crate) fn normalize(
    position: (i32, i32),
    origin: (i32, i32),
    size: (i32, i32),
) -> Option<(f64, f64, f64, f64)> {
    if size.0 <= 0 || size.1 <= 0 {
        return None;
    }
    let screen_x = f64::from(position.0) + f64::from(origin.0);
    let screen_y = f64::from(position.1) + f64::from(origin.1);
    let x = (screen_x - f64::from(origin.0)) / f64::from(size.0);
    let y = (screen_y - f64::from(origin.1)) / f64::from(size.1);
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0), screen_x, screen_y))
}

/// Icon-theme roots searched for `<theme>/cursors`, in Xcursor lookup order:
/// `$XCURSOR_PATH` first, then the per-user and system icon directories.
fn cursor_theme_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(path) = std::env::var("XCURSOR_PATH") {
        roots.extend(
            path.split(':')
                .filter(|entry| !entry.is_empty())
                .map(PathBuf::from),
        );
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        roots.push(home.join(".icons"));
        roots.push(home.join(".local/share/icons"));
    }
    roots.push(PathBuf::from("/usr/share/icons"));
    roots.push(PathBuf::from("/usr/local/share/icons"));
    roots
}

/// Reads `gtk-cursor-theme-name` from a GTK settings.ini, if present.
fn gtk_cursor_theme_name(settings: &Path) -> Option<String> {
    let text = std::fs::read_to_string(settings).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("gtk-cursor-theme-name=") {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// Falls back to `gsettings` for the GNOME cursor theme. Best-effort: any
/// failure (no gsettings, no schema) yields `None`.
fn gsettings_cursor_theme_name() -> Option<String> {
    let output = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "cursor-theme"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout);
    let value = value.trim().trim_matches('\'').trim_matches('"');
    (!value.is_empty()).then(|| value.to_owned())
}

/// The active cursor theme name: `$XCURSOR_THEME`, then the GTK settings,
/// then gsettings, then the conventional `default` theme (which itself
/// inherits the real theme — see [`resolve_cursor_dir`]).
fn active_cursor_theme_name() -> String {
    if let Ok(theme) = std::env::var("XCURSOR_THEME") {
        let theme = theme.trim();
        if !theme.is_empty() {
            return theme.to_owned();
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        for version in ["gtk-3.0", "gtk-4.0"] {
            if let Some(theme) =
                gtk_cursor_theme_name(&home.join(".config").join(version).join("settings.ini"))
            {
                return theme;
            }
        }
    }
    gsettings_cursor_theme_name().unwrap_or_else(|| "default".to_owned())
}

/// Reads the `Inherits=` parent theme from an `index.theme`, if any.
fn inherited_cursor_theme(index_theme: &Path) -> Option<String> {
    let text = std::fs::read_to_string(index_theme).ok()?;
    for line in text.lines() {
        if let Some(value) = line.trim().strip_prefix("Inherits=") {
            let parent = value.trim().split(',').next().unwrap_or("").trim();
            if !parent.is_empty() {
                return Some(parent.to_owned());
            }
        }
    }
    None
}

/// Finds `<theme>/cursors` under `roots`, following one `Inherits=` hop (the
/// `default` theme is usually just a pointer at the real one).
fn resolve_cursor_dir(theme: &str, roots: &[PathBuf], depth: u32) -> Option<PathBuf> {
    for root in roots {
        let dir = root.join(theme).join("cursors");
        if dir.is_dir() {
            return Some(dir);
        }
    }
    if depth == 0 {
        return None;
    }
    for root in roots {
        if let Some(parent) = inherited_cursor_theme(&root.join(theme).join("index.theme"))
            && let Some(dir) = resolve_cursor_dir(&parent, roots, depth - 1)
        {
            return Some(dir);
        }
    }
    None
}

/// Preferred Xcursor nominal size from `$XCURSOR_SIZE`, defaulting to 24.
fn preferred_cursor_size() -> u32 {
    std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|size| (8..=256).contains(size))
        .unwrap_or(24)
}

/// Loads and deduplicates every cursor shape in one theme `cursors/` directory:
/// known names first (so symlinked groups keep their canonical name), then the
/// rest of the directory in sorted order. Follows symlinks via `fs::read`;
/// unreadable or non-Xcursor entries are skipped.
fn load_cursor_bank_from_dir(
    dir: &Path,
    preferred_size: u32,
) -> Option<Arc<ezdit_telemetry::TemplateBank>> {
    const PRIORITY: &[&str] = ezdit_telemetry::CURSOR_NAME_PRIORITY;
    let entries = std::fs::read_dir(dir).ok()?;
    let mut present: HashSet<String> = HashSet::new();
    for entry in entries.flatten() {
        present.insert(entry.file_name().to_string_lossy().into_owned());
    }
    let mut ordered: Vec<String> = PRIORITY
        .iter()
        .filter(|name| present.contains(**name))
        .map(|name| (*name).to_owned())
        .collect();
    let mut rest: Vec<String> = present
        .into_iter()
        .filter(|name| !PRIORITY.contains(&name.as_str()))
        .collect();
    rest.sort();
    ordered.extend(rest);
    ordered.truncate(256);
    let mut files = Vec::new();
    for name in ordered {
        let path = dir.join(&name);
        if let Ok(metadata) = std::fs::metadata(&path) {
            if !metadata.is_file() || metadata.len() > 32 * 1024 * 1024 {
                continue;
            }
        } else {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            files.push((name, bytes));
        }
    }
    let bank = ezdit_telemetry::TemplateBank::from_files(files, preferred_size);
    (!bank.is_empty()).then(|| Arc::new(bank))
}

/// Loads the deduplicated template bank for the system's active Xcursor theme
/// (all shapes: arrow, I-beam, hands, resize arrows, move, crosshair, busy…),
/// for use by the cursor-vision detector's native-cursor erasure. `None` when
/// no theme is installed; the detector then falls back to built-in silhouettes.
#[must_use]
pub(crate) fn load_system_cursor_bank() -> Option<Arc<ezdit_telemetry::TemplateBank>> {
    let theme = active_cursor_theme_name();
    let roots = cursor_theme_roots();
    let dir = resolve_cursor_dir(&theme, &roots, 1)?;
    let bank = load_cursor_bank_from_dir(&dir, preferred_cursor_size())?;
    info!(
        theme = %theme,
        unique_shapes = bank.len(),
        "loaded Xcursor template bank for native cursor erasure"
    );
    Some(bank)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: f64, x: f64, y: f64, visible: bool) -> CursorSample {
        CursorSample {
            t,
            x,
            y,
            screen_x: x * 100.0,
            screen_y: y * 100.0,
            visible,
            shape: None,
        }
    }

    #[test]
    fn normalizes_relative_to_the_stream_origin() {
        let (x, y, screen_x, screen_y) =
            normalize((960, 540), (-1920, 0), (1920, 1080)).expect("valid size");
        assert!((x - 0.5).abs() < 1e-9);
        assert!((y - 0.5).abs() < 1e-9);
        assert!((screen_x - -960.0).abs() < 1e-9);
        assert!((screen_y - 540.0).abs() < 1e-9);
    }

    #[test]
    fn normalization_clamps_outside_points() {
        let (x, y, _, _) = normalize((-40, 2000), (0, 0), (1920, 1080)).expect("valid size");
        assert!((x - 0.0).abs() < 1e-9);
        assert!((y - 1.0).abs() < 1e-9);
    }

    #[test]
    fn missing_size_has_no_normalized_position() {
        assert!(normalize((10, 10), (0, 0), (0, 0)).is_none());
    }

    #[test]
    fn duplicate_positions_are_collapsed() {
        let telemetry = CursorTelemetry::new();
        telemetry.push(sample(0.1, 0.5, 0.5, true));
        telemetry.push(sample(0.2, 0.5, 0.5, true));
        telemetry.push(sample(0.3, 0.6, 0.5, true));
        assert_eq!(telemetry.samples().len(), 2);
        assert_eq!(telemetry.take().len(), 2);
        assert!(telemetry.samples().is_empty());
    }

    #[test]
    fn advertised_metadata_without_samples_asks_for_vision() {
        let telemetry = CursorTelemetry::new();
        telemetry.set_mode(CursorMetadataMode::Metadata);
        assert!(telemetry.needs_vision_fallback());
        telemetry.push(sample(0.1, 0.5, 0.5, true));
        assert!(!telemetry.needs_vision_fallback());
    }

    #[test]
    fn vision_samples_are_stored_separately_and_deduped() {
        let telemetry = CursorTelemetry::new();
        telemetry.set_mode(CursorMetadataMode::Metadata);
        assert!(!telemetry.has_samples());
        telemetry.push_vision(sample(0.1, 0.25, 0.5, true));
        telemetry.push_vision(sample(0.2, 0.25, 0.5, true));
        telemetry.push_vision(sample(0.3, 0.75, 0.5, true));
        assert_eq!(telemetry.vision_samples().len(), 2);
        assert!(telemetry.samples().is_empty());
        assert!(!telemetry.has_samples());
        // A fresh take clears vision detections but keeps the negotiated mode.
        telemetry.begin_take();
        assert!(telemetry.vision_samples().is_empty());
        assert_eq!(telemetry.mode(), CursorMetadataMode::Metadata);
        telemetry.push(sample(0.1, 0.5, 0.5, true));
        assert!(telemetry.has_samples());
    }

    fn synthetic_xcursor(pixels: &[u32; 4], xhot: u32, yhot: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"Xcur");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&0xfffd_0002_u32.to_le_bytes());
        out.extend_from_slice(&24_u32.to_le_bytes());
        out.extend_from_slice(&(16 + 12_u32).to_le_bytes());
        out.extend_from_slice(&36_u32.to_le_bytes());
        out.extend_from_slice(&0xfffd_0002_u32.to_le_bytes());
        out.extend_from_slice(&24_u32.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&2_u32.to_le_bytes());
        out.extend_from_slice(&2_u32.to_le_bytes());
        out.extend_from_slice(&xhot.to_le_bytes());
        out.extend_from_slice(&yhot.to_le_bytes());
        out.extend_from_slice(&50_u32.to_le_bytes());
        for pixel in pixels {
            out.extend_from_slice(&pixel.to_le_bytes());
        }
        out
    }

    #[test]
    fn theme_dir_loads_all_shapes_and_dedupes_symlink_aliases() {
        let dir =
            std::env::temp_dir().join(format!("ezdit-cursor-theme-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("theme dir");
        let arrow = synthetic_xcursor(&[0xffff_ffff, 0xff00_0000, 0xffff_ffff, 0], 0, 0);
        let text = synthetic_xcursor(&[0xff00_0000, 0xffff_ffff, 0, 0xffff_ffff], 1, 1);
        std::fs::write(dir.join("left_ptr"), &arrow).expect("write");
        std::fs::write(dir.join("xterm"), &text).expect("write");
        std::fs::write(dir.join("junk"), b"not a cursor").expect("write");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("left_ptr", dir.join("default")).expect("symlink default");
            std::os::unix::fs::symlink("left_ptr", dir.join("arrow")).expect("symlink arrow");
            std::os::unix::fs::symlink("xterm", dir.join("text")).expect("symlink text");
        }
        let bank = load_cursor_bank_from_dir(&dir, 24).expect("bank loads");
        // left_ptr/default/arrow collapse to one; xterm/text to one; junk skipped.
        assert_eq!(bank.len(), 2, "names: {:?}", bank.names());
        assert!(bank.names().contains(&"left_ptr"));
        assert!(bank.names().contains(&"xterm"));
        let text_image = bank
            .names()
            .iter()
            .position(|name| *name == "xterm")
            .and_then(|index| bank.image(index))
            .expect("xterm image");
        assert_eq!((text_image.xhot, text_image.yhot), (1, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_theme_bank_loads_many_unique_shapes_when_present() {
        // On a desktop with an installed theme (this dev machine: Bibata) the
        // loader must surface the full shape set, deduplicated. On a bare CI
        // runner with no theme it returns None and the built-ins take over.
        if let Some(bank) = load_system_cursor_bank() {
            assert!(bank.len() >= 20, "unique shapes: {}", bank.len());
            let names = bank.names();
            assert!(
                names
                    .iter()
                    .any(|name| ["left_ptr", "default", "arrow"].contains(name))
            );
            assert!(
                names
                    .iter()
                    .any(|name| ["xterm", "text", "ibeam"].contains(name))
            );
        }
    }

    #[test]
    fn hidden_cursor_always_asks_for_vision() {
        let telemetry = CursorTelemetry::new();
        telemetry.set_mode(CursorMetadataMode::Hidden);
        telemetry.push(sample(0.1, 0.5, 0.5, true));
        assert!(telemetry.needs_vision_fallback());
    }
}
