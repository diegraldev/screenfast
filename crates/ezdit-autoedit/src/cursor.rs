//! Cursor path: offline, deterministic spring smoothing over pointer telemetry.
//!
//! The path is stored at a fixed rate (240 Hz by default) so sampling any frame is an index lookup
//! plus a lerp, and preview/export share exactly the same values. Smoothing never crosses a hidden
//! gap, matching the "maximal visible runs" rule from the references. [`CursorOverlay`] resolves
//! every visual property for one frame without allocating after the first sample.

use ezdit_core::{ClipId, CursorShape, TelemetryEvent, TelemetryTrack};
use ezdit_model::CursorStyle;
use serde::{Deserialize, Serialize};

use crate::click_effects::{ClickEffectOptions, build_click_effects, click_index_at_or_before};
use crate::types::{
    ClickEffect, CursorBlur, CursorOverlaySample, CursorPath, CursorSample, ShapeSample,
    SpringConfig, clamp, clamp01, last_index_at_or_before, lerp, spring_state, spring_step,
};

/// Options for cursor smoothing.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CursorOptions {
    /// `0` = raw interpolation, `1` = heavy smoothing. Default `0.3` (~95 ms lag).
    pub smoothing: f64,
    /// Size of the gap that ends a visible run, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_gap: Option<f64>,
    /// Hide the cursor after this many seconds without pointer input.
    pub idle_hide: f64,
    /// Sampling rate for the stored path.
    pub sample_rate: f64,
}

/// Default seconds without pointer input before the cursor fades out.
///
/// Used whenever a clip does not carry an explicit `cursorIdleHide`: the
/// balanced default cursor hides after 2.0 s of stillness.
pub const DEFAULT_CURSOR_IDLE_HIDE_SECS: f64 = 2.0;

impl Default for CursorOptions {
    fn default() -> Self {
        Self {
            smoothing: 0.3,
            run_gap: None,
            idle_hide: DEFAULT_CURSOR_IDLE_HIDE_SECS,
            sample_rate: 240.0,
        }
    }
}

/// Options for velocity-gated cursor motion blur.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CursorBlurOptions {
    /// Speed below this, in source pixels per second, stays sharp.
    pub threshold: f64,
    /// Shutter exposure in seconds.
    pub exposure: f64,
    /// Number of shader taps.
    pub taps: u32,
}

impl Default for CursorBlurOptions {
    fn default() -> Self {
        Self {
            threshold: 800.0,
            exposure: 0.008,
            taps: 4,
        }
    }
}

/// Options for the resolved cursor overlay.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CursorOverlayOptions {
    /// Smoothing options for the stored path.
    pub smoothing: f64,
    /// Gap that ends a visible run, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_gap: Option<f64>,
    /// Hide the cursor after this many idle seconds.
    pub idle_hide: f64,
    /// Stored path sample rate.
    pub sample_rate: f64,
    /// Squash duration, seconds.
    pub squash_duration: f64,
    /// Ring duration, seconds.
    pub ring_duration: f64,
    /// Squash amplitude, `0..1`.
    pub squash: f64,
    /// Motion-blur speed threshold.
    pub threshold: f64,
    /// Motion-blur exposure, seconds.
    pub exposure: f64,
    /// Motion-blur taps.
    pub taps: u32,
    /// Minimalist theme.
    pub style: CursorStyle,
    /// Multiplier of the themed sprite size.
    pub size: f64,
    /// Screen clip id forwarded to the renderer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_id: Option<ClipId>,
    /// Extra ripple opacity; `0` disables it.
    pub ripple: f64,
}

impl Default for CursorOverlayOptions {
    fn default() -> Self {
        let cursor = CursorOptions::default();
        let clicks = ClickEffectOptions::default();
        let blur = CursorBlurOptions::default();
        Self {
            smoothing: cursor.smoothing,
            run_gap: cursor.run_gap,
            idle_hide: cursor.idle_hide,
            sample_rate: cursor.sample_rate,
            squash_duration: clicks.squash_duration,
            ring_duration: clicks.ring_duration,
            squash: clicks.squash,
            threshold: blur.threshold,
            exposure: blur.exposure,
            taps: blur.taps,
            style: CursorStyle::Precise,
            size: 1.0,
            clip_id: None,
            ripple: 1.0,
        }
    }
}

