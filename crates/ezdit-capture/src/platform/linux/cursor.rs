//! Cursor telemetry from the portal's `SPA_META_Cursor`.
//!
//! The ScreenCast portal can hide the pointer from the pixels and describe its position in stream
//! metadata instead ([`CursorMetadataMode::Metadata`]). That metadata is what the recorder feeds
//! into input telemetry, so a take on a compositor that emits it gets exact cursor positions
//! without pixel analysis.
//!
//! Not every compositor emits the metadata it advertises: niri is one that asks for
//! [`CursorMetadataMode::Metadata`] and then sends buffers without the meta. In that case
//! [`CursorTelemetry::needs_vision_fallback`] reports `true` and the editor reconstructs the
//! pointer from pixels (cursor vision) rather than inventing a position.

use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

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
}

#[derive(Default)]
struct CursorState {
    mode: CursorMetadataMode,
    samples: Vec<CursorSample>,
    last: Option<(f64, f64, bool)>,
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

    /// Clears samples, the dedupe key and the mode so the next take starts empty.
    pub(crate) fn reset(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.mode = CursorMetadataMode::Unknown;
            state.samples.clear();
            state.last = None;
        }
    }

    /// Clears samples collected before recording began, keeping the negotiated mode.
    pub(crate) fn begin_take(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.samples.clear();
            state.last = None;
        }
    }

    /// Records the negotiated mode.
    pub(crate) fn set_mode(&self, mode: CursorMetadataMode) {
        if let Ok(mut state) = self.state.lock() {
            state.mode = mode;
        }
    }

    /// Appends one sample, skipping repeats of the previous position.
    pub(crate) fn push(&self, sample: CursorSample) {
        if let Ok(mut state) = self.state.lock() {
            let key = (sample.x, sample.y, sample.visible);
            if state.last == Some(key) {
                return;
            }
            state.last = Some(key);
            state.samples.push(sample);
        }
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
    fn hidden_cursor_always_asks_for_vision() {
        let telemetry = CursorTelemetry::new();
        telemetry.set_mode(CursorMetadataMode::Hidden);
        telemetry.push(sample(0.1, 0.5, 0.5, true));
        assert!(telemetry.needs_vision_fallback());
    }
}
