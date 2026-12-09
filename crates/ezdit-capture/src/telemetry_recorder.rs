//! Telemetry recording: global input events, HUD rectangles and the finished track.
//!
//! The platform seam is [`InputBackend`]; this module adapts it to the recorder-facing
//! [`TelemetryProvider`] trait, rebases timestamps onto the take clock and drops events while the
//! take is paused. HUD rectangles are tracked sparsely (on movement or a one-second heartbeat) and
//! normalised into the captured surface for the editor's mask.

use crate::state::Clock;
use crate::{
    CaptureError, CaptureSurface, PipRectSample, RecorderPhase, TelemetryProvider,
    TelemetryProviderContext,
};
use ezdit_core::{CursorShape, TelemetryEvent, TelemetryRect, TelemetrySource, TelemetryTrack};
use ezdit_input::{InputBackend, InputEvent};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Requested HUD window width.
pub const HUD_WIDTH: f64 = 300.0;
/// Requested HUD window height.
pub const HUD_HEIGHT: f64 = 44.0;
/// Collapsed HUD width.
pub const HUD_COLLAPSED_WIDTH: f64 = 288.0;
/// Collapsed HUD height.
pub const HUD_COLLAPSED_HEIGHT: f64 = 40.0;
/// Dot mode width.
pub const HUD_DOT_WIDTH: f64 = 64.0;
/// Dot mode height.
pub const HUD_DOT_HEIGHT: f64 = 64.0;
/// Expanded HUD widths must stay inside this band.
pub const HUD_MIN_WIDTH: f64 = 280.0;
/// Expanded HUD widths must stay inside this band.
pub const HUD_MAX_WIDTH: f64 = 320.0;
/// A taller window is not a HUD.
pub const HUD_MAX_HEIGHT: f64 = 96.0;

/// The coordinate space of a raw HUD rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HudRectSpace {
    /// Virtual-desktop physical pixels.
    Screen,
    /// Viewport pixels.
    Viewport,
}

/// A HUD window position sample before normalisation.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudRect {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub space: HudRectSpace,
    pub collapsed: bool,
}

/// Origin and size of the captured surface in a rectangle's own space.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudRectMapping {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
}

/// Limits for the HUD position history.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudRectTrackerOptions {
    /// Re-record an unchanged rectangle at least this often, in seconds.
    pub heartbeat_seconds: f64,
    /// Ignore sub-pixel / no-op movement, in pixels.
    pub min_delta_px: f64,
}

impl Default for HudRectTrackerOptions {
    fn default() -> Self {
        Self {
            heartbeat_seconds: 1.0,
            min_delta_px: 2.0,
        }
    }
}

/// Keeps the panel's position history small: sample on real movement or once per heartbeat.
#[derive(Clone, Debug)]
pub struct HudRectTracker {
    rects: Vec<HudRect>,
    last: Option<HudRect>,
    heartbeat: f64,
    min_delta: f64,
}

impl HudRectTracker {
    /// Creates a tracker with the given limits.
    #[must_use]
    pub fn new(options: HudRectTrackerOptions) -> Self {
        Self {
            rects: Vec::new(),
            last: None,
            heartbeat: options.heartbeat_seconds.max(0.0),
            min_delta: options.min_delta_px.max(0.0),
        }
    }

    /// Records one sample; returns `true` when it was kept.
    pub fn sample(&mut self, rect: HudRect) -> bool {
        let changed = match self.last {
            None => true,
            Some(last) => {
                last.space != rect.space
                    || last.collapsed != rect.collapsed
                    || (rect.x - last.x).abs() >= self.min_delta
                    || (rect.y - last.y).abs() >= self.min_delta
                    || (rect.w - last.w).abs() >= self.min_delta
                    || (rect.h - last.h).abs() >= self.min_delta
            }
        };
        let due = match self.last {
            None => true,
            Some(last) => rect.t - last.t >= self.heartbeat,
        };
        if !changed && !due {
            return false;
        }
        self.rects.push(rect);
        self.last = Some(rect);
        true
    }

    /// Returns the kept samples.
    #[must_use]
    pub fn samples(&self) -> &[HudRect] {
        &self.rects
    }

