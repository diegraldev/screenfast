//! Fusion of Wayland-relative pointer deltas with cursor positions detected in the captured video.
//!
//! On Wayland the input hooks can only report unaccelerated evdev deltas, so naive dead reckoning
//! drifts as soon as the compositor applies pointer acceleration. Cursor vision supplies absolute
//! measurements at ~30 Hz. A light complementary filter combines them: deltas drive a
//! constant-velocity prediction, vision corrects it, and clicks snap to the nearest measurement.
//!
//! Everything here is pure: no I/O, no threads, no DOM.

use ezdit_core::{CursorShape, KeyModifiers, MouseButton, TelemetryEvent};
use serde::{Deserialize, Serialize};

use crate::screen_map::{MonitorGeometry, normalize_point};

/// One absolute cursor position recovered from the captured frames.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionSample {
    /// Seconds from recording start.
    pub t: f64,
    /// Normalized horizontal position.
    pub x: f64,
    /// Normalized vertical position.
    pub y: f64,
    /// Detector confidence in `0..=1`.
    pub confidence: f64,
    /// Cursor shape reported by the detector, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<CursorShape>,
}

/// One raw input event as delivered by the desktop hooks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CompanionEvent {
    /// Absolute pointer position, in companion units.
    Move {
        /// Seconds from recording start.
        t: f64,
        /// Horizontal position.
        x: f64,
        /// Vertical position.
        y: f64,
    },
    /// Relative pointer delta, in evdev units.
    Rel {
        /// Seconds from recording start.
        t: f64,
        /// Horizontal delta.
        dx: f64,
        /// Vertical delta.
        dy: f64,
    },
    /// Mouse button pressed.
    Down {
        /// Seconds from recording start.
        t: f64,
        /// Optional absolute horizontal position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        /// Optional absolute vertical position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        /// Button that was pressed.
        button: MouseButton,
    },
    /// Mouse button released.
    Up {
        /// Seconds from recording start.
        t: f64,
        /// Optional absolute horizontal position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        /// Optional absolute vertical position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        /// Button that was released.
        button: MouseButton,
    },
    /// Wheel / trackpad scroll.
    Wheel {
        /// Seconds from recording start.
        t: f64,
        /// Horizontal scroll delta.
        dx: f64,
        /// Vertical scroll delta.
        dy: f64,
        /// Optional absolute horizontal position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        /// Optional absolute vertical position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
    },
    /// Keyboard event.
    Key {
        /// Seconds from recording start.
        t: f64,
        /// Key label, e.g. `Enter` or `a`.
        key: String,
        /// Physical key code, e.g. `KeyA`.
        code: String,
        /// Modifier state at the time of the event.
        modifiers: KeyModifiers,
        /// `true` for press, `false` for release.
        down: bool,
    },
}

impl CompanionEvent {
    /// Returns the event time in seconds.
    #[must_use]
    pub fn time(&self) -> f64 {
        match self {
            Self::Move { t, .. }
            | Self::Rel { t, .. }
            | Self::Down { t, .. }
            | Self::Up { t, .. }
            | Self::Wheel { t, .. }
            | Self::Key { t, .. } => *t,
        }
    }

    fn absolute_point(&self, opts: &ResolvedOptions) -> Option<(f64, f64)> {
        let (x, y) = match self {
            Self::Move { x, y, .. } => (*x, *y),
            Self::Down { x, y, .. } | Self::Up { x, y, .. } | Self::Wheel { x, y, .. } => {
                ((*x)?, (*y)?)
            }
            Self::Rel { .. } | Self::Key { .. } => return None,
        };
        absolute_point_resolved(x, y, opts)
    }
}

/// Tuning for [`fuse_track`]. Fill the rest with [`Default`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FusionOptions {
    /// Captured surface width in physical pixels.
    pub width: u32,
    /// Captured surface height in physical pixels.
    pub height: u32,
    /// Captured monitor in companion units for absolute backends.
    pub monitor: Option<MonitorGeometry>,
    /// evdev delta units to captured pixels. `1.0` is a sane starting point.
    pub pointer_scale: f64,
    /// How strongly vision pulls the estimate (`0..=1`).
    pub vision_gain: f64,
    /// Vision older than this does not refine clicks, in seconds.
    pub max_vision_gap: f64,
    /// Clicks look this far before/after for a vision measurement, in seconds.
    pub click_snap_window: f64,
    /// Maximum emitted cursor move rate in Hz.
    pub move_hz: f64,
    /// Ignore vision samples below this confidence.
    pub confidence_floor: f64,
}

impl Default for FusionOptions {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            monitor: None,
            pointer_scale: 1.0,
            vision_gain: 0.45,
            max_vision_gap: 0.3,
            click_snap_window: 0.25,
            move_hz: 120.0,
            confidence_floor: 0.3,
        }
    }
}

/// Counters describing how much each source contributed to a fusion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionStats {
    /// Emitted move events.
    pub moves: usize,
    /// Emitted click (down/up) events.
    pub clicks: usize,
    /// Vision samples that passed the confidence floor.
    pub vision_samples: usize,
    /// Clicks refined by a vision measurement.
    pub vision_clicks: usize,
    /// Relative pointer events that were fused.
    pub relative_events: usize,
    /// Fraction of click events that had a recent vision measurement.
    pub vision_coverage: f64,
}

