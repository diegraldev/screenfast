//! The preview's direct-manipulation state machine.
//!
//! Pure geometry and document deltas only: no Rune, no GPU. The overlay turns pointer samples
//! into project-space points, this module turns them into transforms, crops and blur rectangles,
//! and [`crate::preview`] commits them to the store inside one transaction per gesture.

use ezdit_core::{Point, Rect, Size, Viewport};
use ezdit_editor::preview_gestures::{
    self, Camera, ResizeHandle, ResizeOptions, RotateOptions, SelectableClip, SnapGuide,
    SnapOptions,
};
use ezdit_model::{
    BlurBlock, BlurBlockId, CaptionId, ClipId, ClipKind, CropRect, KeystrokeId, TextPlacement,
    Transform,
};

/// A text overlay item that can be dragged/resized on the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextTarget {
    /// A caption block.
    Caption(CaptionId),
    /// A keystroke chip.
    Keystroke(KeystrokeId),
}

/// The topmost layer under a point, in strict canvas z-order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerHit {
    /// A caption (topmost).
    Caption(CaptionId),
    /// A keystroke chip (topmost, with captions).
    Keystroke(KeystrokeId),
    /// A blur block.
    Blur(BlurBlockId),
    /// A webcam clip (always over screen/video clips).
    Webcam(ClipId),
    /// A screen/video/image clip (the bottom layer).
    Clip(ClipId),
}

fn rect_contains(rect: &Rect, point: Point) -> bool {
    point.x >= rect.x
        && point.x <= rect.x + rect.width
        && point.y >= rect.y
        && point.y <= rect.y + rect.height
}

/// Resolves the topmost layer under `point` (project pixels) in strict z-order:
/// captions/keystrokes first, then blur blocks, then webcam clips, then the
/// screen/video clip (the bottom/background layer). Within a layer the last rect in
/// the slice wins, matching painter's order. An overlay on top of the video must
/// therefore select the overlay, never the video behind it.
#[must_use]
pub fn topmost_layer_hit(
    point: Point,
    captions: &[(CaptionId, Rect)],
    keystrokes: &[(KeystrokeId, Rect)],
    blurs: &[(BlurBlockId, Rect)],
    clips: &[(ClipId, ClipKind, Rect)],
) -> Option<LayerHit> {
    for (id, rect) in captions.iter().rev() {
        if rect_contains(rect, point) {
            return Some(LayerHit::Caption(id.clone()));
        }
    }
    for (id, rect) in keystrokes.iter().rev() {
        if rect_contains(rect, point) {
            return Some(LayerHit::Keystroke(id.clone()));
        }
    }
    for (id, rect) in blurs.iter().rev() {
        if rect_contains(rect, point) {
            return Some(LayerHit::Blur(id.clone()));
        }
    }
    for kind_pass in [ClipKind::Webcam, ClipKind::Screen] {
        for (id, kind, rect) in clips.iter().rev() {
            let webcam = *kind == ClipKind::Webcam;
            let matches_kind = if kind_pass == ClipKind::Webcam {
                webcam
            } else {
                !webcam
            };
            if matches_kind && rect_contains(rect, point) {
                return Some(if webcam {
                    LayerHit::Webcam(id.clone())
                } else {
                    LayerHit::Clip(id.clone())
                });
            }
        }
    }
    None
}

/// Smallest normalized crop edge.
pub const MIN_CROP: f64 = 0.02;
/// Smallest blur block side in project pixels.
pub const MIN_BLUR: f64 = 12.0;
/// Snap distance in screen points, converted to project pixels per gesture.
pub const SNAP_SCREEN_PX: f64 = 8.0;

/// A live gesture. `start` is the project-space point where the pointer went down.
#[derive(Clone, Debug)]
pub struct Gesture {
    kind: Kind,
    start: Point,
    viewport: Viewport,
    camera: Camera,
    canvas: Size,
    safe_area: Option<Rect>,
    targets: Vec<Rect>,
}

#[derive(Clone, Debug)]
enum Kind {
    Move {
        origins: Vec<(ClipId, Transform)>,
        bubble: Option<ClipId>,
    },
    Resize {
        id: ClipId,
        origin: Transform,
        handle: ResizeHandle,
    },
    Rotate {
        id: ClipId,
        origin: Transform,
    },
    Marquee {
        base: Vec<ClipId>,
        clips: Vec<SelectableClip>,
    },
    Crop {
        id: ClipId,
        origin: CropRect,
        handle: ResizeHandle,
        frame: Size,
    },
    BlurMove {
        id: BlurBlockId,
        origin: BlurBlock,
        origin_rect: Rect,
    },
    BlurResize {
        id: BlurBlockId,
        origin: BlurBlock,
        origin_rect: Rect,
        handle: ResizeHandle,
    },
    TextMove {
        target: TextTarget,
        origin_rect: Rect,
        origin_scale: f64,
    },
    TextResize {
        target: TextTarget,
        origin_rect: Rect,
        origin_scale: f64,
        handle: ResizeHandle,
    },
}