    /// Drops every sample and resets the movement baseline.
    pub fn clear(&mut self) {
        self.rects.clear();
        self.last = None;
    }
}

impl Default for HudRectTracker {
    fn default() -> Self {
        Self::new(HudRectTrackerOptions::default())
    }
}

/// Did the compositor give the panel a normal HUD-sized window?
#[must_use]
pub fn is_tiled_hud_size(width: f64, height: f64) -> bool {
    if width <= 0.0 || height <= 0.0 {
        return true;
    }
    width > HUD_MAX_WIDTH + 40.0 || height > HUD_MAX_HEIGHT + 40.0
}

/// Is this window inside the compact band (including the dot and small slack)?
#[must_use]
pub fn is_compact_hud_size(width: f64, height: f64, slack: f64) -> bool {
    let dot = width <= HUD_DOT_WIDTH + slack && height <= HUD_DOT_HEIGHT + slack;
    if dot {
        return true;
    }
    width >= HUD_MIN_WIDTH - slack
        && width <= HUD_MAX_WIDTH + slack
        && height <= HUD_MAX_HEIGHT + slack
}

/// Bottom-right placement inside a monitor.
#[must_use]
pub fn hud_position(width: f64, height: f64, screen: HudRectMapping, margin: f64) -> (f64, f64) {
    (
        (screen.origin_x + screen.width - width - margin).max(screen.origin_x),
        (screen.origin_y + screen.height - height - margin).max(screen.origin_y),
    )
}

/// Guards against platforms that report a fake full-screen PiP rectangle.
#[must_use]
pub fn is_plausible_hud_rect(width: f64, height: f64, screen: HudRectMapping) -> bool {
    if width <= 0.0 || height <= 0.0 {
        return false;
    }
    if screen.width <= 0.0 || screen.height <= 0.0 {
        return true;
    }
    !(width > screen.width * 0.6 && height > screen.height * 0.6)
}

/// Normalises raw rectangles into the canonical `0..1` telemetry space.
#[must_use]
pub fn normalize_hud_rects(rects: &[HudRect], mapping: HudRectMapping) -> Vec<TelemetryRect> {
    let width = mapping.width.max(1.0);
    let height = mapping.height.max(1.0);
    rects
        .iter()
        .map(|rect| TelemetryRect {
            t: rect.t,
            x: (rect.x - mapping.origin_x) / width,
            y: (rect.y - mapping.origin_y) / height,
            w: rect.w / width,
            h: rect.h / height,
        })
        .collect()
}

/// Screen-space samples for [`crate::RecordingResult::pip_rects`].
#[must_use]
pub fn pip_rects_from_samples(rects: &[HudRect]) -> Vec<PipRectSample> {
    rects
        .iter()
        .filter(|rect| rect.space == HudRectSpace::Screen)
        .map(|rect| PipRectSample {
            t: rect.t,
            screen_x: rect.x,
            screen_y: rect.y,
            width: rect.w,
            height: rect.h,
            collapsed: rect.collapsed,
        })
        .collect()
}

struct InputCollector {
    width: f64,
    height: f64,
    /// Backend timestamp of the first accepted event; every event is measured from it.
    baseline: Option<f64>,
    /// Seconds spent paused before the current event. Backend timestamps keep running while
    /// collection is paused, but the recorded video timeline excludes paused spans, so they are
    /// subtracted here to keep input and frames on the same clock.
    paused_total: f64,
    last: (f64, f64),
    events: Vec<TelemetryEvent>,
}