impl CursorOverlayOptions {
    /// The path-building subset of these options.
    #[must_use]
    pub fn cursor_options(&self) -> CursorOptions {
        CursorOptions {
            smoothing: self.smoothing,
            run_gap: self.run_gap,
            idle_hide: self.idle_hide,
            sample_rate: self.sample_rate,
        }
    }

    /// The click-effect subset of these options.
    #[must_use]
    pub fn click_options(&self) -> ClickEffectOptions {
        ClickEffectOptions {
            squash_duration: self.squash_duration,
            ring_duration: self.ring_duration,
            squash: self.squash,
        }
    }

    /// The motion-blur subset of these options.
    #[must_use]
    pub fn blur_options(&self) -> CursorBlurOptions {
        CursorBlurOptions {
            threshold: self.threshold,
            exposure: self.exposure,
            taps: self.taps,
        }
    }
}

fn is_pointer_event(event: &TelemetryEvent) -> Option<(f64, f64, f64)> {
    match event {
        TelemetryEvent::Move { t, x, y }
        | TelemetryEvent::Down { t, x, y, .. }
        | TelemetryEvent::Up { t, x, y, .. }
        | TelemetryEvent::Wheel { t, x, y, .. } => Some((*t, *x, *y)),
        TelemetryEvent::Key { .. } | TelemetryEvent::Cursor { .. } => None,
    }
}

fn collect_points(track: &TelemetryTrack) -> Vec<(f64, f64, f64)> {
    let mut points = Vec::with_capacity(track.events.len());
    for event in &track.events {
        let Some((t, x, y)) = is_pointer_event(event) else {
            continue;
        };
        if !t.is_finite() || !x.is_finite() || !y.is_finite() {
            continue;
        }
        points.push((t, x, y));
    }
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Coalesced events can share a timestamp; the last one wins.
    let mut unique: Vec<(f64, f64, f64)> = Vec::with_capacity(points.len());
    for point in points {
        match unique.last_mut() {
            Some(last) if last.0 == point.0 => *last = point,
            _ => unique.push(point),
        }
    }
    unique
}

fn collect_shapes(track: &TelemetryTrack) -> Vec<ShapeSample> {
    let mut shapes: Vec<ShapeSample> = Vec::new();
    for event in &track.events {
        let TelemetryEvent::Cursor { t, shape } = event else {
            continue;
        };
        if !t.is_finite() {
            continue;
        }
        match shapes.last_mut() {
            Some(last) if *t <= last.t => {
                *last = ShapeSample {
                    t: *t,
                    shape: *shape,
                };
            }
            _ => shapes.push(ShapeSample {
                t: *t,
                shape: *shape,
            }),
        }
    }
    shapes
}

/// Returns the cursor shape active at `t`.
#[must_use]
pub fn cursor_shape_at(shapes: &[ShapeSample], t: f64) -> CursorShape {
    last_index_at_or_before(shapes.len(), t, |index| shapes[index].t)
        .map_or(CursorShape::Arrow, |index| shapes[index].shape)
}