/// What one pointer sample produced.
#[derive(Clone, Debug, Default)]
pub struct Update {
    /// New transforms for moved/resized/rotated clips.
    pub transforms: Vec<(ClipId, Transform)>,
    /// New crop for a crop gesture.
    pub crop: Option<(ClipId, CropRect)>,
    /// New blur block for a blur gesture.
    pub blur: Option<BlurBlock>,
    /// New placement for a caption/keystroke drag or resize.
    pub text_placement: Option<(TextTarget, TextPlacement)>,
    /// Alignment guides to draw this frame.
    pub guides: Vec<SnapGuide>,
    /// Marquee rectangle in project space.
    pub marquee: Option<Rect>,
}

/// Inputs shared by every gesture.
#[derive(Clone, Debug)]
pub struct GestureContext {
    /// Project canvas in pixels.
    pub canvas: Size,
    /// Compositor camera at the press.
    pub camera: Camera,
    /// Preview mapping at the press.
    pub viewport: Viewport,
    /// Padded safe area for magnetic padding snaps.
    pub safe_area: Option<Rect>,
    /// Axis-aligned bounds of the other visible clips.
    pub targets: Vec<Rect>,
}

impl GestureContext {
    fn snap_threshold(&self) -> f64 {
        SNAP_SCREEN_PX / (self.viewport.scale * self.camera.scale).max(1e-4)
    }

    fn snap_options(&self) -> SnapOptions {
        SnapOptions {
            canvas: self.canvas,
            targets: self.targets.clone(),
            safe_area: self.safe_area,
            threshold: self.snap_threshold(),
        }
    }
}

impl Gesture {
    /// Starts moving clips. `origins` are the transforms at the press.
    #[must_use]
    pub fn move_clips(
        context: &GestureContext,
        start: Point,
        origins: Vec<(ClipId, Transform)>,
        bubble: Option<ClipId>,
    ) -> Self {
        Self::new(Kind::Move { origins, bubble }, context, start)
    }

    /// Starts resizing one clip from a handle.
    #[must_use]
    pub fn resize_clip(
        context: &GestureContext,
        start: Point,
        id: ClipId,
        origin: Transform,
        handle: ResizeHandle,
    ) -> Self {
        Self::new(Kind::Resize { id, origin, handle }, context, start)
    }

    /// Starts rotating one clip.
    #[must_use]
    pub fn rotate_clip(
        context: &GestureContext,
        start: Point,
        id: ClipId,
        origin: Transform,
    ) -> Self {
        Self::new(Kind::Rotate { id, origin }, context, start)
    }

    /// Starts a marquee selection.
    #[must_use]
    pub fn marquee(
        context: &GestureContext,
        start: Point,
        base: Vec<ClipId>,
        clips: Vec<SelectableClip>,
    ) -> Self {
        Self::new(Kind::Marquee { base, clips }, context, start)
    }

    /// Starts resizing a clip's normalized crop.
    #[must_use]
    pub fn crop_clip(
        context: &GestureContext,
        start: Point,
        id: ClipId,
        origin: CropRect,
        handle: ResizeHandle,
        frame: Size,
    ) -> Self {
        Self::new(
            Kind::Crop {
                id,
                origin,
                handle,
                frame,
            },
            context,
            start,
        )
    }

    /// Starts moving a blur block.
    #[must_use]
    pub fn move_blur(context: &GestureContext, start: Point, origin: BlurBlock) -> Self {
        let id = origin.id.clone();
        let origin_rect = blur_project_rect(&origin, context.canvas);
        Self::new(
            Kind::BlurMove {
                id,
                origin,
                origin_rect,
            },
            context,
            start,
        )
    }

    /// Starts moving a caption or keystroke chip by its project-space rect.
    #[must_use]
    pub fn move_text(
        context: &GestureContext,
        start: Point,
        target: TextTarget,
        origin_rect: Rect,
        origin_scale: f64,
    ) -> Self {
        Self::new(
            Kind::TextMove {
                target,
                origin_rect,
                origin_scale,
            },
            context,
            start,
        )
    }