/// Fused events plus fusion counters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionResult {
    /// Normalized telemetry events, sorted by time.
    pub events: Vec<TelemetryEvent>,
    /// Fusion counters.
    pub stats: FusionStats,
}

#[derive(Clone, Copy, Debug)]
struct ResolvedOptions {
    width: f64,
    height: f64,
    monitor: Option<MonitorGeometry>,
    pointer_scale: f64,
    vision_gain: f64,
    max_vision_gap: f64,
    click_snap_window: f64,
    move_hz: f64,
    confidence_floor: f64,
}

impl ResolvedOptions {
    fn new(options: FusionOptions) -> Self {
        Self {
            width: f64::from(options.width),
            height: f64::from(options.height),
            monitor: options.monitor,
            pointer_scale: options.pointer_scale,
            vision_gain: options.vision_gain,
            max_vision_gap: options.max_vision_gap,
            click_snap_window: options.click_snap_window,
            move_hz: options.move_hz,
            confidence_floor: options.confidence_floor,
        }
    }
}

fn clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

/// Normalizes an absolute companion point using the monitor, or captured pixels.
#[must_use]
pub fn absolute_point(x: f64, y: f64, options: &FusionOptions) -> Option<(f64, f64)> {
    let opts = ResolvedOptions::new(*options);
    absolute_point_resolved(x, y, &opts)
}

fn absolute_point_resolved(x: f64, y: f64, opts: &ResolvedOptions) -> Option<(f64, f64)> {
    let monitor = opts.monitor.or_else(|| {
        (opts.width > 0.0 && opts.height > 0.0).then_some(MonitorGeometry {
            x: 0.0,
            y: 0.0,
            width: opts.width,
            height: opts.height,
        })
    })?;
    normalize_point(x, y, &monitor).map(|point| (point.x, point.y))
}

fn nearest_vision(samples: &[VisionSample], t: f64, window: f64) -> Option<&VisionSample> {
    let mut best: Option<&VisionSample> = None;
    let mut best_distance = f64::INFINITY;
    for sample in samples {
        let distance = (sample.t - t).abs();
        if distance <= window && distance < best_distance {
            best = Some(sample);
            best_distance = distance;
        }
    }
    best
}

struct TimelineItem<'a> {
    t: f64,
    order: usize,
    input: Option<&'a CompanionEvent>,
    vision: Option<&'a VisionSample>,
}

fn build_timeline<'a>(
    inputs: &'a [CompanionEvent],
    vision: &'a [VisionSample],
) -> Vec<TimelineItem<'a>> {
    let mut items = Vec::with_capacity(inputs.len() + vision.len());
    let mut order = 0;
    for input in inputs {
        if input.time().is_finite() {
            items.push(TimelineItem {
                t: input.time(),
                order,
                input: Some(input),
                vision: None,
            });
            order += 1;
        }
    }
    for sample in vision {
        if sample.t.is_finite() {
            items.push(TimelineItem {
                t: sample.t,
                order,
                input: None,
                vision: Some(sample),
            });
            order += 1;
        }
    }
    items.sort_by(|a, b| a.t.total_cmp(&b.t).then(a.order.cmp(&b.order)));
    items
}

struct Fuser<'a> {
    opts: ResolvedOptions,
    usable_vision: &'a [VisionSample],
    outputs: Vec<TelemetryEvent>,
    stats: FusionStats,
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    last_t: f64,
    last_emit: f64,
    last_shape: Option<CursorShape>,
    initialized: bool,
    emitted_initial: bool,
    /// Last accepted vision position, for the motion guard on warp resyncs.
    last_vision: Option<(f64, f64)>,
    /// Time of the last pointer (non-keyboard) input event.
    last_pointer_t: Option<f64>,
}

impl<'a> Fuser<'a> {
    fn new(opts: ResolvedOptions, usable_vision: &'a [VisionSample]) -> Self {
        Self {
            opts,
            usable_vision,
            outputs: Vec::new(),
            stats: FusionStats::default(),
            x: 0.5,
            y: 0.5,
            vx: 0.0,
            vy: 0.0,
            last_t: 0.0,
            last_emit: f64::NEG_INFINITY,
            last_shape: None,
            initialized: false,
            emitted_initial: false,
            last_vision: None,
            last_pointer_t: None,
        }
    }

    fn emit_move(&mut self, t: f64, force: bool) {
        let emit_interval = 1.0 / self.opts.move_hz.max(1.0);
        if !force && t - self.last_emit < emit_interval {
            return;
        }
        let time = t.max(0.0);
        self.outputs.push(TelemetryEvent::Move {
            t: time,
            x: clamp01(self.x),
            y: clamp01(self.y),
        });
        self.last_emit = t;
        self.stats.moves += 1;
    }

    fn emit_cursor(&mut self, t: f64, shape: CursorShape) {
        if self.last_shape == Some(shape) {
            return;
        }
        self.last_shape = Some(shape);
        self.outputs.push(TelemetryEvent::Cursor {
            t: t.max(0.0),
            shape,
        });
    }