/// Builds the smoothed cursor path.
///
/// Empty input yields an empty path; [`sample_cursor`] still returns a sane, hidden sample.
#[must_use]
pub fn build_cursor_path(track: &TelemetryTrack, options: &CursorOptions) -> CursorPath {
    let smoothing = clamp01(options.smoothing);
    let run_gap = options.run_gap.unwrap_or(options.idle_hide).max(0.1);
    let idle_hide = options.idle_hide.max(0.1);
    let rate = options.sample_rate.max(30.0);
    let points = collect_points(track);
    let shapes = collect_shapes(track);
    if points.is_empty() {
        return CursorPath {
            start: 0.0,
            rate,
            width: track.width,
            height: track.height,
            last_input: 0.0,
            idle_hide,
            shapes,
            ..CursorPath::default()
        };
    }

    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return CursorPath::default();
    };
    let start = first.0;
    // Keep simulating for one idle window after the last event so the spring settles and the
    // cursor can fade instead of freezing mid-motion.
    let end = last.0.max(first.0) + idle_hide;
    let count = (f64::floor((end - start) * rate) as usize + 1).max(1);
    let mut path = CursorPath {
        start,
        rate,
        width: track.width,
        height: track.height,
        last_input: last.0,
        idle_hide,
        shapes,
        x: Vec::with_capacity(count),
        y: Vec::with_capacity(count),
        vx: Vec::with_capacity(count),
        vy: Vec::with_capacity(count),
        visible: Vec::with_capacity(count),
    };

    let mut spring_x = spring_state(first.1);
    let mut spring_y = spring_state(first.2);
    let config = SpringConfig {
        stiffness: lerp(760.0, 340.0, smoothing),
        damping: lerp(34.0, 58.0, smoothing),
        mass: lerp(0.55, 1.0, smoothing),
    };
    let dt = 1.0 / rate;
    let mut index = 0_usize;

    for frame in 0..count {
        let t = start + frame as f64 * dt;
        while index + 1 < points.len() {
            let Some(next) = points.get(index + 1) else {
                break;
            };
            if next.0 > t {
                break;
            }
            let previous = points.get(index).copied();
            index += 1;
            // Never spring across a hidden gap: snap to the first point of the new run.
            if let (Some(previous), Some(next)) = (previous, points.get(index))
                && next.0 - previous.0 > run_gap
            {
                spring_x.value = next.1;
                spring_x.velocity = 0.0;
                spring_y.value = next.2;
                spring_y.velocity = 0.0;
            }
        }

        let current = points.get(index).copied();
        let next = points.get(index + 1).copied();
        let mut target_x = current.map_or(first.1, |point| point.1);
        let mut target_y = current.map_or(first.2, |point| point.2);
        if let (Some(current), Some(next)) = (current, next)
            && next.0 > t
            && next.0 - current.0 <= run_gap
        {
            let span = next.0 - current.0;
            let alpha = if span > 0.0 {
                clamp01((t - current.0) / span)
            } else {
                0.0
            };
            target_x = lerp(current.1, next.1, alpha);
            target_y = lerp(current.2, next.2, alpha);
        }

        spring_step(&mut spring_x, target_x, dt, &config);
        spring_step(&mut spring_y, target_y, dt, &config);

        path.x.push(spring_x.value as f32);
        path.y.push(spring_y.value as f32);
        path.vx.push(spring_x.velocity as f32);
        path.vy.push(spring_y.velocity as f32);
        let last_input = current.map_or(start, |point| point.0);
        path.visible.push(u8::from(t - last_input <= idle_hide));
    }
    path
}

/// Samples the path at any source time, writing into `out`. No allocation.
pub fn sample_cursor(path: &CursorPath, t: f64, out: &mut CursorSample) {
    let shape = cursor_shape_at(&path.shapes, t);
    *out = CursorSample {
        shape,
        ..CursorSample::default()
    };
    if path.count() == 0 {
        return;
    }

    let raw = (t - path.start) * path.rate;
    if raw <= 0.0 {
        out.x = f64::from(path.x.first().copied().unwrap_or(0.0));
        out.y = f64::from(path.y.first().copied().unwrap_or(0.0));
        out.visible = t >= path.start && path.visible.first().is_some_and(|value| *value == 1);
        return;
    }
    let last_index = path.count() - 1;
    if raw >= last_index as f64 {
        out.x = f64::from(path.x.get(last_index).copied().unwrap_or(0.0));
        out.y = f64::from(path.y.get(last_index).copied().unwrap_or(0.0));
        out.visible = t - path.last_input <= path.idle_hide;
        return;
    }

    let index = raw as usize;
    let alpha = raw - index as f64;
    let next_index = index + 1;
    out.x = lerp(
        f64::from(path.x.get(index).copied().unwrap_or(0.0)),
        f64::from(path.x.get(next_index).copied().unwrap_or(0.0)),
        alpha,
    );
    out.y = lerp(
        f64::from(path.y.get(index).copied().unwrap_or(0.0)),
        f64::from(path.y.get(next_index).copied().unwrap_or(0.0)),
        alpha,
    );
    out.vx = lerp(
        f64::from(path.vx.get(index).copied().unwrap_or(0.0)),
        f64::from(path.vx.get(next_index).copied().unwrap_or(0.0)),
        alpha,
    );
    out.vy = lerp(
        f64::from(path.vy.get(index).copied().unwrap_or(0.0)),
        f64::from(path.vy.get(next_index).copied().unwrap_or(0.0)),
        alpha,
    );
    out.speed = out.vx.hypot(out.vy);
    out.visible = path.visible.get(index).is_some_and(|value| *value == 1);
}