    /// Starts resizing a caption or keystroke chip (uniform scale from any handle).
    #[must_use]
    pub fn resize_text(
        context: &GestureContext,
        start: Point,
        target: TextTarget,
        origin_rect: Rect,
        origin_scale: f64,
        handle: ResizeHandle,
    ) -> Self {
        Self::new(
            Kind::TextResize {
                target,
                origin_rect,
                origin_scale,
                handle,
            },
            context,
            start,
        )
    }

    /// Starts resizing a blur block.
    #[must_use]
    pub fn resize_blur(
        context: &GestureContext,
        start: Point,
        origin: BlurBlock,
        handle: ResizeHandle,
    ) -> Self {
        let id = origin.id.clone();
        let origin_rect = blur_project_rect(&origin, context.canvas);
        Self::new(
            Kind::BlurResize {
                id,
                origin,
                origin_rect,
                handle,
            },
            context,
            start,
        )
    }

    fn new(kind: Kind, context: &GestureContext, start: Point) -> Self {
        Self {
            kind,
            start,
            viewport: context.viewport,
            camera: context.camera,
            canvas: context.canvas,
            safe_area: context.safe_area,
            targets: context.targets.clone(),
        }
    }

    fn context(&self) -> GestureContext {
        GestureContext {
            canvas: self.canvas,
            camera: self.camera,
            viewport: self.viewport,
            safe_area: self.safe_area,
            targets: self.targets.clone(),
        }
    }