impl InputCollector {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width: f64::from(width.max(1)),
            height: f64::from(height.max(1)),
            baseline: None,
            paused_total: 0.0,
            last: (0.5, 0.5),
            events: Vec::new(),
        }
    }

    /// Rescales every stored normalized position onto a new surface size.
    ///
    /// The collector starts with a nominal 1920x1080 surface before the first captured frame
    /// reveals the real (possibly window-sized) one; without this, relative pointer integration
    /// divides by the wrong dimensions and the whole track is scaled/offset.
    fn resize(&mut self, width: u32, height: u32) {
        let new_width = f64::from(width.max(1));
        let new_height = f64::from(height.max(1));
        if new_width == self.width && new_height == self.height {
            return;
        }
        let scale_x = self.width / new_width;
        let scale_y = self.height / new_height;
        self.last = (
            (self.last.0 * scale_x).clamp(0.0, 1.0),
            (self.last.1 * scale_y).clamp(0.0, 1.0),
        );
        for event in &mut self.events {
            match event {
                TelemetryEvent::Move { x, y, .. }
                | TelemetryEvent::Down { x, y, .. }
                | TelemetryEvent::Up { x, y, .. }
                | TelemetryEvent::Wheel { x, y, .. } => {
                    *x = (*x * scale_x).clamp(0.0, 1.0);
                    *y = (*y * scale_y).clamp(0.0, 1.0);
                }
                TelemetryEvent::Key { .. } | TelemetryEvent::Cursor { .. } => {}
            }
        }
        self.width = new_width;
        self.height = new_height;
    }

    fn rebase(&mut self, t: f64) -> f64 {
        // Backend events are stamped in seconds since the backend started (its own
        // `Instant` origin), never in recording-clock units, so the only sound epoch is the
        // first event itself. Seeding the baseline from the recording clock instead shifts the
        // whole take by however long the picker and countdown took, clamping early events to
        // `t = 0`.
        let baseline = *self.baseline.get_or_insert(t);
        (t - baseline - self.paused_total).max(0.0)
    }

    fn push(&mut self, event: InputEvent) {
        let t = self.rebase(event.time());
        match event {
            InputEvent::MoveAbs { x, y, .. } => {
                let point = (
                    (x / self.width).clamp(0.0, 1.0),
                    (y / self.height).clamp(0.0, 1.0),
                );
                self.last = point;
                self.events.push(TelemetryEvent::Move {
                    t,
                    x: point.0,
                    y: point.1,
                });
            }
            InputEvent::MoveRel { dx, dy, .. } => {
                let point = (
                    (self.last.0 + dx / self.width).clamp(0.0, 1.0),
                    (self.last.1 + dy / self.height).clamp(0.0, 1.0),
                );
                self.last = point;
                self.events.push(TelemetryEvent::Move {
                    t,
                    x: point.0,
                    y: point.1,
                });
            }
            InputEvent::Down { button, .. } => self.events.push(TelemetryEvent::Down {
                t,
                x: self.last.0,
                y: self.last.1,
                button,
            }),
            InputEvent::Up { button, .. } => self.events.push(TelemetryEvent::Up {
                t,
                x: self.last.0,
                y: self.last.1,
                button,
            }),
            InputEvent::Wheel { dx, dy, .. } => self.events.push(TelemetryEvent::Wheel {
                t,
                x: self.last.0,
                y: self.last.1,
                dx,
                dy,
            }),
            InputEvent::Key {
                key,
                code,
                modifiers,
                down,
                ..
            } => self.events.push(TelemetryEvent::Key {
                t,
                key,
                code,
                modifiers,
                down,
            }),
            InputEvent::Cursor { shape, .. } => {
                self.events.push(TelemetryEvent::Cursor { t, shape })
            }
        }
    }
}

/// A [`TelemetryProvider`] backed by the platform input hooks.
///
/// The backend stamps events on the same monotonic clock as capture; this adapter subtracts the
/// take's start instant and drops events while the take is paused.
pub struct InputTelemetryProvider {
    backend: Box<dyn InputBackend>,
    clock: Arc<dyn Clock>,
    collector: Arc<Mutex<InputCollector>>,
    active: Arc<AtomicBool>,
    width: u32,
    height: u32,
    started: bool,
    /// Recording-clock reading when collection was paused, for pause-span accounting.
    paused_at: Option<f64>,
}

impl InputTelemetryProvider {
    /// Wraps a platform input backend.
    #[must_use]
    pub fn new(backend: Box<dyn InputBackend>, clock: Arc<dyn Clock>) -> Self {
        Self {
            backend,
            clock,
            collector: Arc::new(Mutex::new(InputCollector::new(1, 1))),
            active: Arc::new(AtomicBool::new(false)),
            width: 1,
            height: 1,
            started: false,
            paused_at: None,
        }
    }