    fn predict(&mut self, t: f64) {
        let dt = (t - self.last_t).clamp(0.0, 0.2);
        if dt == 0.0 {
            return;
        }
        self.x = clamp01(self.x + self.vx * dt * 0.92);
        self.y = clamp01(self.y + self.vy * dt * 0.92);
        self.vx *= 0.92;
        self.vy *= 0.92;
        self.last_t = t;
    }

    fn measure(&mut self, sample: &VisionSample, t: f64, dt: f64) {
        self.predict(t);
        let error_x = sample.x - self.x;
        let error_y = sample.y - self.y;
        // Warp resync: a compositor pointer warp (or a long event gap ending with the cursor
        // somewhere dead reckoning never went) must not leave a permanent offset error.
        // Snap fully and force-emit an absolute move — but only for a high-confidence sample
        // that either moved against the previous vision fix or follows a >0.5 s pointer-event
        // gap, so a static-artwork false positive cannot teleport the cursor.
        let disagreement = error_x.hypot(error_y);
        let vision_motion = self
            .last_vision
            .map_or(0.0, |(lx, ly)| (sample.x - lx).hypot(sample.y - ly));
        let pointer_gap = self.last_pointer_t.map_or(f64::INFINITY, |last| t - last);
        let resync = sample.confidence >= 0.8
            && disagreement > 0.02
            && (vision_motion > 0.005 || pointer_gap > 0.5);
        self.last_vision = Some((sample.x, sample.y));
        if resync {
            self.x = clamp01(sample.x);
            self.y = clamp01(sample.y);
            self.vx = 0.0;
            self.vy = 0.0;
            self.last_t = t;
            self.emit_move(t, true);
            return;
        }
        let alpha = (self.opts.vision_gain * (0.5 + 0.5 * sample.confidence)).min(0.9);
        self.x = clamp01(self.x + error_x * alpha);
        self.y = clamp01(self.y + error_y * alpha);
        self.vx = self.vx * 0.6 + (error_x / dt) * 0.4 * alpha;
        self.vy = self.vy * 0.6 + (error_y / dt) * 0.4 * alpha;
        self.last_t = t;
    }

    fn step(&mut self, item: &TimelineItem<'_>) {
        let dt = (item.t - self.last_t).clamp(1e-3, 0.2);
        if !self.emitted_initial && self.initialized {
            self.emit_move(0.0, true);
            self.emitted_initial = true;
        }
        if let Some(sample) = item.vision {
            self.measure(sample, sample.t, dt);
            if let Some(shape) = sample.shape {
                self.emit_cursor(sample.t, shape);
            }
            self.emit_move(sample.t, false);
            return;
        }
        let Some(input) = item.input else {
            return;
        };
        if !matches!(input, CompanionEvent::Key { .. }) {
            self.last_pointer_t = Some(input.time());
        }
        self.predict(input.time());
        match input {
            CompanionEvent::Move { t, .. } => {
                let Some((x, y)) = input.absolute_point(&self.opts) else {
                    return;
                };
                self.x = x;
                self.y = y;
                self.vx = 0.0;
                self.vy = 0.0;
                self.emit_move(*t, true);
            }
            CompanionEvent::Rel { t, dx, dy } => {
                self.stats.relative_events += 1;
                let dx = dx * self.opts.pointer_scale / self.opts.width.max(1.0);
                let dy = dy * self.opts.pointer_scale / self.opts.height.max(1.0);
                self.x = clamp01(self.x + dx);
                self.y = clamp01(self.y + dy);
                self.vx = self.vx * 0.7 + (dx / dt) * 0.3;
                self.vy = self.vy * 0.7 + (dy / dt) * 0.3;
                self.last_t = *t;
                self.emit_move(*t, false);
            }
            CompanionEvent::Down { t, button, .. } | CompanionEvent::Up { t, button, .. } => {
                self.stats.clicks += 1;
                let has_coords = matches!(
                    input,
                    CompanionEvent::Down {
                        x: Some(_),
                        y: Some(_),
                        ..
                    } | CompanionEvent::Up {
                        x: Some(_),
                        y: Some(_),
                        ..
                    }
                );
                let point = if has_coords {
                    match input.absolute_point(&self.opts) {
                        Some(point) => point,
                        // Click on another monitor: not visible in the recording.
                        None => return,
                    }
                } else {
                    if let Some(sample) =
                        nearest_vision(self.usable_vision, *t, self.opts.click_snap_window)
                    {
                        let age = (*t - sample.t).abs();
                        if age <= self.opts.max_vision_gap {
                            let weight = (0.55 + 0.45 * sample.confidence).min(0.9);
                            self.x = clamp01(self.x + (sample.x - self.x) * weight);
                            self.y = clamp01(self.y + (sample.y - self.y) * weight);
                            self.stats.vision_clicks += 1;
                        }
                    }
                    (self.x, self.y)
                };
                let kind = if matches!(input, CompanionEvent::Down { .. }) {
                    TelemetryEvent::Down {
                        t: t.max(0.0),
                        x: clamp01(point.0),
                        y: clamp01(point.1),
                        button: *button,
                    }
                } else {
                    TelemetryEvent::Up {
                        t: t.max(0.0),
                        x: clamp01(point.0),
                        y: clamp01(point.1),
                        button: *button,
                    }
                };
                self.outputs.push(kind);
            }
            CompanionEvent::Wheel { t, dx, dy, .. } => {
                let has_coords = matches!(
                    input,
                    CompanionEvent::Wheel {
                        x: Some(_),
                        y: Some(_),
                        ..
                    }
                );
                let point = if has_coords {
                    match input.absolute_point(&self.opts) {
                        Some(point) => point,
                        None => return,
                    }
                } else {
                    (self.x, self.y)
                };
                self.outputs.push(TelemetryEvent::Wheel {
                    t: t.max(0.0),
                    x: clamp01(point.0),
                    y: clamp01(point.1),
                    dx: *dx,
                    dy: *dy,
                });
            }
            CompanionEvent::Key {
                t,
                key,
                code,
                modifiers,
                down,
            } => {
                self.outputs.push(TelemetryEvent::Key {
                    t: t.max(0.0),
                    key: key.clone(),
                    code: code.clone(),
                    modifiers: *modifiers,
                    down: *down,
                });
            }
        }
    }
}