    /// Applies a pointer sample at a project-space point.
    ///
    /// `keep_aspect` is the overlay's aspect-lock toggle (Shift is not readable during a Rune
    /// drag, so it is a persistent control instead).
    pub fn update(&self, world: Point, keep_aspect: bool) -> Update {
        match &self.kind {
            Kind::Move { origins, bubble } => {
                let mut update = Update::default();
                let dx = world.x - self.start.x;
                let dy = world.y - self.start.y;
                let context = self.context();

                let place = |offset: Point| -> Vec<(ClipId, Transform)> {
                    origins
                        .iter()
                        .map(|(id, origin)| {
                            (
                                id.clone(),
                                preview_gestures::sanitize_transform(
                                    &preview_gestures::translate_transform(
                                        origin, offset.x, offset.y,
                                    ),
                                ),
                            )
                        })
                        .collect()
                };

                let mut drafts = place(Point::new(dx, dy));
                let mut guides = Vec::new();
                let mut snapped = false;

                if let Some(bubble_id) = bubble
                    && let Some((_, transform)) = drafts.iter().find(|(id, _)| id == bubble_id)
                    && let Some(corner) = preview_gestures::snap_bubble_corner(
                        preview_gestures::bounds_of(transform),
                        self.canvas,
                        context.snap_threshold(),
                        preview_gestures::BUBBLE_MARGIN,
                    )
                {
                    snapped = true;
                    drafts = place(Point::new(dx + corner.dx, dy + corner.dy));
                }

                if !snapped {
                    let transforms: Vec<Transform> =
                        drafts.iter().map(|(_, transform)| *transform).collect();
                    if let Some(bounds) = preview_gestures::union_bounds(&transforms) {
                        let outcome =
                            preview_gestures::snap_bounds(bounds, &context.snap_options());
                        guides = outcome.guides;
                        if outcome.dx != 0.0 || outcome.dy != 0.0 {
                            drafts = place(Point::new(dx + outcome.dx, dy + outcome.dy));
                        }
                    }
                }

                let transforms: Vec<Transform> =
                    drafts.iter().map(|(_, transform)| *transform).collect();
                if let Some(bounds) = preview_gestures::union_bounds(&transforms) {
                    let correction =
                        preview_gestures::clamp_bounds_to_canvas(bounds, self.canvas, 0.0);
                    if correction.x != 0.0 || correction.y != 0.0 {
                        for (_, transform) in &mut drafts {
                            *transform = preview_gestures::translate_transform(
                                transform,
                                correction.x,
                                correction.y,
                            );
                        }
                    }
                }

                update.transforms = drafts;
                update.guides = guides;
                update
            }
            Kind::Resize { id, origin, handle } => {
                let delta = Point::new(world.x - self.start.x, world.y - self.start.y);
                let context = self.context();
                let options = ResizeOptions {
                    keep_aspect,
                    from_center: false,
                    min_size: None,
                };
                let result = preview_gestures::resize_transform_snapped(
                    origin,
                    *handle,
                    delta,
                    options,
                    Some(&context.snap_options()),
                );
                let transform = preview_gestures::clamp_transform_to_canvas(
                    &result.transform,
                    self.canvas,
                    0.0,
                );
                Update {
                    transforms: vec![(id.clone(), transform)],
                    guides: result.guides,
                    ..Update::default()
                }
            }
            Kind::Rotate { id, origin } => {
                let transform = preview_gestures::rotate_transform(
                    origin,
                    self.start,
                    world,
                    RotateOptions {
                        snap: true,
                        snap_step: None,
                    },
                );
                Update {
                    transforms: vec![(id.clone(), transform)],
                    ..Update::default()
                }
            }
            Kind::Marquee { .. } => Update {
                marquee: Some(preview_gestures::rect_from_points(self.start, world)),
                ..Update::default()
            },
            Kind::Crop {
                id,
                origin,
                handle,
                frame,
            } => {
                let delta = Point::new(world.x - self.start.x, world.y - self.start.y);
                let next = resize_crop(origin, *handle, delta, *frame);
                Update {
                    crop: Some((id.clone(), next)),
                    ..Update::default()
                }
            }
            Kind::BlurMove {
                id,
                origin,
                origin_rect,
            } => {
                let dx = world.x - self.start.x;
                let dy = world.y - self.start.y;
                let mut rect = Rect::new(
                    origin_rect.x + dx,
                    origin_rect.y + dy,
                    origin_rect.width,
                    origin_rect.height,
                );
                let correction = clamp_rect(rect, self.canvas);
                rect.x += correction.x;
                rect.y += correction.y;
                Update {
                    blur: Some(blur_block_from_rect(origin, id, rect, self.canvas)),
                    ..Update::default()
                }
            }
            Kind::BlurResize {
                id,
                origin,
                origin_rect,
                handle,
            } => {
                let delta = Point::new(world.x - self.start.x, world.y - self.start.y);
                // Shift (or the Lock-ratio toggle) keeps the block's aspect ratio.
                let rect = if keep_aspect {
                    resize_rect_keep_aspect(*origin_rect, *handle, delta, MIN_BLUR)
                } else {
                    resize_rect(*origin_rect, *handle, delta, MIN_BLUR)
                };
                Update {
                    blur: Some(blur_block_from_rect(origin, id, rect, self.canvas)),
                    ..Update::default()
                }
            }
            Kind::TextMove {
                target,
                origin_rect,
                origin_scale,
            } => {
                let dx = world.x - self.start.x;
                let dy = world.y - self.start.y;
                let mut rect = Rect::new(
                    origin_rect.x + dx,
                    origin_rect.y + dy,
                    origin_rect.width,
                    origin_rect.height,
                );
                let correction = clamp_rect(rect, self.canvas);
                rect.x += correction.x;
                rect.y += correction.y;
                Update {
                    text_placement: Some((
                        target.clone(),
                        placement_for_rect(rect, *origin_scale, self.canvas),
                    )),
                    ..Update::default()
                }
            }
            Kind::TextResize {
                target,
                origin_rect,
                origin_scale,
                handle,
            } => {
                let delta = Point::new(world.x - self.start.x, world.y - self.start.y);
                let resized = if keep_aspect {
                    // Text scales uniformly anyway; the lock is the same gesture with the
                    // dominant axis driving both dimensions.
                    resize_rect_keep_aspect(*origin_rect, *handle, delta, MIN_BLUR)
                } else {
                    resize_rect(*origin_rect, *handle, delta, MIN_BLUR)
                };
                let factor_x = if origin_rect.width > 0.0 {
                    resized.width / origin_rect.width
                } else {
                    1.0
                };
                let factor_y = if origin_rect.height > 0.0 {
                    resized.height / origin_rect.height
                } else {
                    1.0
                };
                let factor = if keep_aspect {
                    factor_x.max(factor_y)
                } else if (factor_x - 1.0).abs() >= (factor_y - 1.0).abs() {
                    factor_x
                } else {
                    factor_y
                };
                let scale = (origin_scale * factor).clamp(0.1, 8.0);
                Update {
                    text_placement: Some((
                        target.clone(),
                        placement_for_rect(resized, scale, self.canvas),
                    )),
                    ..Update::default()
                }
            }
        }
    }

    /// Clips selected by a marquee at its final point.
    #[must_use]
    pub fn marquee_selection(&self, world: Point) -> Vec<ClipId> {
        let Kind::Marquee { base, clips } = &self.kind else {
            return Vec::new();
        };
        let rect = preview_gestures::rect_from_points(self.start, world);
        let hits = preview_gestures::marquee_selection(clips, rect);
        let mut merged: Vec<ClipId> = base.clone();
        for id in hits {
            let id = ClipId::from(id.as_str());
            if !merged.contains(&id) {
                merged.push(id);
            }
        }
        merged
    }

    /// Whether this gesture selects rather than edits.
    #[must_use]
    pub fn is_marquee(&self) -> bool {
        matches!(self.kind, Kind::Marquee { .. })
    }
}