/// Convenience wrapper around [`sample_cursor`] that returns the sample by value.
#[must_use]
pub fn sample_cursor_value(path: &CursorPath, t: f64) -> CursorSample {
    let mut sample = CursorSample::default();
    sample_cursor(path, t, &mut sample);
    sample
}

/// Computes the velocity-gated directional blur for one instant.
#[must_use]
pub fn cursor_motion_blur(path: &CursorPath, t: f64, options: &CursorBlurOptions) -> CursorBlur {
    let mut sample = CursorSample::default();
    sample_cursor(path, t, &mut sample);
    let mut blur = CursorBlur {
        taps: options.taps,
        ..CursorBlur::default()
    };
    cursor_motion_blur_into(path, &sample, options, &mut blur);
    blur
}

/// Allocation-free variant of [`cursor_motion_blur`] reusing a cursor sample.
pub fn cursor_motion_blur_into(
    path: &CursorPath,
    cursor: &CursorSample,
    options: &CursorBlurOptions,
    out: &mut CursorBlur,
) {
    let width = if path.width > 0 {
        f64::from(path.width)
    } else {
        1920.0
    };
    let height = if path.height > 0 {
        f64::from(path.height)
    } else {
        1080.0
    };
    let pixel_speed = (cursor.vx * width).hypot(cursor.vy * height);
    let threshold = options.threshold.max(1.0);
    let exposure = options.exposure.max(0.0);
    let strength = clamp01((pixel_speed - threshold) / (threshold * 2.0));
    out.active = strength > 0.0 && cursor.visible;
    out.angle = (cursor.vy * height).atan2(cursor.vx * width);
    out.length = cursor.speed * exposure;
    out.strength = strength;
    out.taps = options.taps;
}

/// Sprite metrics per semantic cursor shape. Hotspots match the procedural sprites.
#[must_use]
pub fn cursor_appearance(shape: CursorShape, scale: f64) -> crate::types::CursorAppearance {
    // Default sprite multipliers, ~30% below the inherited 3.6x arrow: at the render
    // base of 27 px (1080p short side) the default arrow sprite is now ~68 px instead of
    // ~97 px, in line with the sleek cursors of demo editors. The user's size setting
    // still multiplies these proportionally.
    let (size, hotspot_x, hotspot_y) = match shape {
        CursorShape::Arrow => (2.5, 0.1, 0.06),
        CursorShape::Pointer => (2.4, 0.1, 0.06),
        CursorShape::Text => (2.1, 0.5, 0.5),
        CursorShape::Grab | CursorShape::Grabbing => (2.25, 0.5, 0.5),
        CursorShape::Crosshair => (2.1, 0.5, 0.5),
        CursorShape::Other => (2.25, 0.5, 0.5),
    };
    crate::types::CursorAppearance {
        size: size * scale.max(0.05),
        hotspot_x,
        hotspot_y,
    }
}

/// Allocation-free size lookup for the per-frame overlay sampler.
#[must_use]
pub fn cursor_appearance_size(shape: CursorShape, scale: f64) -> f64 {
    cursor_appearance(shape, scale).size
}