/// One absolute cursor position measured outside the raw input stream.
///
/// Sources are PipeWire `SPA_META_Cursor` metadata (compositor-authoritative, confidence `1.0`
/// when the cursor bitmap is valid) and cursor-vision detections on captured frames.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsoluteSample {
    /// Seconds from recording start.
    pub t: f64,
    /// Normalized horizontal position on the captured surface.
    pub x: f64,
    /// Normalized vertical position on the captured surface.
    pub y: f64,
    /// Measurement confidence in `0..=1`.
    pub confidence: f64,
    /// Cursor shape at this measurement when the source knew it (classified
    /// from the compositor's cursor bitmap, or matched by cursor vision).
    /// Re-anchoring emits shape-change events from consecutive changes.
    pub shape: Option<ezdit_core::CursorShape>,
}

/// Re-anchors a dead-reckoned relative track onto absolute cursor measurements.
///
/// Wayland evdev delivers only unaccelerated relative deltas, so a track integrated from them
/// starts at an arbitrary point (the centre) and drifts as the compositor applies acceleration.
/// Each absolute sample yields an offset between the measured position and the track's own
/// position at that instant; offsets are smoothed and applied to every pointer event, with events
/// before the first sample backfilled from it. Clicks within [`AbsoluteSample`] reach of a
/// measurement snap toward that measurement directly, because the dead-reckoned position lags
/// most exactly when the user clicks. Keyboard and cursor-shape events pass through unchanged.
///
/// An empty (or all-invalid) sample list returns the track unchanged.
#[must_use]
pub fn reanchor_track(
    track: &ezdit_core::TelemetryTrack,
    samples: &[AbsoluteSample],
) -> ezdit_core::TelemetryTrack {
    const CONFIDENCE_FLOOR: f64 = 0.3;
    const CLICK_SNAP_WINDOW: f64 = 0.25;

    let mut usable: Vec<AbsoluteSample> = samples
        .iter()
        .copied()
        .filter(|sample| {
            sample.t.is_finite()
                && sample.x.is_finite()
                && sample.y.is_finite()
                && sample.confidence >= CONFIDENCE_FLOOR
        })
        .map(|sample| AbsoluteSample {
            confidence: sample.confidence.clamp(0.0, 1.0),
            ..sample
        })
        .collect();
    if usable.is_empty() {
        return track.clone();
    }
    usable.sort_by(|a, b| a.t.total_cmp(&b.t));

    // The track's pointer positions in time order: the dead-reckoned estimate.
    let mut pointer: Vec<(f64, f64, f64)> = Vec::new();
    for event in &track.events {
        match event {
            TelemetryEvent::Move { t, x, y }
            | TelemetryEvent::Down { t, x, y, .. }
            | TelemetryEvent::Up { t, x, y, .. }
            | TelemetryEvent::Wheel { t, x, y, .. } => pointer.push((*t, *x, *y)),
            TelemetryEvent::Key { .. } | TelemetryEvent::Cursor { .. } => {}
        }
    }
    pointer.sort_by(|a, b| a.0.total_cmp(&b.0));
    if pointer.is_empty() {
        return track.clone();
    }
    let dead_at = |t: f64| -> (f64, f64) {
        match pointer.binary_search_by(|probe| probe.0.total_cmp(&t)) {
            Ok(index) => (pointer[index].1, pointer[index].2),
            Err(0) => (pointer[0].1, pointer[0].2),
            Err(index) => (pointer[index - 1].1, pointer[index - 1].2),
        }
    };

    // Is this sample a warp resync? High confidence, disagrees with dead reckoning by more
    // than 2% of the screen, and either the vision fix itself moved or a >0.5 s gap in
    // pointer events precedes it. Static-artwork false positives (no vision motion, events
    // flowing normally) never qualify.
    let is_resync = |index: usize, sample: &AbsoluteSample, raw: (f64, f64)| -> bool {
        if sample.confidence < 0.8 || raw.0.hypot(raw.1) <= 0.02 {
            return false;
        }
        let vision_motion = if index == 0 {
            0.0
        } else {
            let previous = &usable[index - 1];
            (sample.x - previous.x).hypot(sample.y - previous.y)
        };
        if vision_motion > 0.005 {
            return true;
        }
        let pointer_gap = match pointer.binary_search_by(|probe| probe.0.total_cmp(&sample.t)) {
            Ok(at) => sample.t - pointer[at].0,
            Err(0) => f64::INFINITY,
            Err(at) => sample.t - pointer[at - 1].0,
        };
        pointer_gap > 0.5
    };

    // Smoothed offset per sample; a resync snaps the offset exactly instead of smoothing
    // toward it, so a compositor warp does not leave a permanent residual error.
    let mut offsets: Vec<(f64, f64)> = Vec::with_capacity(usable.len());
    let mut resyncs: Vec<bool> = Vec::with_capacity(usable.len());
    for (index, sample) in usable.iter().enumerate() {
        let (dead_x, dead_y) = dead_at(sample.t);
        let raw = (sample.x - dead_x, sample.y - dead_y);
        let resync = is_resync(index, sample, raw);
        resyncs.push(resync);
        let offset = match offsets.last() {
            None => raw,
            Some(_current) if resync => raw,
            Some(current) => {
                let gain = (0.55 + 0.45 * sample.confidence).min(0.95);
                (
                    current.0 + (raw.0 - current.0) * gain,
                    current.1 + (raw.1 - current.1) * gain,
                )
            }
        };
        offsets.push(offset);
    }
    let offset_at = |t: f64| -> (f64, f64) {
        match usable.binary_search_by(|probe| probe.t.total_cmp(&t)) {
            Ok(index) => offsets[index],
            Err(0) => offsets[0],
            Err(index) => offsets[index - 1],
        }
    };
    let nearest_sample = |t: f64| -> Option<&AbsoluteSample> {
        let mut best: Option<&AbsoluteSample> = None;
        let mut best_distance = f64::INFINITY;
        for sample in &usable {
            let distance = (sample.t - t).abs();
            if distance <= CLICK_SNAP_WINDOW && distance < best_distance {
                best = Some(sample);
                best_distance = distance;
            }
        }
        best
    };

    let shift = |t: f64, x: f64, y: f64| -> (f64, f64) {
        let (ox, oy) = offset_at(t);
        (clamp01(x + ox), clamp01(y + oy))
    };
    let click_point = |t: f64, x: f64, y: f64| -> (f64, f64) {
        let shifted = shift(t, x, y);
        match nearest_sample(t) {
            Some(sample) => {
                let weight = (0.55 + 0.45 * sample.confidence).min(0.95);
                (
                    clamp01(shifted.0 + (sample.x - shifted.0) * weight),
                    clamp01(shifted.1 + (sample.y - shifted.1) * weight),
                )
            }
            None => shifted,
        }
    };

    let mut anchored = track.clone();
    for event in &mut anchored.events {
        match event {
            TelemetryEvent::Move { t, x, y } => {
                let (nx, ny) = shift(*t, *x, *y);
                *x = nx;
                *y = ny;
            }
            TelemetryEvent::Down { t, x, y, .. } | TelemetryEvent::Up { t, x, y, .. } => {
                let (nx, ny) = click_point(*t, *x, *y);
                *x = nx;
                *y = ny;
            }
            TelemetryEvent::Wheel { t, x, y, .. } => {
                let (nx, ny) = shift(*t, *x, *y);
                *x = nx;
                *y = ny;
            }
            TelemetryEvent::Key { .. } | TelemetryEvent::Cursor { .. } => {}
        }
    }

    // Emit an absolute move at each resync sample the shifted track does not already land
    // on, so a warp is visible in the track at the moment it happened rather than only
    // taking effect at the next pointer event.
    let mut inserted: Vec<TelemetryEvent> = Vec::new();
    for (sample, resync) in usable.iter().zip(&resyncs) {
        if !resync {
            continue;
        }
        let already_there = anchored.events.iter().any(|event| match event {
            TelemetryEvent::Move { t, x, y } => {
                (t - sample.t).abs() < 1e-6 && (x - sample.x).hypot(y - sample.y) < 0.005
            }
            _ => false,
        });
        if !already_there {
            inserted.push(TelemetryEvent::Move {
                t: sample.t.max(0.0),
                x: clamp01(sample.x),
                y: clamp01(sample.y),
            });
        }
    }
    // Shape changes measured from cursor bitmaps / vision: emit a Cursor
    // event whenever the measured shape actually changes, so the styled (and
    // native) overlay can follow the recorded shape (I-beam over text, hand
    // over links…) even when no companion shape events exist.
    let mut last_shape: Option<ezdit_core::CursorShape> = None;
    for sample in &usable {
        let Some(shape) = sample.shape else { continue };
        if last_shape != Some(shape) {
            last_shape = Some(shape);
            // Companion shape events (already in the track) win near their
            // timestamp; only fill gaps where no shape event exists nearby.
            let already_there = anchored.events.iter().any(|event| {
                matches!(event, TelemetryEvent::Cursor { t, .. }
                    if (*t - sample.t).abs() < 0.25)
            });
            if !already_there {
                inserted.push(TelemetryEvent::Cursor {
                    t: sample.t.max(0.0),
                    shape,
                });
            }
        }
    }
    if !inserted.is_empty() {
        anchored.events.extend(inserted);
        anchored
            .events
            .sort_by(|a, b| a.time().total_cmp(&b.time()));
    }
    anchored
}