fn handle_signs(handle: ResizeHandle) -> (f64, f64) {
    match handle {
        ResizeHandle::Nw => (-1.0, -1.0),
        ResizeHandle::N => (0.0, -1.0),
        ResizeHandle::Ne => (1.0, -1.0),
        ResizeHandle::E => (1.0, 0.0),
        ResizeHandle::Se => (1.0, 1.0),
        ResizeHandle::S => (0.0, 1.0),
        ResizeHandle::Sw => (-1.0, 1.0),
        ResizeHandle::W => (-1.0, 0.0),
    }
}

/// Resizes an axis-aligned rectangle from one of its handles.
#[must_use]
pub fn resize_rect(rect: Rect, handle: ResizeHandle, delta: Point, min_size: f64) -> Rect {
    let (sx, sy) = handle_signs(handle);
    let mut left = rect.x;
    let mut top = rect.y;
    let mut right = rect.x + rect.width;
    let mut bottom = rect.y + rect.height;
    if sx < 0.0 {
        left = (left + delta.x).min(right - min_size);
    } else if sx > 0.0 {
        right = (right + delta.x).max(left + min_size);
    }
    if sy < 0.0 {
        top = (top + delta.y).min(bottom - min_size);
    } else if sy > 0.0 {
        bottom = (bottom + delta.y).max(top + min_size);
    }
    Rect::new(left, top, right - left, bottom - top)
}

/// Normalized placement whose centre is `rect`'s centre on `canvas`.
#[must_use]
pub fn placement_for_rect(rect: Rect, scale: f64, canvas: Size) -> TextPlacement {
    let width = canvas.width.max(1.0);
    let height = canvas.height.max(1.0);
    TextPlacement {
        x: ((rect.x + rect.width / 2.0) / width).clamp(0.0, 1.0),
        y: ((rect.y + rect.height / 2.0) / height).clamp(0.0, 1.0),
        scale: if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.1, 8.0)
        } else {
            1.0
        },
    }
}

/// Resizes a rectangle from one handle while preserving its aspect ratio.
///
/// This is the Shift-key lock: the dominant dragged axis drives both dimensions and
/// the edge opposite the handle stays anchored.
#[must_use]
pub fn resize_rect_keep_aspect(
    rect: Rect,
    handle: ResizeHandle,
    delta: Point,
    min_size: f64,
) -> Rect {
    let free = resize_rect(rect, handle, delta, min_size);
    let (sx, sy) = handle_signs(handle);
    let min_k = (min_size / rect.width.max(1.0)).max(min_size / rect.height.max(1.0));
    let k = if sx != 0.0 && sy != 0.0 {
        let kx = free.width / rect.width.max(1.0);
        let ky = free.height / rect.height.max(1.0);
        if (kx - 1.0).abs() >= (ky - 1.0).abs() {
            kx
        } else {
            ky
        }
    } else if sx != 0.0 {
        free.width / rect.width.max(1.0)
    } else {
        free.height / rect.height.max(1.0)
    }
    .max(min_k.max(0.01));
    let width = rect.width * k;
    let height = rect.height * k;
    let x = if sx < 0.0 {
        rect.x + rect.width - width
    } else if sx > 0.0 {
        rect.x
    } else {
        rect.x + rect.width / 2.0 - width / 2.0
    };
    let y = if sy < 0.0 {
        rect.y + rect.height - height
    } else if sy > 0.0 {
        rect.y
    } else {
        rect.y + rect.height / 2.0 - height / 2.0
    };
    Rect::new(x, y, width, height)
}

/// A blur block's axis-aligned rect in project pixels.
///
/// `BlurBlock` authors its geometry normalized: `x`/`y` are the block centre as a
/// fraction of the canvas and `width`/`height` are fractions of the canvas size
/// (see `ezdit_scene::blur::write_blur_sample`, which the compositor and exporter
/// use). The preview works in project pixels, so every hit-test, draw and drag
/// must convert through this helper — treating the stored fractions as pixels
/// puts the overlay box at the canvas origin at sub-pixel size, where it can
/// never be clicked.
#[must_use]
pub fn blur_project_rect(block: &BlurBlock, canvas: Size) -> Rect {
    let width = block.width * canvas.width;
    let height = block.height * canvas.height;
    Rect::new(
        block.x * canvas.width - width / 2.0,
        block.y * canvas.height - height / 2.0,
        width,
        height,
    )
}