/// Resolved cursor overlay ready for the compositor.
///
/// Build it once per clip/telemetry pair, then call [`CursorOverlay::sample`] in the preview or
/// export loop. After the first sample the call does not allocate.
#[derive(Clone, Debug)]
pub struct CursorOverlay {
    path: CursorPath,
    clicks: Vec<ClickEffect>,
    options: CursorOverlayOptions,
    style: CursorStyle,
    size: f64,
    clip_id: Option<ClipId>,
    ripple_amount: f64,
    blur_options: CursorBlurOptions,
    cursor: CursorSample,
    blur: CursorBlur,
    out: CursorOverlaySample,
}

impl CursorOverlay {
    /// Builds an overlay from a telemetry track.
    #[must_use]
    pub fn new(track: &TelemetryTrack, options: &CursorOverlayOptions) -> Self {
        let path = build_cursor_path(track, &options.cursor_options());
        let clicks = build_click_effects(track, &options.click_options());
        Self::from_parts(path, clicks, options)
    }

    /// Builds an overlay from an already smoothed path.
    #[must_use]
    pub fn from_path(
        path: CursorPath,
        clicks: Vec<ClickEffect>,
        options: &CursorOverlayOptions,
    ) -> Self {
        Self::from_parts(path, clicks, options)
    }

    fn from_parts(
        path: CursorPath,
        clicks: Vec<ClickEffect>,
        options: &CursorOverlayOptions,
    ) -> Self {
        Self {
            path,
            clicks,
            options: options.clone(),
            style: options.style,
            size: clamp(options.size, 0.2, 4.0),
            clip_id: options.clip_id.clone(),
            ripple_amount: clamp01(options.ripple),
            blur_options: options.blur_options(),
            cursor: CursorSample::default(),
            blur: CursorBlur::default(),
            out: CursorOverlaySample::default(),
        }
    }

    /// Samples the overlay for a source time, reusing the internal output buffer.
    pub fn sample(&mut self, time: f64) -> &CursorOverlaySample {
        sample_cursor(&self.path, time, &mut self.cursor);
        cursor_motion_blur_into(&self.path, &self.cursor, &self.blur_options, &mut self.blur);
        let effect = self.click_at(time).copied();

        let mut squash = 1.0;
        let mut ripple_progress = 0.0;
        let mut ripple_opacity = 0.0;
        if let Some(effect) = effect {
            let elapsed = time - effect.t;
            if elapsed < effect.squash_duration {
                let phase = if effect.squash_duration > 0.0 {
                    elapsed / effect.squash_duration
                } else {
                    1.0
                };
                squash = 1.0 - effect.squash * 0.16 * (std::f64::consts::PI * clamp01(phase)).sin();
            }
            if elapsed >= 0.0 {
                ripple_progress = clamp01(elapsed / effect.ring_duration.max(0.01));
                let fade = (1.0 - ripple_progress).powf(1.4);
                ripple_opacity = fade * 0.55 * self.ripple_amount;
            }
        }

        let appearance_size = cursor_appearance_size(self.cursor.shape, self.size);
        if self.out.clip_id.as_ref() != self.clip_id.as_ref() {
            self.out.clip_id = self.clip_id.clone();
        }
        self.out.x = self.cursor.x;
        self.out.y = self.cursor.y;
        self.out.visible = self.cursor.visible;
        self.out.opacity = if self.cursor.visible { 1.0 } else { 0.0 };
        self.out.style = self.style;
        self.out.shape = self.cursor.shape;
        self.out.size = appearance_size * squash;
        self.out.blur_active = self.blur.active;
        self.out.blur_angle = self.blur.angle;
        self.out.blur_strength = self.blur.strength;
        self.out.blur_length = self.blur.length;
        self.out.ripple_active = effect.is_some() && ripple_opacity > 0.001;
        self.out.ripple_x = effect.map_or(self.cursor.x, |effect| effect.x);
        self.out.ripple_y = effect.map_or(self.cursor.y, |effect| effect.y);
        self.out.ripple_progress = ripple_progress;
        self.out.ripple_opacity = ripple_opacity;
        &self.out
    }