/// Fuses input events and vision samples into one normalized telemetry track.
///
/// All returned `t` values are seconds on the input timeline.
#[must_use]
pub fn fuse_track(
    inputs: &[CompanionEvent],
    vision: &[VisionSample],
    options: FusionOptions,
) -> FusionResult {
    let opts = ResolvedOptions::new(options);
    let mut usable_vision: Vec<VisionSample> = vision
        .iter()
        .copied()
        .filter(|sample| {
            sample.t.is_finite()
                && sample.x.is_finite()
                && sample.y.is_finite()
                && sample.confidence >= opts.confidence_floor
        })
        .collect();
    usable_vision.sort_by(|a, b| a.t.total_cmp(&b.t));

    let timeline = build_timeline(inputs, &usable_vision);
    let mut fuser = Fuser::new(opts, &usable_vision);
    fuser.stats.vision_samples = usable_vision.len();

    let mut initialized = false;
    for input in inputs {
        if let Some((x, y)) = input.absolute_point(&opts) {
            fuser.x = x;
            fuser.y = y;
            initialized = true;
            break;
        }
    }
    if !initialized && let Some(first) = usable_vision.first() {
        fuser.x = first.x;
        fuser.y = first.y;
        initialized = true;
    }
    fuser.initialized = initialized;

    for item in &timeline {
        fuser.step(item);
    }

    if fuser.stats.clicks > 0 {
        fuser.stats.vision_coverage = fuser.stats.vision_clicks as f64 / fuser.stats.clicks as f64;
    }
    fuser.outputs.sort_by(|a, b| a.time().total_cmp(&b.time()));

    FusionResult {
        events: fuser.outputs,
        stats: fuser.stats,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_typescript_tuning() {
        let options = FusionOptions::default();
        assert_eq!(options.pointer_scale, 1.0);
        assert_eq!(options.vision_gain, 0.45);
        assert_eq!(options.click_snap_window, 0.25);
        assert_eq!(options.move_hz, 120.0);
    }

    #[test]
    fn absolute_point_uses_the_monitor_when_present() {
        let options = FusionOptions {
            width: 1000,
            height: 500,
            monitor: Some(MonitorGeometry {
                x: 100.0,
                y: 50.0,
                width: 1000.0,
                height: 500.0,
            }),
            ..Default::default()
        };
        assert_eq!(absolute_point(600.0, 300.0, &options), Some((0.5, 0.5)));
        assert_eq!(absolute_point(4000.0, 100.0, &options), None);
    }

    #[test]
    fn relative_only_track_starts_at_the_center() {
        let inputs = [CompanionEvent::Rel {
            t: 0.01,
            dx: 6.0,
            dy: 3.0,
        }];
        let result = fuse_track(
            &inputs,
            &[],
            FusionOptions {
                width: 1280,
                height: 720,
                ..Default::default()
            },
        );
        assert_eq!(result.events.len(), 1);
        assert_eq!(result.stats.relative_events, 1);
        assert_eq!(result.stats.vision_samples, 0);
    }

    #[test]
    fn clicks_snap_to_the_nearest_vision_sample() {
        let inputs = [CompanionEvent::Down {
            t: 1.0,
            x: None,
            y: None,
            button: MouseButton::Left,
        }];
        let vision = [VisionSample {
            t: 1.01,
            x: 0.8,
            y: 0.2,
            confidence: 1.0,
            shape: None,
        }];
        let result = fuse_track(
            &inputs,
            &vision,
            FusionOptions {
                width: 1280,
                height: 720,
                ..Default::default()
            },
        );
        assert_eq!(result.stats.vision_clicks, 1);
        assert_eq!(result.stats.vision_coverage, 1.0);
        match result
            .events
            .iter()
            .find(|event| matches!(event, TelemetryEvent::Down { .. }))
        {
            Some(TelemetryEvent::Down { x, .. }) => assert!(*x > 0.5),
            other => panic!("expected a down event, got {other:?}"),
        }
    }

    #[test]
    fn reanchor_corrects_the_dead_reckoned_start_and_drift() {
        use ezdit_core::TelemetryTrack;
        // Dead reckoning starts at the centre (0.5, 0.5) and moves +0.2 in x; the real cursor
        // was at (0.1, 0.2) and moved to (0.3, 0.2): a constant (-0.4, -0.3) offset.
        let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1920, 1080);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.0,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 0.5,
                x: 0.6,
                y: 0.5,
            },
            TelemetryEvent::Down {
                t: 0.5,
                x: 0.6,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Key {
                t: 0.6,
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: KeyModifiers::default(),
                down: true,
            },
        ];
        let samples = [
            AbsoluteSample {
                t: 0.0,
                x: 0.1,
                y: 0.2,
                confidence: 1.0,
                shape: None,
            },
            AbsoluteSample {
                t: 0.5,
                x: 0.3,
                y: 0.2,
                confidence: 1.0,
                shape: None,
            },
        ];
        let anchored = reanchor_track(&track, &samples);
        match &anchored.events[0] {
            TelemetryEvent::Move { x, y, .. } => {
                assert!(
                    (x - 0.1).abs() < 1e-9 && (y - 0.2).abs() < 1e-9,
                    "first move {x},{y}"
                );
            }
            other => panic!("expected move, got {other:?}"),
        }
        match &anchored.events[1] {
            TelemetryEvent::Move { x, y, .. } => {
                assert!(
                    (x - 0.3).abs() < 0.02 && (y - 0.2).abs() < 0.02,
                    "second move {x},{y}"
                );
            }
            other => panic!("expected move, got {other:?}"),
        }
        match &anchored.events[2] {
            TelemetryEvent::Down { x, y, .. } => {
                assert!(
                    (x - 0.3).abs() < 0.02 && (y - 0.2).abs() < 0.02,
                    "click {x},{y}"
                );
            }
            other => panic!("expected down, got {other:?}"),
        }
        assert!(matches!(
            &anchored.events[3],
            TelemetryEvent::Key { key, .. } if key == "a"
        ));
    }

    #[test]
    fn reanchor_backfills_events_before_the_first_sample() {
        use ezdit_core::TelemetryTrack;
        let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1000, 500);
        track.events = vec![TelemetryEvent::Move {
            t: 0.1,
            x: 0.5,
            y: 0.5,
        }];
        // Only one late sample: real cursor at (0.25, 0.75) when the track says (0.5, 0.5).
        let samples = [AbsoluteSample {
            t: 1.0,
            x: 0.25,
            y: 0.75,
            confidence: 1.0,
            shape: None,
        }];
        let anchored = reanchor_track(&track, &samples);
        match &anchored.events[0] {
            TelemetryEvent::Move { x, y, .. } => {
                assert!(
                    (x - 0.25).abs() < 1e-9 && (y - 0.75).abs() < 1e-9,
                    "backfilled {x},{y}"
                );
            }
            other => panic!("expected move, got {other:?}"),
        }
    }

    #[test]
    fn reanchor_emits_shape_events_from_measured_shapes() {
        use ezdit_core::{CursorShape, TelemetryTrack};
        let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1000, 500);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.1,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 1.1,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 2.1,
                x: 0.5,
                y: 0.5,
            },
        ];
        let samples = [
            AbsoluteSample {
                t: 0.0,
                x: 0.5,
                y: 0.5,
                confidence: 1.0,
                shape: Some(CursorShape::Arrow),
            },
            AbsoluteSample {
                t: 0.5,
                x: 0.5,
                y: 0.5,
                confidence: 1.0,
                shape: Some(CursorShape::Arrow),
            },
            AbsoluteSample {
                t: 1.0,
                x: 0.5,
                y: 0.5,
                confidence: 1.0,
                shape: Some(CursorShape::Text),
            },
            AbsoluteSample {
                t: 2.0,
                x: 0.5,
                y: 0.5,
                confidence: 1.0,
                shape: Some(CursorShape::Arrow),
            },
        ];
        let anchored = reanchor_track(&track, &samples);
        let shapes: Vec<(f64, CursorShape)> = anchored
            .events
            .iter()
            .filter_map(|event| match event {
                TelemetryEvent::Cursor { t, shape } => Some((*t, *shape)),
                _ => None,
            })
            .collect();
        assert_eq!(
            shapes,
            [
                (0.0, CursorShape::Arrow),
                (1.0, CursorShape::Text),
                (2.0, CursorShape::Arrow),
            ]
        );
        // Events stay time-ordered after insertion.
        let times: Vec<f64> = anchored.events.iter().map(TelemetryEvent::time).collect();
        assert!(times.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn reanchor_without_usable_samples_is_identity() {
        use ezdit_core::TelemetryTrack;
        let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1000, 500);
        track.events = vec![TelemetryEvent::Move {
            t: 0.1,
            x: 0.5,
            y: 0.5,
        }];
        assert_eq!(reanchor_track(&track, &[]), track);
        let noise = [AbsoluteSample {
            t: 0.1,
            x: 0.9,
            y: 0.9,
            confidence: 0.1,
            shape: None,
        }];
        assert_eq!(reanchor_track(&track, &noise), track);
    }

    #[test]
    fn fuse_snaps_to_vision_after_a_pointer_gap_warp() {
        // Dead reckoning sits near x=0.3; after a >0.5 s pointer-event gap a high-confidence
        // vision fix at x=0.8 (the compositor warped the pointer) must emit an absolute move
        // exactly there instead of leaving the track permanently offset.
        let inputs = [
            CompanionEvent::Rel {
                t: 0.2,
                dx: 100.0,
                dy: 0.0,
            },
            CompanionEvent::Rel {
                t: 0.3,
                dx: 0.0,
                dy: 0.0,
            },
        ];
        let vision = [
            VisionSample {
                t: 0.0,
                x: 0.2,
                y: 0.5,
                confidence: 0.9,
                shape: None,
            },
            VisionSample {
                t: 2.0,
                x: 0.8,
                y: 0.5,
                confidence: 0.9,
                shape: None,
            },
        ];
        let result = fuse_track(
            &inputs,
            &vision,
            FusionOptions {
                width: 1000,
                height: 1000,
                ..Default::default()
            },
        );
        let warp = result.events.iter().find(
            |event| matches!(event, TelemetryEvent::Move { t, .. } if (*t - 2.0).abs() < 1e-9),
        );
        match warp {
            Some(TelemetryEvent::Move { x, y, .. }) => {
                assert!(
                    (x - 0.8).abs() < 1e-9 && (y - 0.5).abs() < 1e-9,
                    "warp move {x},{y}"
                );
            }
            other => panic!("expected an absolute warp move, got {other:?}"),
        }
    }

    #[test]
    fn fuse_ignores_a_static_vision_fix_while_the_pointer_moves() {
        // Same disagreement, but no vision motion and no event gap: a static false positive
        // must not snap the cursor. The complementary filter may pull partway, never onto it.
        let inputs = [
            CompanionEvent::Rel {
                t: 0.2,
                dx: 200.0,
                dy: 0.0,
            },
            CompanionEvent::Rel {
                t: 0.5,
                dx: 200.0,
                dy: 0.0,
            },
            CompanionEvent::Rel {
                t: 0.9,
                dx: 100.0,
                dy: 0.0,
            },
        ];
        let vision = [
            VisionSample {
                t: 0.0,
                x: 0.2,
                y: 0.5,
                confidence: 0.9,
                shape: None,
            },
            VisionSample {
                t: 1.0,
                x: 0.2,
                y: 0.5,
                confidence: 0.9,
                shape: None,
            },
        ];
        let result = fuse_track(
            &inputs,
            &vision,
            FusionOptions {
                width: 1000,
                height: 1000,
                ..Default::default()
            },
        );
        for event in &result.events {
            if let TelemetryEvent::Move { t, x, .. } = event
                && (*t - 1.0).abs() < 1e-9
            {
                assert!(*x > 0.35, "static fix snapped the cursor to {x}");
            }
        }
    }

    #[test]
    fn reanchor_inserts_an_absolute_move_at_a_warp_after_an_event_gap() {
        use ezdit_core::TelemetryTrack;
        let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1920, 1080);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.0,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 0.5,
                x: 0.6,
                y: 0.5,
            },
            TelemetryEvent::Down {
                t: 2.1,
                x: 0.65,
                y: 0.5,
                button: MouseButton::Left,
            },
        ];
        // Real cursor tracked the dead reckoning at offset (-0.4, -0.3), then the compositor
        // warped it to (0.9, 0.8) during the 1.5 s pointer-event gap before the click.
        let samples = [
            AbsoluteSample {
                t: 0.0,
                x: 0.1,
                y: 0.2,
                confidence: 1.0,
                shape: None,
            },
            AbsoluteSample {
                t: 0.5,
                x: 0.3,
                y: 0.2,
                confidence: 1.0,
                shape: None,
            },
            AbsoluteSample {
                t: 2.0,
                x: 0.9,
                y: 0.8,
                confidence: 1.0,
                shape: None,
            },
        ];
        let anchored = reanchor_track(&track, &samples);
        let warp = anchored.events.iter().find(
            |event| matches!(event, TelemetryEvent::Move { t, .. } if (*t - 2.0).abs() < 1e-9),
        );
        match warp {
            Some(TelemetryEvent::Move { x, y, .. }) => {
                assert!(
                    (x - 0.9).abs() < 1e-9 && (y - 0.8).abs() < 1e-9,
                    "warp move {x},{y}"
                );
            }
            other => panic!("expected an inserted warp move, got {other:?}"),
        }
        // The click after the warp carries the exact (unsmoothed) warp offset (dead
        // (0.65, 0.5) + (0.3, 0.3) = (0.95, 0.8)), then click-snap pulls it almost onto the
        // vision fix itself.
        let click = anchored
            .events
            .iter()
            .find(|event| matches!(event, TelemetryEvent::Down { .. }));
        match click {
            Some(TelemetryEvent::Down { x, y, .. }) => {
                assert!(
                    (x - 0.9).abs() < 0.01 && (y - 0.8).abs() < 1e-9,
                    "click {x},{y}"
                );
            }
            other => panic!("expected a click, got {other:?}"),
        }
    }

    #[test]
    fn reanchor_inserts_no_move_for_static_samples_during_motion() {
        use ezdit_core::TelemetryTrack;
        let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1000, 1000);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.0,
                x: 0.2,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 0.5,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 1.0,
                x: 0.8,
                y: 0.5,
            },
        ];
        let samples = [
            AbsoluteSample {
                t: 0.0,
                x: 0.9,
                y: 0.9,
                confidence: 1.0,
                shape: None,
            },
            AbsoluteSample {
                t: 0.5,
                x: 0.9,
                y: 0.9,
                confidence: 1.0,
                shape: None,
            },
            AbsoluteSample {
                t: 1.0,
                x: 0.9,
                y: 0.9,
                confidence: 1.0,
                shape: None,
            },
        ];
        let anchored = reanchor_track(&track, &samples);
        assert_eq!(
            anchored.events.len(),
            track.events.len(),
            "static false positives must not insert moves"
        );
    }

    #[test]
    fn low_confidence_vision_is_ignored() {
        let vision = [VisionSample {
            t: 0.0,
            x: 0.1,
            y: 0.1,
            confidence: 0.1,
            shape: Some(CursorShape::Arrow),
        }];
        let result = fuse_track(&[], &vision, FusionOptions::default());
        assert!(result.events.is_empty());
        assert_eq!(result.stats.vision_samples, 0);
    }
}