    /// Returns the backend's permission report, e.g. for the permission onboarding card.
    #[must_use]
    pub fn permissions(&self) -> Vec<(ezdit_input::PermissionKind, ezdit_input::PermissionStatus)> {
        self.backend.permissions()
    }
}

impl TelemetryProvider for InputTelemetryProvider {
    fn start(&mut self, context: &TelemetryProviderContext) -> Result<(), CaptureError> {
        if self.started {
            return Ok(());
        }
        self.width = context.width.max(1);
        self.height = context.height.max(1);
        let mut collector = self.collector.lock().map_err(|_| CaptureError::Start {
            message: "the input recorder could not be prepared. Restart ezdit and try again."
                .to_owned(),
        })?;
        // No baseline seed: the collector rebases at the backend's first event (see
        // `InputCollector::rebase`). The recording clock only measures pause spans, whose
        // *differences* are unit-compatible with backend timestamps.
        *collector = InputCollector::new(context.width, context.height);
        self.paused_at = None;
        drop(collector);

        self.active.store(true, Ordering::SeqCst);
        let events = Arc::clone(&self.collector);
        let active = Arc::clone(&self.active);
        let sink: ezdit_input::InputSink = Box::new(move |event| {
            if !active.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut collector) = events.lock() {
                collector.push(event);
            }
        });
        self.backend
            .start(sink)
            .map_err(|error| CaptureError::Permission {
                message: format!(
                    "{} Allow input monitoring, then start the take again.",
                    error
                ),
            })?;
        self.started = true;
        Ok(())
    }

    fn set_active(&mut self, active: bool) {
        let was_active = self.active.swap(active, Ordering::SeqCst);
        if was_active && !active {
            self.paused_at = Some(self.clock.now());
        } else if active
            && !was_active
            && let Some(paused_at) = self.paused_at.take()
            && let Ok(mut collector) = self.collector.lock()
        {
            collector.paused_total += (self.clock.now() - paused_at).max(0.0);
        }
    }

    fn set_surface_size(&mut self, width: u32, height: u32) {
        self.width = width.max(1);
        self.height = height.max(1);
        if let Ok(mut collector) = self.collector.lock() {
            collector.resize(width, height);
        }
    }

    fn stop(&mut self) -> Result<Option<TelemetryTrack>, CaptureError> {
        self.active.store(false, Ordering::SeqCst);
        if !self.started {
            return Ok(None);
        }
        self.started = false;
        self.backend.stop().map_err(|error| CaptureError::Start {
            message: format!("input monitoring could not be stopped: {error}"),
        })?;
        let collector = std::mem::replace(
            &mut self.collector,
            Arc::new(Mutex::new(InputCollector::new(1, 1))),
        );
        let Ok(collector) = Arc::try_unwrap(collector) else {
            return Ok(None);
        };
        let mut collector = collector.into_inner().map_err(|_| CaptureError::Start {
            message: "the recorded input events could not be read back.".to_owned(),
        })?;
        if collector.events.is_empty() {
            return Ok(None);
        }
        collector
            .events
            .sort_by(|a, b| a.time().total_cmp(&b.time()));
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, self.width, self.height);
        track.events = collector.events;
        Ok(Some(track))
    }
}

/// Collects one take's telemetry: provider events plus the HUD rectangle history.
pub struct TelemetryRecorder {
    provider: Option<Box<dyn TelemetryProvider>>,
    hud: HudRectTracker,
    surface: CaptureSurface,
    width: u32,
    height: u32,
    started: bool,
    mapping: HudRectMapping,
}

impl TelemetryRecorder {
    /// Creates a recorder. Without a provider the track is an empty `tab` track, matching the
    /// browser recorder's graceful fallback.
    #[must_use]
    pub fn new(
        provider: Option<Box<dyn TelemetryProvider>>,
        surface: CaptureSurface,
        width: u32,
        height: u32,
        mapping: HudRectMapping,
    ) -> Self {
        Self {
            provider,
            hud: HudRectTracker::default(),
            surface,
            width: width.max(1),
            height: height.max(1),
            started: false,
            mapping,
        }
    }