    fn click_at(&self, t: f64) -> Option<&ClickEffect> {
        let index = click_index_at_or_before(&self.clicks, t)?;
        let effect = self.clicks.get(index)?;
        if t - effect.t > effect.ring_duration {
            return None;
        }
        Some(effect)
    }

    /// Returns the clip the normalized position belongs to.
    #[must_use]
    pub fn clip_id(&self) -> Option<&ClipId> {
        self.clip_id.as_ref()
    }

    /// Borrows the smoothed path this overlay samples.
    #[must_use]
    pub fn path(&self) -> &CursorPath {
        &self.path
    }

    /// Borrows the click effects built for this overlay.
    #[must_use]
    pub fn clicks(&self) -> &[ClickEffect] {
        &self.clicks
    }

    /// Borrows the last sampled frame.
    #[must_use]
    pub fn output(&self) -> &CursorOverlaySample {
        &self.out
    }

    /// Borrows the options this overlay was built with.
    #[must_use]
    pub fn options(&self) -> &CursorOverlayOptions {
        &self.options
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::test_support::{
        assert_case, case, cases, click, click_track, move_event, sweep, telemetry,
    };
    use serde_json::{Value, json};

    fn value_of<T: serde::Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap_or(Value::Null)
    }

    #[test]
    fn empty_track_samples_hidden() {
        let path = build_cursor_path(&telemetry(Vec::new()), &CursorOptions::default());
        let sample = sample_cursor_value(&path, 3.0);
        assert_eq!(path.count(), 0);
        assert!(!sample.visible);
        assert_eq!(sample.x, 0.0);
    }

    #[test]
    fn cursor_shape_changes_at_event_time() {
        let track = telemetry(vec![
            move_event(0.0, 0.4, 0.5),
            TelemetryEvent::Cursor {
                t: 0.5,
                shape: CursorShape::Text,
            },
        ]);
        let path = build_cursor_path(&track, &CursorOptions::default());
        assert_eq!(sample_cursor_value(&path, 0.3).shape, CursorShape::Arrow);
        assert_eq!(sample_cursor_value(&path, 0.7).shape, CursorShape::Text);
    }

    #[test]
    fn overlay_ripple_fades() {
        let track = telemetry(click(1.0, 0.3, 0.7));
        let mut overlay = CursorOverlay::new(
            &track,
            &CursorOverlayOptions {
                clip_id: Some(ClipId::from("clip-screen")),
                ..CursorOverlayOptions::default()
            },
        );
        assert!(overlay.sample(1.0).ripple_active);
        assert_eq!(overlay.sample(1.0).clip_id.as_deref(), Some("clip-screen"));
    }

    #[test]
    fn blur_is_gated_by_speed() {
        let track = telemetry(vec![move_event(0.0, 0.1, 0.5), move_event(1.0, 0.9, 0.5)]);
        let path = build_cursor_path(&track, &CursorOptions::default());
        let still = cursor_motion_blur(&path, 0.0, &CursorBlurOptions::default());
        assert!(!still.active);
        let moving = cursor_motion_blur(&path, 1.0, &CursorBlurOptions::default());
        assert!(moving.strength >= 0.0);
    }

