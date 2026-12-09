//! Preview fitting, zoom and pan.
//!
//! The stage shows the project at one of two base fits: **Fit** letterboxes the whole composition
//! inside the visible stage; **Fill** covers the stage and deliberately crops the overflow. The
//! user may then zoom and pan around that base. All math lives here, framework-free, so the
//! gesture tests can drive it without a window.

use ezdit_core::{Point, Rect, Size, Viewport};
use ezdit_editor::preview_viewport::write_fit_viewport;

/// Smallest zoom relative to the base fit.
pub const MIN_ZOOM_FACTOR: f64 = 0.2;
/// Largest zoom relative to the base fit.
pub const MAX_ZOOM_FACTOR: f64 = 6.0;
/// The display scale is never sampled above this, matching the PWA's cap.
pub const DPR_CAP: f64 = 2.0;
/// Smallest offscreen target side, in pixels.
const MIN_TARGET_SIDE: f64 = 16.0;
/// Largest offscreen target side, in pixels; keeps a 8K canvas bounded on modest GPUs.
const MAX_TARGET_SIDE: f64 = 4096.0;
/// Widest playback target. Active playback keeps the compositor comfortably under 4 ms.
pub const MAX_PLAYBACK_WIDTH: u32 = 1280;
/// Tallest playback target.
pub const MAX_PLAYBACK_HEIGHT: u32 = 720;

/// Caps a render size for active playback, preserving the composition's aspect.
///
/// A paused or scrubbing preview renders at full resolution; once the transport is running the
/// target is bounded so a 4K stage never costs a 4K composite for a picture that is only on
/// screen for 16 ms.
#[must_use]
pub fn cap_for_playback(pixels: [u32; 2]) -> [u32; 2] {
    let width = f64::from(pixels[0].max(1));
    let height = f64::from(pixels[1].max(1));
    let scale = (f64::from(MAX_PLAYBACK_WIDTH) / width)
        .min(f64::from(MAX_PLAYBACK_HEIGHT) / height)
        .min(1.0);
    if scale >= 1.0 {
        return [pixels[0].max(1), pixels[1].max(1)];
    }
    let capped_width = (width * scale).round().max(2.0) as u32;
    let capped_height = (height * scale).round().max(2.0) as u32;
    [
        capped_width.min(MAX_PLAYBACK_WIDTH),
        capped_height.min(MAX_PLAYBACK_HEIGHT),
    ]
}

/// How the composition fills the stage before any manual zoom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FitMode {
    /// The whole composition is visible, letterboxed.
    #[default]
    Fit,
    /// The composition covers the stage; the overflow is cropped.
    Fill,
}

impl FitMode {
    /// Maps the shell's segmented-control index (0 = Fit, 1 = Fill).
    #[must_use]
    pub fn from_index(index: usize) -> Self {
        if index == 0 { Self::Fit } else { Self::Fill }
    }
}

/// One manual view: offsets in stage points and a scale relative to project pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ManualView {
    /// Horizontal offset of the composition inside the stage, in points.
    pub offset_x: f64,
    /// Vertical offset of the composition inside the stage, in points.
    pub offset_y: f64,
    /// Stage points per project pixel.
    pub scale: f64,
}

/// The preview's viewport and measured stage size.
#[derive(Clone, Debug)]
pub struct ViewportState {
    /// Current fit mode.
    pub fit: FitMode,
    /// Stage size in points, as last reported by layout.
    pub stage: Size,
    /// Project canvas size in pixels.
    pub canvas: Size,
    /// Manual zoom/pan; `None` follows the base fit.
    pub manual: Option<ManualView>,
    /// Base fit computed from `fit`, `stage` and `canvas`.
    pub base: Viewport,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            fit: FitMode::Fit,
            stage: Size::new(1.0, 1.0),
            canvas: Size::new(1920.0, 1080.0),
            manual: None,
            base: Viewport::default(),
        }
    }
}

impl ViewportState {
    /// Creates the state for a project canvas.
    #[must_use]
    pub fn new(canvas_width: f64, canvas_height: f64) -> Self {
        let mut state = Self::default();
        state.set_canvas(canvas_width, canvas_height);
        state
    }

    /// Updates the project canvas, resetting a manual view when the aspect changes.
    pub fn set_canvas(&mut self, width: f64, height: f64) {
        let width = if width.is_finite() && width > 0.0 {
            width
        } else {
            1920.0
        };
        let height = if height.is_finite() && height > 0.0 {
            height
        } else {
            1080.0
        };
        if (self.canvas.width - width).abs() > 0.5 || (self.canvas.height - height).abs() > 0.5 {
            self.canvas = Size::new(width, height);
            self.manual = None;
        }
        self.recompute();
    }