    /// Starts the provider at the take's epoch timestamp.
    ///
    /// # Errors
    ///
    /// Returns an error when the input backend could not install its hooks; the session turns that
    /// into a warning and keeps recording without telemetry.
    pub fn start(&mut self, started_at: u64) -> Result<(), CaptureError> {
        let Some(provider) = self.provider.as_mut() else {
            return Ok(());
        };
        provider.start(&TelemetryProviderContext {
            surface: self.surface,
            started_at,
            width: self.width,
            height: self.height,
        })?;
        self.started = true;
        Ok(())
    }

    /// Drops events while the take is paused and resumes them on the next recording phase.
    pub fn set_phase(&mut self, phase: RecorderPhase) {
        if let Some(provider) = self.provider.as_mut() {
            provider.set_active(phase == RecorderPhase::Recording);
        }
    }

    /// Updates the captured surface size once the first frame reveals the real resolution.
    pub fn set_surface_size(&mut self, width: u32, height: u32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.mapping.width = f64::from(self.width);
        self.mapping.height = f64::from(self.height);
        if let Some(provider) = self.provider.as_mut() {
            provider.set_surface_size(width, height);
        }
    }

    /// Records one HUD rectangle if it moved or the heartbeat elapsed.
    pub fn sample_hud(&mut self, rect: HudRect) -> bool {
        self.hud.sample(rect)
    }

    /// Returns how many HUD samples were kept.
    #[must_use]
    pub fn hud_sample_count(&self) -> usize {
        self.hud.samples().len()
    }

    /// Stops the provider and returns the finished track with HUD rectangles applied.
    #[must_use]
    pub fn finish(mut self) -> TelemetryTrack {
        let mut track = match self.provider.as_mut() {
            Some(provider) if self.started => provider.stop().ok().flatten(),
            _ => None,
        }
        .unwrap_or_else(|| TelemetryTrack::new(TelemetrySource::Tab, self.width, self.height));

        let rects = normalize_hud_rects(self.hud.samples(), self.mapping);
        if !rects.is_empty() {
            track.hud_rects = Some(rects);
        }
        track
    }

    /// Returns the HUD samples for [`crate::RecordingResult::pip_rects`].
    #[must_use]
    pub fn pip_rects(&self) -> Vec<PipRectSample> {
        pip_rects_from_samples(self.hud.samples())
    }
}