/// Writes a project-pixel `rect` back into a blur block's normalized geometry,
/// keeping every other field (timing, strength, follow, …) from `origin`.
#[must_use]
pub fn blur_block_from_rect(
    origin: &BlurBlock,
    id: &BlurBlockId,
    rect: Rect,
    canvas: Size,
) -> BlurBlock {
    let canvas_width = canvas.width.max(1.0);
    let canvas_height = canvas.height.max(1.0);
    let mut next = origin.clone();
    next.x = ((rect.x + rect.width / 2.0) / canvas_width).clamp(0.0, 1.0);
    next.y = ((rect.y + rect.height / 2.0) / canvas_height).clamp(0.0, 1.0);
    next.width = (rect.width / canvas_width).clamp(
        ezdit_scene::blur::MIN_BLUR_SIZE,
        ezdit_scene::blur::MAX_BLUR_SIZE,
    );
    next.height = (rect.height / canvas_height).clamp(
        ezdit_scene::blur::MIN_BLUR_SIZE,
        ezdit_scene::blur::MAX_BLUR_SIZE,
    );
    next.id = id.clone();
    next
}

fn clamp_rect(rect: Rect, canvas: Size) -> Point {
    preview_gestures::clamp_bounds_to_canvas(rect, canvas, 0.0)
}