    /// Records the stage size reported by layout and recomputes the base fit.
    ///
    /// Returns `true` when the geometry changed, so the caller can request a redraw.
    pub fn layout(&mut self, width: f32, height: f32) -> bool {
        let width = f64::from(width).max(1.0);
        let height = f64::from(height).max(1.0);
        if (self.stage.width - width).abs() < 0.5 && (self.stage.height - height).abs() < 0.5 {
            return false;
        }
        self.stage = Size::new(width, height);
        self.recompute();
        true
    }

    /// Switches between Fit and Fill, dropping any manual zoom.
    pub fn set_fit(&mut self, fit: FitMode) {
        if self.fit != fit {
            self.fit = fit;
            self.manual = None;
            self.recompute();
        }
    }

    fn recompute(&mut self) {
        let mut viewport = Viewport::default();
        match self.fit {
            FitMode::Fit => {
                write_fit_viewport(
                    &mut viewport,
                    self.canvas.width,
                    self.canvas.height,
                    self.stage.width,
                    self.stage.height,
                    0.0,
                    None,
                );
            }
            FitMode::Fill => {
                let scale = (self.stage.width / self.canvas.width)
                    .max(self.stage.height / self.canvas.height)
                    .max(1e-6);
                viewport.scale = scale;
                viewport.offset_x = (self.stage.width - self.canvas.width * scale) / 2.0;
                viewport.offset_y = (self.stage.height - self.canvas.height * scale) / 2.0;
            }
        }
        self.base = viewport;
    }

    /// The viewport currently drawn: manual zoom when present, otherwise the base fit.
    #[must_use]
    pub fn effective(&self) -> Viewport {
        match self.manual {
            Some(manual) => Viewport {
                offset_x: manual.offset_x,
                offset_y: manual.offset_y,
                scale: manual.scale,
            },
            None => self.base,
        }
    }

    /// True when the user has zoomed or panned away from the base fit.
    #[must_use]
    pub fn is_manual(&self) -> bool {
        self.manual.is_some()
    }

    /// Drops any manual zoom and returns to the base fit.
    pub fn reset(&mut self) {
        self.manual = None;
    }