/// The cursor shape emitted for a platform cursor id, used by fake backends in tests.
#[must_use]
pub fn cursor_shape_from_name(name: &str) -> CursorShape {
    match name {
        "pointer" | "hand" => CursorShape::Pointer,
        "text" | "ibeam" => CursorShape::Text,
        "grab" => CursorShape::Grab,
        "grabbing" => CursorShape::Grabbing,
        "crosshair" => CursorShape::Crosshair,
        "arrow" | "default" => CursorShape::Arrow,
        _ => CursorShape::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ManualClock;
    use ezdit_core::MouseButton;
    use ezdit_input::{InputError, InputSink, PermissionKind, PermissionStatus};

    struct FakeBackend {
        sink: Option<InputSink>,
        stopped: bool,
    }

    impl InputBackend for FakeBackend {
        fn start_at(
            &mut self,
            _origin: std::time::Instant,
            sink: InputSink,
        ) -> Result<(), InputError> {
            self.sink = Some(sink);
            Ok(())
        }

        fn stop(&mut self) -> Result<(), InputError> {
            self.stopped = true;
            self.sink = None;
            Ok(())
        }

        fn permissions(&self) -> Vec<(PermissionKind, PermissionStatus)> {
            vec![(PermissionKind::Accessibility, PermissionStatus::Granted)]
        }

        fn origin(&self) -> Option<std::time::Instant> {
            None
        }
    }

    fn rect(t: f64, x: f64) -> HudRect {
        HudRect {
            t,
            x,
            y: 100.0,
            w: HUD_WIDTH,
            h: HUD_HEIGHT,
            space: HudRectSpace::Screen,
            collapsed: false,
        }
    }

    #[test]
    fn hud_tracker_keeps_movement_and_heartbeats_only() {
        let mut tracker = HudRectTracker::default();
        assert!(tracker.sample(rect(0.0, 10.0)));
        assert!(!tracker.sample(rect(0.1, 11.0)));
        assert!(tracker.sample(rect(0.2, 14.0)));
        assert!(tracker.sample(rect(1.3, 14.0)));
        assert!(!tracker.sample(rect(1.4, 15.0)));
        assert_eq!(tracker.samples().len(), 3);
        tracker.clear();
        assert!(tracker.samples().is_empty());
        assert!(tracker.sample(rect(2.0, 10.0)));
    }

    #[test]
    fn hud_geometry_helpers_match_the_reference() {
        assert!(is_tiled_hud_size(1280.0, 720.0));
        assert!(!is_tiled_hud_size(HUD_WIDTH, HUD_HEIGHT));
        assert!(is_compact_hud_size(HUD_DOT_WIDTH, HUD_DOT_HEIGHT, 8.0));
        assert!(is_compact_hud_size(HUD_WIDTH, HUD_HEIGHT, 8.0));
        assert!(!is_compact_hud_size(800.0, 44.0, 8.0));
        let screen = HudRectMapping {
            origin_x: -1920.0,
            origin_y: 0.0,
            width: 1920.0,
            height: 1080.0,
        };
        let (x, y) = hud_position(HUD_WIDTH, HUD_HEIGHT, screen, 24.0);
        assert!((x - (-1920.0 + 1920.0 - 300.0 - 24.0)).abs() < 1e-9);
        assert!((y - (1080.0 - 44.0 - 24.0)).abs() < 1e-9);
        assert!(!is_plausible_hud_rect(1900.0, 1000.0, screen));
        assert!(is_plausible_hud_rect(HUD_WIDTH, HUD_HEIGHT, screen));
    }

    #[test]
    fn hud_rects_are_normalised_and_pip_samples_keep_screen_space() {
        let mapping = HudRectMapping {
            origin_x: 100.0,
            origin_y: 50.0,
            width: 1000.0,
            height: 500.0,
        };
        let normalized = normalize_hud_rects(&[rect(0.0, 200.0)], mapping);
        assert_eq!(normalized.len(), 1);
        assert!((normalized[0].x - 0.1).abs() < 1e-9);
        assert!((normalized[0].y - 0.1).abs() < 1e-9);

        let mut viewport = rect(1.0, 5.0);
        viewport.space = HudRectSpace::Viewport;
        let pip = pip_rects_from_samples(&[rect(0.0, 10.0), viewport]);
        assert_eq!(pip.len(), 1);
        assert_eq!(pip[0].screen_x, 10.0);
    }

    #[test]
    fn input_provider_rebases_normalizes_and_drops_paused_events() {
        let clock = Arc::new(ManualClock::new(10.0));
        let backend = Arc::new(Mutex::new(FakeBackend {
            sink: None,
            stopped: false,
        }));
        struct SharedBackend(Arc<Mutex<FakeBackend>>);
        impl InputBackend for SharedBackend {
            fn start_at(
                &mut self,
                _origin: std::time::Instant,
                sink: InputSink,
            ) -> Result<(), InputError> {
                self.0.lock().expect("backend lock").sink = Some(sink);
                Ok(())
            }
            fn stop(&mut self) -> Result<(), InputError> {
                let mut guard = self.0.lock().expect("backend lock");
                guard.stopped = true;
                guard.sink = None;
                Ok(())
            }
            fn permissions(&self) -> Vec<(PermissionKind, PermissionStatus)> {
                Vec::new()
            }
            fn origin(&self) -> Option<std::time::Instant> {
                None
            }
        }
        let shared = SharedBackend(Arc::clone(&backend));
        let mut provider = InputTelemetryProvider::new(Box::new(shared), clock.clone());
        provider
            .start(&TelemetryProviderContext {
                surface: CaptureSurface::Monitor,
                started_at: 0,
                width: 1000,
                height: 500,
            })
            .expect("provider starts");

        let emit = |event: InputEvent| {
            let mut guard = backend.lock().expect("backend lock");
            if let Some(sink) = guard.sink.as_mut() {
                sink(event);
            }
        };
        emit(InputEvent::MoveAbs {
            t: 10.5,
            x: 250.0,
            y: 500.0,
        });
        emit(InputEvent::Down {
            t: 10.6,
            button: MouseButton::Left,
        });
        emit(InputEvent::Key {
            t: 10.7,
            key: "a".to_owned(),
            code: "KeyA".to_owned(),
            modifiers: ezdit_core::KeyModifiers::default(),
            down: true,
        });
        provider.set_active(false);
        emit(InputEvent::Up {
            t: 10.8,
            button: MouseButton::Left,
        });
        provider.set_active(true);
        emit(InputEvent::MoveRel {
            t: 11.0,
            dx: 100.0,
            dy: 50.0,
        });

        let track = provider.stop().expect("stop succeeds").expect("track");
        assert_eq!(track.source, TelemetrySource::Companion);
        assert_eq!(track.events.len(), 4);
        let times: Vec<f64> = track.events.iter().map(TelemetryEvent::time).collect();
        // Backend timestamps are relative to the backend's own start, so the take starts at the
        // first event (0.0), not at the recording-clock reading when the provider started.
        for (actual, expected) in times.iter().zip([0.0, 0.1, 0.2, 0.5]) {
            assert!(
                (actual - expected).abs() < 1e-9,
                "time {actual} != {expected}"
            );
        }
        let first = track.events.first().expect("first event");
        assert!(matches!(first, TelemetryEvent::Move { .. }));
        if let TelemetryEvent::Move { x, y, .. } = first {
            assert!((x - 0.25).abs() < 1e-9);
            assert!((y - 1.0).abs() < 1e-9);
        }
        let last = track.events.last().expect("last event");
        assert!(matches!(last, TelemetryEvent::Move { .. }));
        if let TelemetryEvent::Move { x, y, .. } = last {
            assert!((x - 0.35).abs() < 1e-9);
            assert!((y - 1.0).abs() < 1e-9);
        }
        assert!(backend.lock().expect("backend lock").stopped);
    }

    /// A backend sink shared with the test: emits whatever the test pushes, stamps included.
    /// `stopped` records that the provider stopped the backend.
    struct TestBackend {
        sink: Option<InputSink>,
        stopped: bool,
    }

    impl InputBackend for TestBackend {
        fn start_at(
            &mut self,
            _origin: std::time::Instant,
            sink: InputSink,
        ) -> Result<(), InputError> {
            self.sink = Some(sink);
            Ok(())
        }
        fn stop(&mut self) -> Result<(), InputError> {
            self.stopped = true;
            self.sink = None;
            Ok(())
        }
        fn permissions(&self) -> Vec<(PermissionKind, PermissionStatus)> {
            Vec::new()
        }
        fn origin(&self) -> Option<std::time::Instant> {
            None
        }
    }

    fn started_provider(
        clock: Arc<dyn Clock>,
    ) -> (InputTelemetryProvider, Arc<Mutex<TestBackend>>) {
        let backend = Arc::new(Mutex::new(TestBackend {
            sink: None,
            stopped: false,
        }));
        struct Shared(Arc<Mutex<TestBackend>>);
        impl InputBackend for Shared {
            fn start_at(
                &mut self,
                origin: std::time::Instant,
                sink: InputSink,
            ) -> Result<(), InputError> {
                self.0.lock().expect("backend lock").start_at(origin, sink)
            }
            fn stop(&mut self) -> Result<(), InputError> {
                self.0.lock().expect("backend lock").stop()
            }
            fn permissions(&self) -> Vec<(PermissionKind, PermissionStatus)> {
                Vec::new()
            }
            fn origin(&self) -> Option<std::time::Instant> {
                None
            }
        }
        let mut provider =
            InputTelemetryProvider::new(Box::new(Shared(Arc::clone(&backend))), clock);
        provider
            .start(&TelemetryProviderContext {
                surface: CaptureSurface::Monitor,
                started_at: 0,
                width: 1920,
                height: 1080,
            })
            .expect("provider starts");
        (provider, backend)
    }

    fn emit(backend: &Arc<Mutex<TestBackend>>, event: InputEvent) {
        let mut guard = backend.lock().expect("backend lock");
        if let Some(sink) = guard.sink.as_mut() {
            sink(event);
        }
    }

    #[test]
    fn provider_rebases_at_first_backend_event_not_the_recording_clock() {
        // The recording clock reads an hour into its life (picker + countdown already spent)
        // while the backend stamps events from its own start. Seeding the baseline from the
        // recording clock used to shift every event by that hour — clamped to t=0 for any take
        // shorter than the shift, so the cursor teleported at the origin and stayed frozen.
        let clock = Arc::new(ManualClock::new(3600.0));
        let (mut provider, backend) = started_provider(clock as Arc<dyn Clock>);
        emit(
            &backend,
            InputEvent::MoveAbs {
                t: 0.25,
                x: 960.0,
                y: 540.0,
            },
        );
        emit(
            &backend,
            InputEvent::MoveRel {
                t: 1.25,
                dx: 192.0,
                dy: 0.0,
            },
        );
        let track = provider.stop().expect("stop").expect("track");
        let times: Vec<f64> = track.events.iter().map(TelemetryEvent::time).collect();
        assert_eq!(times.len(), 2);
        assert!((times[0] - 0.0).abs() < 1e-9, "first event at {}", times[0]);
        assert!(
            (times[1] - 1.0).abs() < 1e-9,
            "second event at {}",
            times[1]
        );
        assert!(backend.lock().expect("backend lock").stopped);
    }

    #[test]
    fn provider_excludes_paused_spans_from_event_times() {
        let clock = Arc::new(ManualClock::new(100.0));
        let (mut provider, backend) = started_provider(Arc::clone(&clock) as Arc<dyn Clock>);
        emit(
            &backend,
            InputEvent::MoveAbs {
                t: 0.0,
                x: 0.0,
                y: 0.0,
            },
        );
        provider.set_active(false);
        clock.advance(30.0);
        provider.set_active(true);
        emit(
            &backend,
            InputEvent::MoveAbs {
                t: 31.0,
                x: 192.0,
                y: 0.0,
            },
        );
        let track = provider.stop().expect("stop").expect("track");
        let times: Vec<f64> = track.events.iter().map(TelemetryEvent::time).collect();
        assert_eq!(times.len(), 2);
        // 31 s of backend time minus the 30 s pause lands 1 s into the recorded timeline,
        // matching the video, which also excludes the pause.
        assert!(
            (times[1] - 1.0).abs() < 1e-9,
            "post-pause event at {}",
            times[1]
        );
    }

    #[test]
    fn collector_rescales_stored_positions_when_the_real_surface_size_arrives() {
        // The collector starts on a nominal 1920x1080 surface; a window capture at half that
        // size must rescale already-collected positions instead of leaving the track scaled.
        let mut collector = InputCollector::new(1920, 1080);
        collector.push(InputEvent::MoveAbs {
            t: 0.0,
            x: 480.0,
            y: 270.0,
        });
        collector.push(InputEvent::Down {
            t: 0.1,
            button: MouseButton::Left,
        });
        collector.resize(960, 540);
        // (480, 270) on the nominal surface was (0.25, 0.25); on the real 960x540 surface the
        // same pixel is (0.5, 0.5), and the click stays glued to the rescaled cursor.
        match &collector.events[0] {
            TelemetryEvent::Move { x, y, .. } => {
                assert!((x - 0.5).abs() < 1e-9 && (y - 0.5).abs() < 1e-9, "{x},{y}");
            }
            other => panic!("expected move, got {other:?}"),
        }
        match &collector.events[1] {
            TelemetryEvent::Down { x, y, .. } => {
                assert!((x - 0.5).abs() < 1e-9 && (y - 0.5).abs() < 1e-9, "{x},{y}");
            }
            other => panic!("expected down, got {other:?}"),
        }
        // Resizing again to the same size is a no-op.
        collector.resize(960, 540);
        assert_eq!(collector.events.len(), 2);
    }

    #[test]
    fn cursor_names_map_to_reference_shapes() {
        assert_eq!(cursor_shape_from_name("pointer"), CursorShape::Pointer);
        assert_eq!(cursor_shape_from_name("text"), CursorShape::Text);
        assert_eq!(cursor_shape_from_name("banana"), CursorShape::Other);
    }
}