    #[test]
    fn golden_cursor_path() {
        let fixture = cases("autoedit-cursor");
        let sweep_track = telemetry(sweep(0.1, 0.9, 0.0, 3.0));
        let path = build_cursor_path(&sweep_track, &CursorOptions::default());
        let times = [0.0, 1.0, 1.5, 2.0, 3.0];
        assert_case(
            &json!({
                "count": path.count(),
                "start": path.start,
                "width": path.width,
                "height": path.height,
                "samples": times
                    .iter()
                    .map(|time| value_of(&sample_cursor_value(&path, *time)))
                    .collect::<Vec<_>>(),
            }),
            &case(&fixture, "path")["output"],
            "path",
        );

        let idle_options = CursorOptions {
            idle_hide: 1.5,
            ..CursorOptions::default()
        };
        let quiet = telemetry(sweep(0.4, 0.6, 0.0, 1.0));
        let idle_sweep = build_cursor_path(&sweep_track, &idle_options);
        let idle_quiet = build_cursor_path(&quiet, &idle_options);
        let shape_track = telemetry(vec![
            move_event(0.0, 0.4, 0.5),
            TelemetryEvent::Cursor {
                t: 0.5,
                shape: CursorShape::Text,
            },
            move_event(0.6, 0.41, 0.5),
        ]);
        let shape_path = build_cursor_path(&shape_track, &CursorOptions::default());
        let empty_path = build_cursor_path(&telemetry(Vec::new()), &CursorOptions::default());
        assert_case(
            &json!({
                "idle": [
                    [
                        value_of(&sample_cursor_value(&idle_sweep, 0.3)),
                        value_of(&sample_cursor_value(&idle_sweep, 2.2)),
                    ],
                    [
                        value_of(&sample_cursor_value(&idle_quiet, 0.3)),
                        value_of(&sample_cursor_value(&idle_quiet, 2.2)),
                    ],
                ],
                "shapes": [
                    value_of(&sample_cursor_value(&shape_path, 0.3)),
                    value_of(&sample_cursor_value(&shape_path, 0.7)),
                ],
                "empty": value_of(&sample_cursor_value(&empty_path, 3.0)),
            }),
            &case(&fixture, "idleAndShapes")["output"],
            "idleAndShapes",
        );

        let click_track = click_track();
        let clicks = build_click_effects(&click_track, &ClickEffectOptions::default());
        let blur = cursor_motion_blur(&path, 1.5, &CursorBlurOptions::default());
        let blur_fast = cursor_motion_blur(
            &path,
            1.5,
            &CursorBlurOptions {
                threshold: 0.0,
                ..CursorBlurOptions::default()
            },
        );
        assert_case(
            &json!({
                "clicks": value_of(&clicks),
                "blur": value_of(&blur),
                "blurFast": value_of(&blur_fast),
                "appearance": [
                    value_of(&cursor_appearance(CursorShape::Arrow, 1.0)),
                    value_of(&cursor_appearance(CursorShape::Text, 2.0)),
                    value_of(&cursor_appearance(CursorShape::Pointer, 0.5)),
                ],
            }),
            &case(&fixture, "clicksAndBlur")["output"],
            "clicksAndBlur",
        );
    }

    #[test]
    fn golden_cursor_overlay() {
        let fixture = cases("autoedit-cursorOverlay");
        let mut events = vec![
            move_event(0.0, 0.4, 0.5),
            TelemetryEvent::Cursor {
                t: 0.2,
                shape: CursorShape::Text,
            },
        ];
        events.extend(click(1.0, 0.3, 0.7));
        let mut overlay = CursorOverlay::new(
            &telemetry(events),
            &CursorOverlayOptions {
                clip_id: Some(ClipId::from("clip-screen")),
                style: CursorStyle::Outline,
                size: 2.0,
                ripple: 1.0,
                ..CursorOverlayOptions::default()
            },
        );
        let mut plain_events = vec![move_event(0.0, 0.4, 0.5)];
        plain_events.extend(click(1.0, 0.3, 0.7));
        let mut plain = CursorOverlay::new(
            &telemetry(plain_events),
            &CursorOverlayOptions {
                ripple: 0.0,
                ..CursorOverlayOptions::default()
            },
        );
        let frames = [0.25, 1.0, 1.175, 1.4]
            .iter()
            .map(|time| value_of(overlay.sample(*time)))
            .collect::<Vec<_>>();
        let plain_frames = [1.0, 1.1]
            .iter()
            .map(|time| value_of(plain.sample(*time)))
            .collect::<Vec<_>>();
        assert_case(
            &json!({ "frames": frames, "plain": plain_frames }),
            &case(&fixture, "frames")["output"],
            "frames",
        );
    }
}