/// Resizes a normalized crop rect from a clip handle.
///
/// `frame` is the clip's on-screen size in project pixels, so the pointer delta maps uniformly
/// into normalized source coordinates.
#[must_use]
pub fn resize_crop(origin: &CropRect, handle: ResizeHandle, delta: Point, frame: Size) -> CropRect {
    let width = frame.width.max(1.0);
    let height = frame.height.max(1.0);
    let (sx, sy) = handle_signs(handle);
    let dx = delta.x / width;
    let dy = delta.y / height;

    let mut left = origin.x.clamp(0.0, 1.0);
    let mut top = origin.y.clamp(0.0, 1.0);
    let mut right = (origin.x + origin.width).clamp(left, 1.0);
    let mut bottom = (origin.y + origin.height).clamp(top, 1.0);

    if sx < 0.0 {
        left = (left + dx).clamp(0.0, right - MIN_CROP);
    } else if sx > 0.0 {
        right = (right + dx).clamp(left + MIN_CROP, 1.0);
    }
    if sy < 0.0 {
        top = (top + dy).clamp(0.0, bottom - MIN_CROP);
    } else if sy > 0.0 {
        bottom = (bottom + dy).clamp(top + MIN_CROP, 1.0);
    }

    CropRect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> GestureContext {
        GestureContext {
            canvas: Size::new(1920.0, 1080.0),
            camera: Camera::centered(1920.0, 1080.0),
            viewport: Viewport::default(),
            safe_area: None,
            targets: Vec::new(),
        }
    }

    fn transform(x: f64, y: f64) -> Transform {
        Transform {
            x,
            y,
            width: 400.0,
            height: 300.0,
            ..Transform::default()
        }
    }

    #[test]
    fn moving_clamps_inside_the_canvas() {
        let gesture = Gesture::move_clips(
            &context(),
            Point::new(100.0, 100.0),
            vec![(ClipId::from("a"), transform(100.0, 100.0))],
            None,
        );
        let update = gesture.update(Point::new(-5000.0, -5000.0), false);
        let (_, moved) = &update.transforms[0];
        assert!(
            moved.x >= -moved.width / 2.0 && moved.y >= -moved.height / 2.0,
            "the clip centre stays reachable: {moved:?}"
        );
    }

    #[test]
    fn moving_snaps_to_a_neighbour_edge_and_reports_a_guide() {
        let mut context = context();
        context.targets = vec![Rect::new(800.0, 200.0, 400.0, 300.0)];
        let gesture = Gesture::move_clips(
            &context,
            Point::new(200.0, 200.0),
            vec![(ClipId::from("a"), transform(200.0, 200.0))],
            None,
        );
        // Drag so the right edge of `a` lands 3 px from the neighbour's left edge.
        let update = gesture.update(Point::new(397.0, 200.0), false);
        let (_, moved) = &update.transforms[0];
        assert!((moved.x + 400.0 - 800.0).abs() < 1e-6, "snapped to 800");
        assert!(
            update
                .guides
                .iter()
                .any(|guide| guide.axis == ezdit_editor::SnapAxis::X)
        );
    }

    #[test]
    fn resizing_with_aspect_lock_keeps_the_ratio() {
        let gesture = Gesture::resize_clip(
            &context(),
            Point::new(500.0, 400.0),
            ClipId::from("a"),
            transform(100.0, 100.0),
            ResizeHandle::Se,
        );
        let update = gesture.update(Point::new(700.0, 500.0), true);
        let (_, resized) = &update.transforms[0];
        let ratio = resized.height / resized.width;
        assert!((ratio - 300.0 / 400.0).abs() < 1e-6, "ratio held: {ratio}");
        assert!(resized.width > 400.0);
    }

    #[test]
    fn rotating_snaps_to_a_fifteen_degree_step() {
        let gesture = Gesture::rotate_clip(
            &context(),
            Point::new(300.0, 250.0),
            ClipId::from("a"),
            transform(100.0, 100.0),
        );
        // Start angle is 0° (right of centre); 7° is closer to 0° than to 15°.
        let centre = Point::new(300.0, 250.0);
        let point = Point::new(
            centre.x + 200.0 * (7.0_f64).to_radians().cos(),
            centre.y + 200.0 * (7.0_f64).to_radians().sin(),
        );
        let update = gesture.update(point, false);
        let (_, rotated) = &update.transforms[0];
        assert!(
            rotated.rotation.abs() < 1e-6,
            "snapped to 0°, got {}",
            rotated.rotation
        );
    }

    #[test]
    fn marquee_selects_intersecting_clips() {
        let clips = vec![
            SelectableClip {
                id: "a".to_string(),
                transform: transform(100.0, 100.0),
            },
            SelectableClip {
                id: "b".to_string(),
                transform: transform(1200.0, 700.0),
            },
        ];
        let gesture = Gesture::marquee(&context(), Point::new(50.0, 50.0), Vec::new(), clips);
        let hits = gesture.marquee_selection(Point::new(600.0, 500.0));
        assert_eq!(hits, vec![ClipId::from("a")]);
        assert!(gesture.is_marquee());
    }

    #[test]
    fn crop_edges_move_inward_and_clamp() {
        let origin = CropRect {
            x: 0.1,
            y: 0.1,
            width: 0.8,
            height: 0.8,
        };
        let next = resize_crop(
            &origin,
            ResizeHandle::W,
            Point::new(100.0, 0.0),
            Size::new(400.0, 400.0),
        );
        assert!((next.x - 0.35).abs() < 1e-9);
        assert!((next.width - 0.55).abs() < 1e-9);

        let clamped = resize_crop(
            &origin,
            ResizeHandle::W,
            Point::new(10_000.0, 0.0),
            Size::new(400.0, 400.0),
        );
        assert!((clamped.width - MIN_CROP).abs() < 1e-9, "never collapses");
        assert!((clamped.x + clamped.width - 0.9).abs() < 1e-9);
    }

    #[test]
    fn layer_hit_testing_prefers_overlays_over_the_video_below() {
        use ezdit_model::ClipKind;
        let captions = vec![(
            CaptionId::from("cap-1"),
            Rect::new(100.0, 800.0, 600.0, 120.0),
        )];
        let keys = vec![(
            KeystrokeId::from("key-1"),
            Rect::new(100.0, 900.0, 300.0, 60.0),
        )];
        let blurs = vec![(
            BlurBlockId::from("blur-1"),
            Rect::new(400.0, 200.0, 400.0, 300.0),
        )];
        // Screen first in the slice (track order): webcam must still win over it.
        let clips = vec![
            (
                ClipId::from("screen"),
                ClipKind::Screen,
                Rect::new(0.0, 0.0, 1920.0, 1080.0),
            ),
            (
                ClipId::from("webcam"),
                ClipKind::Webcam,
                Rect::new(1500.0, 700.0, 360.0, 300.0),
            ),
        ];
        let hit = |point: Point| topmost_layer_hit(point, &captions, &keys, &blurs, &clips);
        assert_eq!(
            hit(Point::new(200.0, 850.0)),
            Some(LayerHit::Caption(CaptionId::from("cap-1"))),
            "caption over the fullscreen video selects the caption"
        );
        assert_eq!(
            hit(Point::new(200.0, 940.0)),
            Some(LayerHit::Keystroke(KeystrokeId::from("key-1"))),
            "keystroke chip (below the caption band) selects the chip"
        );
        assert_eq!(
            hit(Point::new(600.0, 350.0)),
            Some(LayerHit::Blur(BlurBlockId::from("blur-1"))),
            "blur over the video selects the blur"
        );
        assert_eq!(
            hit(Point::new(1600.0, 800.0)),
            Some(LayerHit::Webcam(ClipId::from("webcam"))),
            "webcam bubble wins over the screen clip behind it"
        );
        assert_eq!(
            hit(Point::new(960.0, 540.0)),
            Some(LayerHit::Clip(ClipId::from("screen"))),
            "bare video selects the bottom screen layer"
        );
        assert_eq!(hit(Point::new(-50.0, -50.0)), None);
    }

    #[test]
    fn shift_locked_blur_resize_preserves_the_aspect_ratio() {
        let rect = Rect::new(100.0, 100.0, 400.0, 200.0);
        let locked =
            resize_rect_keep_aspect(rect, ResizeHandle::Se, Point::new(200.0, 10.0), MIN_BLUR);
        assert!(
            (locked.width / locked.height - 2.0).abs() < 1e-9,
            "2:1 ratio held under the Shift lock: {locked:?}"
        );
        assert_eq!(
            (locked.x, locked.y),
            (100.0, 100.0),
            "opposite corner anchored"
        );

        let free = resize_rect(rect, ResizeHandle::Se, Point::new(200.0, 10.0), MIN_BLUR);
        assert!(
            (free.width / free.height - 2.0).abs() > 0.1,
            "free resize distorts: {free:?}"
        );
    }

    #[test]
    fn text_items_move_and_scale_by_drag() {
        let target = TextTarget::Caption(CaptionId::from("cap-1"));
        let origin = Rect::new(760.0, 900.0, 400.0, 80.0);
        let gesture = Gesture::move_text(
            &context(),
            Point::new(960.0, 940.0),
            target.clone(),
            origin,
            1.0,
        );
        let update = gesture.update(Point::new(480.0, 540.0), false);
        let (moved_target, placement) = update.text_placement.expect("caption moved");
        assert_eq!(moved_target, target);
        assert!(
            (placement.x - 0.25).abs() < 1e-9,
            "centre follows the drag: {placement:?}"
        );
        assert!((placement.scale - 1.0).abs() < 1e-9);

        let gesture = Gesture::resize_text(
            &context(),
            Point::new(1160.0, 980.0),
            TextTarget::Keystroke(KeystrokeId::from("key-1")),
            Rect::new(100.0, 900.0, 200.0, 50.0),
            1.0,
            ResizeHandle::Se,
        );
        // Shift held: dragging mostly sideways still scales uniformly.
        let update = gesture.update(Point::new(1360.0, 990.0), true);
        let (_, placement) = update.text_placement.expect("chip resized");
        assert!(
            (placement.scale - 2.0).abs() < 1e-9,
            "uniform scale from the dominant axis: {placement:?}"
        );
    }

    #[test]
    fn blur_blocks_move_and_resize_with_a_minimum() {
        // Blur geometry is normalized: centre (250, 200) px on a 1920×1080 canvas,
        // 300×200 px extents.
        let block = BlurBlock {
            id: BlurBlockId::from("blur-1"),
            start: 0.0,
            duration: 1.0,
            x: 250.0 / 1920.0,
            y: 200.0 / 1080.0,
            width: 300.0 / 1920.0,
            height: 200.0 / 1080.0,
            rotation: 0.0,
            strength: 1.0,
            feather: 0.1,
            radius: None,
            follow: Default::default(),
            fade: None,
            extra: Default::default(),
        };
        let canvas = Size::new(1920.0, 1080.0);
        let authored = blur_project_rect(&block, canvas);
        assert!(
            (authored.x - 100.0).abs() < 1e-6
                && (authored.y - 100.0).abs() < 1e-6
                && (authored.width - 300.0).abs() < 1e-6
                && (authored.height - 200.0).abs() < 1e-6,
            "normalized geometry converts to the authored pixel rect: {authored:?}"
        );
        let gesture = Gesture::move_blur(&context(), Point::new(250.0, 200.0), block.clone());
        let update = gesture.update(Point::new(300.0, 230.0), false);
        let moved = update.blur.expect("blur moved");
        let moved_rect = blur_project_rect(&moved, canvas);
        assert!(
            (moved_rect.x - 150.0).abs() < 1e-6 && (moved_rect.y - 130.0).abs() < 1e-6,
            "moved by the drag delta in pixels: {moved_rect:?}"
        );
        assert!(
            moved.x > block.x && moved.y > block.y,
            "stored centre follows the drag: {moved:?}"
        );

        let gesture = Gesture::resize_blur(
            &context(),
            Point::new(400.0, 300.0),
            block.clone(),
            ResizeHandle::Se,
        );
        let update = gesture.update(Point::new(-900.0, -900.0), false);
        let resized = update.blur.expect("blur resized");
        let resized_rect = blur_project_rect(&resized, canvas);
        assert!(resized_rect.width >= MIN_BLUR);
        assert!(resized_rect.height >= MIN_BLUR);
        assert!(
            resized.width >= ezdit_scene::blur::MIN_BLUR_SIZE
                && resized.height >= ezdit_scene::blur::MIN_BLUR_SIZE,
            "stored fractions never drop below the scene minimum: {resized:?}"
        );
    }
}