    /// Zooms by `factor` around a stage-space anchor point.
    ///
    /// Returns `true` when the viewport changed. The anchor stays under the pointer.
    pub fn zoom_at(&mut self, anchor: Point, factor: f64) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let current = self.effective();
        let min = (self.base.scale * MIN_ZOOM_FACTOR).max(1e-4);
        let max = (self.base.scale * MAX_ZOOM_FACTOR).max(min);
        let scale = (current.scale * factor).clamp(min, max);
        if (scale - current.scale).abs() < 1e-9 {
            return false;
        }
        let ratio = scale / current.scale;
        self.manual = Some(ManualView {
            scale,
            offset_x: anchor.x - (anchor.x - current.offset_x) * ratio,
            offset_y: anchor.y - (anchor.y - current.offset_y) * ratio,
        });
        true
    }

    /// Sets an absolute zoom, centred on the composition.
    ///
    /// Used by the preview header's `100%` and `Center` controls.
    pub fn set_scale_centered(&mut self, scale: f64) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let min = (self.base.scale * MIN_ZOOM_FACTOR).max(1e-4);
        let max = (self.base.scale * MAX_ZOOM_FACTOR).max(min);
        let scale = scale.clamp(min, max);
        self.manual = Some(ManualView {
            scale,
            offset_x: (self.stage.width - self.canvas.width * scale) / 2.0,
            offset_y: (self.stage.height - self.canvas.height * scale) / 2.0,
        });
    }

    /// Pans the manual view by a stage-space delta.
    #[allow(dead_code)]
    pub fn pan_by(&mut self, dx: f64, dy: f64) -> bool {
        if dx.abs() < f64::EPSILON && dy.abs() < f64::EPSILON {
            return false;
        }
        let current = self.effective();
        self.manual = Some(ManualView {
            offset_x: current.offset_x + dx,
            offset_y: current.offset_y + dy,
            scale: current.scale,
        });
        true
    }

    /// Maps a stage-space point to project pixels through the base viewport.
    #[allow(dead_code)]
    #[must_use]
    pub fn stage_to_project(&self, point: Point) -> Point {
        let viewport = self.effective();
        let scale = if viewport.scale > 0.0 {
            viewport.scale
        } else {
            1.0
        };
        Point::new(
            (point.x - viewport.offset_x) / scale,
            (point.y - viewport.offset_y) / scale,
        )
    }

    /// Maps a project-space point to stage points.
    #[allow(dead_code)]
    #[must_use]
    pub fn project_to_stage(&self, point: Point) -> Point {
        let viewport = self.effective();
        Point::new(
            viewport.offset_x + point.x * viewport.scale,
            viewport.offset_y + point.y * viewport.scale,
        )
    }

    /// Maps a project-space rectangle to stage points.
    #[allow(dead_code)]
    #[must_use]
    pub fn rect_to_stage(&self, rect: Rect) -> Rect {
        let viewport = self.effective();
        Rect::new(
            viewport.offset_x + rect.x * viewport.scale,
            viewport.offset_y + rect.y * viewport.scale,
            rect.width * viewport.scale,
            rect.height * viewport.scale,
        )
    }

    /// Renders the compositor at the composition's real pixel size, capped at 2× DPR.
    ///
    /// **Fit** targets the exact project aspect (16:9 by default) at the size the composition
    /// occupies in the stage, so the canvas never stretches: Rune letterboxes the finished image
    /// into the stage. **Fill** targets the whole stage and deliberately crops.
    ///
    /// Returns `[width, height]` in pixels for the offscreen target.
    #[must_use]
    pub fn render_size(&self, dpr: f64) -> [u32; 2] {
        let dpr = if dpr.is_finite() {
            dpr.clamp(1.0, DPR_CAP)
        } else {
            1.0
        };
        let canvas_width = self.canvas.width.max(1.0);
        let canvas_height = self.canvas.height.max(1.0);
        match self.fit {
            FitMode::Fit => {
                // Fit renders only the composition rect. Never sample above one target pixel per
                // project pixel, so a huge stage does not pay for invisible supersampling.
                let base_scale = self.base.scale.max(1e-6);
                let width = (canvas_width * base_scale * dpr)
                    .min(canvas_width * dpr)
                    .clamp(MIN_TARGET_SIDE, MAX_TARGET_SIDE);
                // Derive height from the locked aspect, so clamping never distorts the canvas.
                let height = (width * canvas_height / canvas_width)
                    .round()
                    .clamp(MIN_TARGET_SIDE, MAX_TARGET_SIDE);
                [width.round() as u32, height as u32]
            }
            FitMode::Fill => [
                (self.stage.width * dpr)
                    .round()
                    .clamp(MIN_TARGET_SIDE, MAX_TARGET_SIDE) as u32,
                (self.stage.height * dpr)
                    .round()
                    .clamp(MIN_TARGET_SIDE, MAX_TARGET_SIDE) as u32,
            ],
        }
    }

    /// Maps the effective Fit/Fill/zoom view into the offscreen target's pixels.
    ///
    /// The Fit target is exactly the composition rect, so the base transform is the identity and
    /// manual zoom/pan is expressed relative to it. The Fill target is the whole stage and uses
    /// the stage-space transform unchanged.
    #[must_use]
    pub fn target_viewport(&self, pixels: [u32; 2]) -> Option<Viewport> {
        let px_width = f64::from(pixels[0]);
        if !px_width.is_finite() || px_width <= 0.0 {
            return None;
        }
        let view = self.effective();
        match self.fit {
            FitMode::Fit => {
                let base_scale = self.base.scale.max(1e-6);
                // Target pixels per stage point: the image is fitted into the composition rect.
                let ratio = px_width / (self.canvas.width.max(1.0) * base_scale);
                Some(Viewport {
                    offset_x: (view.offset_x - self.base.offset_x) * ratio,
                    offset_y: (view.offset_y - self.base.offset_y) * ratio,
                    scale: view.scale * ratio,
                })
            }
            FitMode::Fill => {
                let ratio = px_width / self.stage.width.max(1.0);
                Some(Viewport {
                    offset_x: view.offset_x * ratio,
                    offset_y: view.offset_y * ratio,
                    scale: view.scale * ratio,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ViewportState {
        let mut state = ViewportState::new(1920.0, 1080.0);
        state.layout(960.0, 540.0);
        state
    }

    #[test]
    fn fit_letterboxes_a_wider_stage() {
        let mut state = state();
        state.layout(800.0, 800.0);
        let viewport = state.effective();
        assert!((viewport.scale - 800.0 / 1920.0).abs() < 1e-9);
        assert!(viewport.offset_y > 0.0, "letterboxed vertically");
        assert_eq!(viewport.offset_y * 2.0 + 1080.0 * viewport.scale, 800.0);
    }

    #[test]
    fn fill_covers_the_stage() {
        let mut state = state();
        state.set_fit(FitMode::Fill);
        let viewport = state.effective();
        assert!(viewport.scale >= 960.0 / 1920.0);
        assert!(viewport.scale >= 540.0 / 1080.0);
    }

    #[test]
    fn zoom_keeps_the_anchor_under_the_pointer() {
        let mut state = state();
        let anchor = Point::new(240.0, 135.0);
        let before = state.stage_to_project(anchor);
        assert!(state.zoom_at(anchor, 2.0));
        let after = state.stage_to_project(anchor);
        assert!((before.x - after.x).abs() < 1e-6);
        assert!((before.y - after.y).abs() < 1e-6);
    }

    #[test]
    fn zoom_is_clamped_and_reset_restores_the_fit() {
        let mut state = state();
        let base = state.effective();
        state.zoom_at(Point::new(0.0, 0.0), 1e9);
        let max = state.effective().scale;
        assert!((max - base.scale * MAX_ZOOM_FACTOR).abs() < 1e-6);
        state.zoom_at(Point::new(0.0, 0.0), 1e-9);
        let min = state.effective().scale;
        assert!((min - base.scale * MIN_ZOOM_FACTOR).abs() < 1e-6);
        state.reset();
        assert!(!state.is_manual());
        assert_eq!(state.effective(), base);
    }

    #[test]
    fn panning_moves_the_composition() {
        let mut state = state();
        let before = state.effective();
        assert!(state.pan_by(12.0, -8.0));
        let after = state.effective();
        assert!((after.offset_x - before.offset_x - 12.0).abs() < 1e-9);
        assert!((after.offset_y - before.offset_y + 8.0).abs() < 1e-9);
    }

    #[test]
    fn render_size_locks_the_project_aspect_and_caps_dpr() {
        let mut state = state();
        state.layout(1280.0, 720.0);
        assert_eq!(state.render_size(4.0), [2560, 1440]);
        assert_eq!(state.render_size(f64::NAN), [1280, 720]);

        // A square stage keeps the canvas at 16:9; the surface letterboxes the rest.
        state.layout(800.0, 800.0);
        assert_eq!(state.render_size(1.0), [800, 450]);
        assert_eq!(state.render_size(2.0), [1600, 900]);

        // A wide stage still renders exactly the composition rect.
        state.layout(2400.0, 900.0);
        assert_eq!(state.render_size(1.0), [1600, 900]);
    }

    #[test]
    fn fill_targets_the_stage_instead_of_the_canvas() {
        let mut state = state();
        state.layout(800.0, 800.0);
        state.set_fit(FitMode::Fill);
        assert_eq!(state.render_size(1.0), [800, 800]);
    }

    #[test]
    fn target_viewport_is_identity_at_the_fit() {
        let mut state = state();
        state.layout(800.0, 800.0);
        let pixels = state.render_size(1.0);
        let viewport = state
            .target_viewport(pixels)
            .expect("the target has a viewport");
        assert!((viewport.offset_x).abs() < 1e-6);
        assert!((viewport.offset_y).abs() < 1e-6);
        assert!((viewport.scale - pixels[0] as f64 / 1920.0).abs() < 1e-6);
    }

    #[test]
    fn target_viewport_keeps_zoom_relative_to_the_fit() {
        let mut state = state();
        state.layout(800.0, 800.0);
        let base = state.target_viewport(state.render_size(1.0)).expect("base");
        let centre = Point::new(400.0, 400.0);
        assert!(state.zoom_at(centre, 2.0));
        let zoomed = state
            .target_viewport(state.render_size(1.0))
            .expect("zoomed");
        assert!((zoomed.scale - base.scale * 2.0).abs() < 1e-6);
        assert!(zoomed.offset_x <= 0.0, "zoom crops around the anchor");
    }

    #[test]
    fn playback_cap_keeps_the_aspect_and_full_quality_when_small() {
        assert_eq!(cap_for_playback([960, 540]), [960, 540]);
        assert_eq!(cap_for_playback([1920, 1080]), [1280, 720]);
        assert_eq!(cap_for_playback([2560, 1440]), [1280, 720]);
        let tall = cap_for_playback([800, 1600]);
        assert_eq!(tall[0], 360, "height is the limiting side");
        assert_eq!(tall[1], 720);
    }

    #[test]
    fn fit_mode_maps_from_the_shell_index() {
        assert_eq!(FitMode::from_index(0), FitMode::Fit);
        assert_eq!(FitMode::from_index(1), FitMode::Fill);
        assert_eq!(FitMode::from_index(9), FitMode::Fill);
    }
}
