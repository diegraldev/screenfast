//! The preview element tree and its pointer handling.
//!
//! Everything here is Rune markup plus thin coordination: geometry comes from
//! `ezdit_editor::preview_gestures`, the gesture state machine from [`super::gesture`], and
//! document writes go through [`super::apply_transforms`]. The overlay is one full-stage drag
//! target, so a press anywhere is hit-tested against handles, clips, crop edges and blur blocks
//! before it becomes a marquee. Handles themselves are pure vector shapes: no images, no
//! platform cursor sprites.

use ezdit_core::{Point, Rect, Size, Viewport};
use ezdit_editor::preview_gestures::{self, Camera, ResizeHandle, SelectableClip, SnapAxis};
use ezdit_model::{
    BlurBlock, BlurBlockId, CaptionId, Clip, ClipId, ClipKind, CropRect, KeystrokeChip,
    KeystrokeId, Project, Transform,
};
use rune::tok::TextStyle;
use rune::{Color, Cursor, Drag, El, Phase, el, row, text};

use crate::app::App;
use crate::preview::gesture::{
    Gesture, GestureContext, LayerHit, TextTarget, blur_project_rect, topmost_layer_hit,
};
use crate::preview::{
    apply_blur, apply_caption_placement, apply_crop, apply_keystroke_placement, apply_transforms,
};
use crate::theme::palette;
use crate::ui::{self, Size as UiSize, Variant};

/// Distance from a box edge to the rotate handle, in points.
const ROTATE_OFFSET: f32 = 28.0;
/// Pointer radius that activates a resize handle.
const HANDLE_HIT: f64 = 9.0;

/// Builds the preview element for the shell's centre column.
pub fn stage(app: &App) -> El {
    // The preview viewport is locked to the project's exact aspect. `PreviewCompositor` renders
    // into this effect slot on Rune's own device: no second GPU, no readback.
    let laid_out = app.preview.view.stage.width > 1.0 || app.preview.view.stage.height > 1.0;
    let frame = canvas_frame_rect(app);
    let mut wrapper = el().items_center().justify_center();
    wrapper = if laid_out {
        wrapper
            .key("preview/frame")
            .size(frame.width as f32, frame.height as f32)
    } else {
        wrapper.key("preview/frame-init").w_full().h_full()
    };
    wrapper = wrapper
        .child(
            el().key("preview/canvas")
                .w_full()
                .h_full()
                .radius(6.0)
                .clip_rounded(6.0)
                .border(1.0, palette().line_strong)
                .shadow(18.0, 46.0, palette().scrim)
                .child(el().w_full().h_full().effect(crate::preview::PREVIEW_MARK)),
        )
        .child(overlay(app, frame, laid_out));

    el().key("stage/preview")
        .grow(1.0)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .justify_center()
        .on_layout(|s: &mut App, rect: [f32; 4]| {
            s.preview.layout(rect[2], rect[3]);
            s.preview.sync_selection(&s.store);
        })
        .child(wrapper)
        .children(toolbar(app))
}

fn canvas_frame_rect(app: &App) -> Rect {
    let view = &app.preview.view;
    match view.fit {
        crate::preview::FitMode::Fit => Rect::new(
            view.base.offset_x,
            view.base.offset_y,
            (view.canvas.width * view.base.scale).max(1.0),
            (view.canvas.height * view.base.scale).max(1.0),
        ),
        crate::preview::FitMode::Fill => Rect::new(
            0.0,
            0.0,
            view.stage.width.max(1.0),
            view.stage.height.max(1.0),
        ),
    }
}

fn overlay_viewport(app: &App, frame: Rect) -> Viewport {
    let effective = app.preview.view.effective();
    Viewport {
        offset_x: effective.offset_x - frame.x,
        offset_y: effective.offset_y - frame.y,
        scale: effective.scale,
    }
}

fn overlay(app: &App, frame: Rect, laid_out: bool) -> El {
    let p = palette();
    let time = app.transport.time();
    let project = app.store.project();
    let canvas = Size::new(
        f64::from(project.canvas.width.max(1)),
        f64::from(project.canvas.height.max(1)),
    );
    let camera = preview_gestures::preview_camera(project, time);
    let viewport = if laid_out {
        overlay_viewport(app, frame)
    } else {
        app.preview.view.effective()
    };

    let mut root = el()
        .key("preview/overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .role("application")
        .label("Preview selection and transform")
        .focusable(true)
        .cursor(Cursor::Move)
        .on_drag(|s: &mut App, drag: &mut Drag, _| {
            let laid_out = s.preview.view.stage.width > 1.0 || s.preview.view.stage.height > 1.0;
            let frame = canvas_frame_rect(s);
            let point = if laid_out {
                Point::new(f64::from(drag.x) + frame.x, f64::from(drag.y) + frame.y)
            } else {
                Point::new(f64::from(drag.x), f64::from(drag.y))
            };
            match drag.phase {
                Phase::Down => begin(s, point),
                Phase::Move => update(s, point),
                Phase::Up => end(s, point, drag.cancelled()),
            }
        });

    // Blur blocks sit under the selection chrome.
    for block in visible_blurs(project, time, app.preview.selected_blur.as_ref()) {
        let screen =
            project_rect_to_screen(blur_project_rect(block, canvas), &camera, canvas, viewport);
        let selected = app.preview.selected_blur.as_ref() == Some(&block.id);
        let tone = if selected {
            p.steel_bright
        } else {
            p.steel_dim
        };
        let mut el = el()
            .key(format!("preview/blur/{}", block.id.as_str()))
            .absolute(screen.x as f32, screen.y as f32)
            .size(screen.width as f32, screen.height as f32)
            .rotate((block.rotation as f32).to_radians())
            .border(
                if selected { 1.5 } else { 1.0 },
                tone.alpha(if selected { 0.95 } else { 0.7 }),
            )
            .border_dash(4.0, 4.0)
            .fill(tone.alpha(if selected { 0.08 } else { 0.04 }));
        if selected {
            let local = Rect::new(0.0, 0.0, screen.width, screen.height);
            for (_, point) in resize_points(local) {
                el = el.child(handle_dot(point, p.bone, 9.0, 1.5));
            }
            el = el.child(label_chip(
                "Blur",
                Point::new(0.0, screen.height + 4.0),
                tone,
            ));
        }
        root = root.child(el);
    }

    // Caption and keystroke boxes at the playhead: every visible text overlay is
    // directly selectable/draggable/resizable, above blur and video layers.
    for (caption_id, rect) in caption_rects(project, time, canvas) {
        let screen = project_rect_to_screen(rect, &camera, canvas, viewport);
        let selected = app.preview.selected_caption.as_ref() == Some(&caption_id);
        let tone = if selected {
            p.steel_bright
        } else {
            p.steel_dim
        };
        let label = project
            .captions
            .iter()
            .find(|caption| caption.id == caption_id)
            .map(|caption| caption.text.clone())
            .unwrap_or_else(|| "Caption".to_string());
        let mut el = el()
            .key(format!("preview/caption/{}", caption_id.as_str()))
            .absolute(screen.x as f32, screen.y as f32)
            .size(screen.width.max(1.0) as f32, screen.height.max(1.0) as f32)
            .border(
                if selected { 1.5 } else { 1.0 },
                tone.alpha(if selected { 0.95 } else { 0.65 }),
            )
            .border_dash(4.0, 3.0)
            .fill(tone.alpha(if selected { 0.08 } else { 0.03 }));
        if selected {
            let local = Rect::new(0.0, 0.0, screen.width, screen.height);
            for (_, point) in resize_points(local) {
                el = el.child(handle_dot(point, p.bone, 9.0, 1.5));
            }
            el = el.child(label_chip(
                &label,
                Point::new(0.0, screen.height + 4.0),
                tone,
            ));
        }
        root = root.child(el);
    }
    for (chip_id, rect) in keystroke_rects(project, time, canvas) {
        let screen = project_rect_to_screen(rect, &camera, canvas, viewport);
        let selected = app.preview.selected_keystroke.as_ref() == Some(&chip_id);
        let tone = if selected {
            p.steel_bright
        } else {
            p.steel_dim
        };
        let label = project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|chip| chip.id == chip_id)
            .map(|chip| chip.text.clone())
            .unwrap_or_else(|| "Keystroke".to_string());
        let mut el = el()
            .key(format!("preview/keystroke/{}", chip_id.as_str()))
            .absolute(screen.x as f32, screen.y as f32)
            .size(screen.width.max(1.0) as f32, screen.height.max(1.0) as f32)
            .border(
                if selected { 1.5 } else { 1.0 },
                tone.alpha(if selected { 0.95 } else { 0.65 }),
            )
            .border_dash(4.0, 3.0)
            .fill(tone.alpha(if selected { 0.08 } else { 0.03 }));
        if selected {
            let local = Rect::new(0.0, 0.0, screen.width, screen.height);
            for (_, point) in resize_points(local) {
                el = el.child(handle_dot(point, p.bone, 9.0, 1.5));
            }
            el = el.child(label_chip(
                &label,
                Point::new(0.0, screen.height + 4.0),
                tone,
            ));
        }
        root = root.child(el);
    }

    // Selected clip boxes.
    let selected: Vec<&Clip> = app
        .preview
        .selection
        .iter()
        .filter_map(|id| project.find_clip(id))
        .collect();
    let single = selected.len() == 1;
    for clip in &selected {
        let screen = screen_box(&clip.transform, &camera, canvas, viewport);
        let radius = (clip.transform.radius.max(0.0)
            * clip.transform.scale.max(0.01)
            * camera.scale.max(1e-4)
            * viewport.scale) as f32;
        let mut box_el = el()
            .key(format!("preview/box/{}", clip.id.as_str()))
            .absolute(screen.x as f32, screen.y as f32)
            .size(screen.width as f32, screen.height as f32)
            .rotate((clip.transform.rotation as f32).to_radians())
            .radius(radius)
            .border(
                if single { 1.5 } else { 1.0 },
                if single { p.steel } else { p.steel.alpha(0.55) },
            );
        if !single {
            box_el = box_el.border_dash(4.0, 3.0);
        }
        box_el = box_el.child(label_chip(
            &clip.name,
            Point::new(0.0, screen.height + 4.0),
            p.steel,
        ));

        if single {
            let local = Rect::new(0.0, 0.0, screen.width, screen.height);
            for (_, point) in resize_points(local) {
                box_el = box_el.child(handle_dot(point, p.bone, 9.0, 1.5));
            }
            let rotate = rotate_point(local);
            box_el = box_el
                .child(
                    el().absolute((screen.width / 2.0) as f32 - 0.5, -(ROTATE_OFFSET - 8.0))
                        .w(1.0)
                        .h(ROTATE_OFFSET - 8.0)
                        .fill(p.steel.alpha(0.7)),
                )
                .child(
                    el().absolute(
                        (screen.width / 2.0) as f32 - 5.0,
                        (rotate.y - screen.y) as f32 - 5.0,
                    )
                    .size(10.0, 10.0)
                    .radius(5.0)
                    .fill(p.bone)
                    .border(1.5, p.canvas),
                );
        }

        if single && app.preview.crop_edit {
            let crop = clip.crop.unwrap_or(CropRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            });
            let inner = Rect::new(
                screen.x + crop.x * screen.width,
                screen.y + crop.y * screen.height,
                crop.width * screen.width,
                crop.height * screen.height,
            );
            let mut crop_el = el()
                .key(format!("preview/crop/{}", clip.id.as_str()))
                .absolute((inner.x - screen.x) as f32, (inner.y - screen.y) as f32)
                .size(inner.width as f32, inner.height as f32)
                .border(1.0, p.steel_bright)
                .border_dash(3.0, 3.0)
                .fill(p.canvas.alpha(0.12));
            let local = Rect::new(0.0, 0.0, inner.width, inner.height);
            for (_, point) in crop_points(local) {
                crop_el = crop_el.child(handle_dot(point, p.steel_bright, 7.0, 1.0));
            }
            box_el = box_el.child(crop_el);
        }

        root = root.child(box_el);
    }

    // Multi-selection union.
    if selected.len() > 1 {
        let rects: Vec<Rect> = selected
            .iter()
            .map(|clip| screen_box(&clip.transform, &camera, canvas, viewport))
            .map(|rect| Rect::new(rect.x, rect.y, rect.width, rect.height))
            .collect();
        if let Some(bounds) = union(&rects) {
            root = root.child(
                el().key("preview/union")
                    .absolute(bounds.x as f32, bounds.y as f32)
                    .size(bounds.width as f32, bounds.height as f32)
                    .border(1.0, p.steel.alpha(0.6))
                    .border_dash(5.0, 3.0)
                    .child(label_chip(
                        &format!("{} clips", selected.len()),
                        Point::new(0.0, -18.0),
                        p.steel,
                    )),
            );
        }
    }

    // Snapping guides.
    for guide in &app.preview.guides {
        let project_point = match guide.axis {
            SnapAxis::X => Point::new(guide.position, 0.0),
            SnapAxis::Y => Point::new(0.0, guide.position),
        };
        let mapped = preview_gestures::project_point_to_camera(project_point, &camera, canvas);
        let stage = viewport_project(viewport, mapped);
        root = root.child(match guide.axis {
            SnapAxis::X => el()
                .key("preview/guide-x")
                .absolute(stage.x as f32, 0.0)
                .w(1.0)
                .h_full()
                .fill(p.steel.alpha(0.85)),
            SnapAxis::Y => el()
                .key("preview/guide-y")
                .absolute(0.0, stage.y as f32)
                .w_full()
                .h(1.0)
                .fill(p.steel.alpha(0.85)),
        });
    }

    // Marquee.
    if let Some(rect) = app.preview.marquee {
        let mapped = preview_gestures::camera_rect(rect, &camera, canvas);
        let screen = Rect::new(
            viewport.offset_x + mapped.x * viewport.scale,
            viewport.offset_y + mapped.y * viewport.scale,
            mapped.width * viewport.scale,
            mapped.height * viewport.scale,
        );
        root = root.child(
            el().key("preview/marquee")
                .absolute(screen.x as f32, screen.y as f32)
                .size(screen.width.max(1.0) as f32, screen.height.max(1.0) as f32)
                .fill(p.steel.alpha(0.1))
                .border(1.0, p.steel.alpha(0.7)),
        );
    }

    if let Some(status) = &app.preview.status {
        root = root.child(
            el().key("preview/status")
                .pin(Some(10.0), Some(10.0), None, None)
                .max_w(280.0)
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(p.warning_soft)
                .border(1.0, p.warning.alpha(0.4))
                .child(
                    text(status.clone())
                        .font(TextStyle::new(10.5, 450.0))
                        .color(p.warning),
                ),
        );
    }

    root
}

fn toolbar(app: &App) -> Option<El> {
    let p = palette();
    let has_selection = !app.preview.selection.is_empty();
    if !has_selection && !app.preview.view.is_manual() {
        return None;
    }
    let mut bar = row()
        .key("preview/toolbar")
        .pin(None, None, Some(12.0), Some(12.0))
        .gap(4.0)
        .padding(4.0)
        .radius(9.0)
        .fill(p.overlay.alpha(0.94))
        .border(1.0, p.line_strong)
        .shadow(8.0, 22.0, p.scrim);

    if has_selection {
        bar = bar
            .child(ui::button(
                "Crop",
                if app.preview.crop_edit {
                    Variant::Primary
                } else {
                    Variant::Ghost
                },
                UiSize::Sm,
                |s: &mut App| {
                    s.preview.crop_edit = !s.preview.crop_edit;
                    s.preview.request_render();
                },
            ))
            .child(ui::button(
                "Lock ratio",
                if app.preview.aspect_lock {
                    Variant::Secondary
                } else {
                    Variant::Ghost
                },
                UiSize::Sm,
                |s: &mut App| {
                    s.preview.aspect_lock = !s.preview.aspect_lock;
                    s.preview.request_render();
                },
            ));
    }
    if app.preview.view.is_manual() {
        bar = bar.child(ui::button(
            "Reset view",
            Variant::Ghost,
            UiSize::Sm,
            |s: &mut App| {
                s.preview.view.reset();
                s.preview.request_render();
            },
        ));
    }
    Some(bar)
}

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

fn screen_box(transform: &Transform, camera: &Camera, canvas: Size, viewport: Viewport) -> Rect {
    let rect =
        preview_gestures::camera_rect(preview_gestures::effective_rect(transform), camera, canvas);
    Rect::new(
        viewport.offset_x + rect.x * viewport.scale,
        viewport.offset_y + rect.y * viewport.scale,
        rect.width * viewport.scale,
        rect.height * viewport.scale,
    )
}

fn project_rect_to_screen(rect: Rect, camera: &Camera, canvas: Size, viewport: Viewport) -> Rect {
    let mapped = preview_gestures::camera_rect(rect, camera, canvas);
    Rect::new(
        viewport.offset_x + mapped.x * viewport.scale,
        viewport.offset_y + mapped.y * viewport.scale,
        mapped.width * viewport.scale,
        mapped.height * viewport.scale,
    )
}

fn viewport_project(viewport: Viewport, point: Point) -> Point {
    Point::new(
        viewport.offset_x + point.x * viewport.scale,
        viewport.offset_y + point.y * viewport.scale,
    )
}

fn center_of(rect: Rect) -> Point {
    Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
}

fn rotate(point: Point, center: Point, radians: f64) -> Point {
    let (sin, cos) = radians.sin_cos();
    let dx = point.x - center.x;
    let dy = point.y - center.y;
    Point::new(
        center.x + dx * cos - dy * sin,
        center.y + dx * sin + dy * cos,
    )
}

fn local(rect: Rect, handle: ResizeHandle) -> Point {
    let (sx, sy) = match handle {
        ResizeHandle::Nw => (-1.0, -1.0),
        ResizeHandle::N => (0.0, -1.0),
        ResizeHandle::Ne => (1.0, -1.0),
        ResizeHandle::E => (1.0, 0.0),
        ResizeHandle::Se => (1.0, 1.0),
        ResizeHandle::S => (0.0, 1.0),
        ResizeHandle::Sw => (-1.0, 1.0),
        ResizeHandle::W => (-1.0, 0.0),
    };
    let center = center_of(rect);
    Point::new(
        center.x + sx * rect.width / 2.0,
        center.y + sy * rect.height / 2.0,
    )
}

fn resize_points(rect: Rect) -> Vec<(ResizeHandle, Point)> {
    preview_gestures::RESIZE_HANDLES
        .iter()
        .map(|handle| (*handle, local(rect, *handle)))
        .collect()
}

fn crop_points(rect: Rect) -> Vec<(ResizeHandle, Point)> {
    resize_points(rect)
}

fn rotate_point(rect: Rect) -> Point {
    let center = center_of(rect);
    Point::new(
        center.x,
        center.y - rect.height / 2.0 - f64::from(ROTATE_OFFSET),
    )
}

/// Screen-space rotation of a clip is already baked into its box element; hit tests rotate the
/// pointer back into the unrotated box.
fn hit_resize(point: Point, rect: Rect, rotation_deg: f64) -> Option<ResizeHandle> {
    let center = center_of(rect);
    let local_point = rotate(point, center, -rotation_deg.to_radians());
    for (handle, handle_point) in resize_points(rect) {
        if distance(local_point, handle_point) <= HANDLE_HIT {
            return Some(handle);
        }
    }
    None
}

fn distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

fn inside(point: Point, rect: Rect, rotation_deg: f64) -> bool {
    let center = center_of(rect);
    let local = rotate(point, center, -rotation_deg.to_radians());
    (local.x - center.x).abs() <= rect.width / 2.0
        && (local.y - center.y).abs() <= rect.height / 2.0
}

fn union(rects: &[Rect]) -> Option<Rect> {
    let first = rects.first()?;
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first.x + first.width;
    let mut max_y = first.y + first.height;
    for rect in &rects[1..] {
        min_x = min_x.min(rect.x);
        min_y = min_y.min(rect.y);
        max_x = max_x.max(rect.x + rect.width);
        max_y = max_y.max(rect.y + rect.height);
    }
    Some(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y))
}

/// Blur blocks drawn at this time, plus the selected one even when the playhead is elsewhere.
fn visible_blurs<'a>(
    project: &'a Project,
    time: f64,
    selected: Option<&BlurBlockId>,
) -> Vec<&'a BlurBlock> {
    project
        .blurs
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|block| {
            (time >= block.start && time < block.start + block.duration)
                || selected == Some(&block.id)
        })
        .collect()
}

/// Project-space rects of the captions visible at `time`, laid out with the same
/// scene rules the renderer uses (approximate glyph measure: the overlay box only
/// needs to track the burned-in block closely enough to grab and drag).
fn caption_rects(project: &Project, time: f64, canvas: Size) -> Vec<(CaptionId, Rect)> {
    let active: Vec<ezdit_model::Caption> = ezdit_scene::captions_at(&project.captions, time)
        .into_iter()
        .cloned()
        .collect();
    if active.is_empty() {
        return Vec::new();
    }
    let measure = |text: &str, style: &ezdit_scene::ResolvedCaptionStyle| {
        text.chars().count() as f64 * style.size * 0.52
    };
    let options = ezdit_scene::CaptionLayoutOptions::new(canvas.width, canvas.height, &measure);
    ezdit_scene::layout_caption_blocks(&active, &options)
        .iter()
        .map(|block| {
            (
                block.caption.id.clone(),
                Rect::new(
                    block.x,
                    block.y,
                    block.width.max(1.0),
                    block.height.max(1.0),
                ),
            )
        })
        .collect()
}

/// Project-space rects of the keystroke chips visible at `time`.
fn keystroke_rects(project: &Project, time: f64, canvas: Size) -> Vec<(KeystrokeId, Rect)> {
    let chips: Vec<KeystrokeChip> = project
        .keystrokes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|chip| time >= chip.start && time < chip.end)
        .cloned()
        .collect();
    if chips.is_empty() {
        return Vec::new();
    }
    let style =
        ezdit_scene::resolve_keystroke_style(project.keystroke_style.as_ref(), canvas.width);
    let measure = |text: &str| text.chars().count() as f64 * style.size * 0.6;
    let options = ezdit_scene::KeystrokeLayoutOptions::new(canvas.width, canvas.height, &measure);
    ezdit_scene::layout_keystroke_chips(&chips, &style, &options)
        .iter()
        .map(|chip| {
            (
                chip.block.id.clone(),
                Rect::new(chip.x, chip.y, chip.width.max(1.0), chip.height.max(1.0)),
            )
        })
        .collect()
}

fn to_world(app: &App, point: Point) -> Point {
    let project = app.store.project();
    let canvas = Size::new(
        f64::from(project.canvas.width.max(1)),
        f64::from(project.canvas.height.max(1)),
    );
    let camera = preview_gestures::preview_camera(project, app.transport.time());
    let viewport = app.preview.view.effective();
    let world = Point::new(
        (point.x - viewport.offset_x) / viewport.scale.max(1e-9),
        (point.y - viewport.offset_y) / viewport.scale.max(1e-9),
    );
    preview_gestures::camera_point_to_project(world, &camera, canvas)
}

// ---------------------------------------------------------------------------
// Pointer lifecycle
// ---------------------------------------------------------------------------

fn context(app: &App) -> (GestureContext, Viewport) {
    let project = app.store.project();
    let time = app.transport.time();
    let canvas = Size::new(
        f64::from(project.canvas.width.max(1)),
        f64::from(project.canvas.height.max(1)),
    );
    let camera = preview_gestures::preview_camera(project, time);
    let viewport = app.preview.view.effective();
    let safe_area = project
        .background
        .padding
        .map(|padding| preview_gestures::content_rect(canvas, padding));
    (
        GestureContext {
            canvas,
            camera,
            viewport,
            safe_area,
            targets: Vec::new(),
        },
        viewport,
    )
}

fn begin(app: &mut App, point: Point) {
    let time = app.transport.time();
    let (mut ctx, viewport) = context(app);
    let world = to_world(app, point);
    let project = app.store.project();
    let canvas = ctx.canvas;
    let camera = ctx.camera;
    let clips = preview_gestures::visible_clips(project, time);
    let blurs: Vec<BlurBlock> = visible_blurs(project, time, app.preview.selected_blur.as_ref())
        .into_iter()
        .cloned()
        .collect();
    let single = if app.preview.selection.len() == 1 {
        app.store
            .project()
            .find_clip(&app.preview.selection[0])
            .cloned()
    } else {
        None
    };

    // Strict top-to-bottom layer hit-testing (captions/keystrokes → blur → webcam →
    // screen/video): the text layers are resolved first, in project space, so a click
    // on a caption over the video selects the caption, never the clip behind it.
    let caption_layer = caption_rects(project, time, canvas);
    let keystroke_layer = keystroke_rects(project, time, canvas);
    let blur_layer: Vec<(BlurBlockId, Rect)> = blurs
        .iter()
        .map(|block| (block.id.clone(), blur_project_rect(block, canvas)))
        .collect();
    let clip_layer: Vec<(ClipId, ClipKind, Rect)> = clips
        .iter()
        .map(|clip| {
            (
                clip.id.clone(),
                clip.kind,
                preview_gestures::bounds_of(&clip.transform),
            )
        })
        .collect();

    // Selected text item: its resize handles win over everything below it.
    if let Some(selected_id) = app.preview.selected_caption.clone()
        && let Some((_, rect)) = caption_layer.iter().find(|(id, _)| *id == selected_id)
        && let Some(handle) = hit_resize(
            point,
            project_rect_to_screen(*rect, &camera, canvas, viewport),
            0.0,
        )
    {
        let origin_scale = project
            .captions
            .iter()
            .find(|caption| caption.id == selected_id)
            .and_then(|caption| caption.placement())
            .map_or(1.0, |placement| placement.scale);
        app.store.begin_transaction("Resize caption");
        app.preview.gesture = Some(Gesture::resize_text(
            &ctx,
            world,
            TextTarget::Caption(selected_id),
            *rect,
            origin_scale,
            handle,
        ));
        return;
    }
    if let Some(selected_id) = app.preview.selected_keystroke.clone()
        && let Some((_, rect)) = keystroke_layer.iter().find(|(id, _)| *id == selected_id)
        && let Some(handle) = hit_resize(
            point,
            project_rect_to_screen(*rect, &camera, canvas, viewport),
            0.0,
        )
    {
        let origin_scale = project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|chip| chip.id == selected_id)
            .and_then(KeystrokeChip::placement)
            .map_or(1.0, |placement| placement.scale);
        app.store.begin_transaction("Resize keystroke");
        app.preview.gesture = Some(Gesture::resize_text(
            &ctx,
            world,
            TextTarget::Keystroke(selected_id),
            *rect,
            origin_scale,
            handle,
        ));
        return;
    }

    // Selected blur block: its resize handles win over everything below it,
    // exactly like the selected caption/keystroke handles above.
    if let Some(selected_id) = app.preview.selected_blur.clone()
        && let Some(block) = blurs.iter().find(|block| block.id == selected_id)
    {
        let screen =
            project_rect_to_screen(blur_project_rect(block, canvas), &camera, canvas, viewport);
        if let Some(handle) = hit_resize(point, screen, block.rotation) {
            app.store.begin_transaction("Resize blur");
            app.preview.gesture = Some(Gesture::resize_blur(&ctx, world, block.clone(), handle));
            return;
        }
    }

    match topmost_layer_hit(
        world,
        &caption_layer,
        &keystroke_layer,
        &blur_layer,
        &clip_layer,
    ) {
        Some(LayerHit::Caption(id)) => {
            let rect = caption_layer
                .iter()
                .find(|(candidate, _)| *candidate == id)
                .map(|(_, rect)| *rect)
                .unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0));
            let origin_scale = project
                .captions
                .iter()
                .find(|caption| caption.id == id)
                .and_then(|caption| caption.placement())
                .map_or(1.0, |placement| placement.scale);
            app.preview.selected_caption = Some(id.clone());
            app.preview.selected_keystroke = None;
            app.preview.selected_blur = None;
            app.preview.selection.clear();
            app.preview.crop_edit = false;
            app.store.select_clip(None);
            app.inspector_ui.selected_caption = Some(id.clone());
            app.inspector_ui.selected_keystroke = None;
            app.inspector_ui.selected_blur = None;
            app.focus_left_tab();
            app.store.begin_transaction("Move caption");
            app.preview.gesture = Some(Gesture::move_text(
                &ctx,
                world,
                TextTarget::Caption(id),
                rect,
                origin_scale,
            ));
            app.preview.request_render();
            return;
        }
        Some(LayerHit::Keystroke(id)) => {
            let rect = keystroke_layer
                .iter()
                .find(|(candidate, _)| *candidate == id)
                .map(|(_, rect)| *rect)
                .unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0));
            let origin_scale = project
                .keystrokes
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|chip| chip.id == id)
                .and_then(KeystrokeChip::placement)
                .map_or(1.0, |placement| placement.scale);
            app.preview.selected_keystroke = Some(id.clone());
            app.preview.selected_caption = None;
            app.preview.selected_blur = None;
            app.preview.selection.clear();
            app.preview.crop_edit = false;
            app.store.select_clip(None);
            app.inspector_ui.selected_keystroke = Some(id.clone());
            app.inspector_ui.selected_caption = None;
            app.inspector_ui.selected_blur = None;
            app.focus_left_tab();
            app.store.begin_transaction("Move keystroke");
            app.preview.gesture = Some(Gesture::move_text(
                &ctx,
                world,
                TextTarget::Keystroke(id),
                rect,
                origin_scale,
            ));
            app.preview.request_render();
            return;
        }
        Some(LayerHit::Blur(id)) => {
            let Some(block) = blurs.iter().find(|block| block.id == id).cloned() else {
                return;
            };
            app.preview.selected_blur = Some(id.clone());
            app.preview.selected_caption = None;
            app.preview.selected_keystroke = None;
            app.preview.selection.clear();
            app.preview.crop_edit = false;
            app.store.select_clip(None);
            app.inspector_ui.selected_blur = Some(block.id.clone());
            app.inspector_ui.selected_caption = None;
            app.inspector_ui.selected_keystroke = None;
            app.focus_left_tab();
            app.store.begin_transaction("Move blur");
            app.preview.gesture = Some(Gesture::move_blur(&ctx, world, block));
            app.preview.request_render();
            return;
        }
        // Webcam and clip layers keep their dedicated handle-first paths below.
        _ => {}
    }

    app.preview.selected_blur = None;
    app.preview.selected_caption = None;
    app.preview.selected_keystroke = None;
    app.inspector_ui.selected_blur = None;
    app.inspector_ui.selected_caption = None;
    app.inspector_ui.selected_keystroke = None;
    app.inspector_ui.close_context();

    // Webcam clips sit above screen/video clips in the hit-test order (the screen
    // recording is the bottom/background layer).
    let selectable: Vec<SelectableClip> = clips
        .iter()
        .filter(|clip| clip.kind == ClipKind::Webcam)
        .chain(clips.iter().filter(|clip| clip.kind != ClipKind::Webcam))
        .map(|clip| SelectableClip {
            id: clip.id.as_str().to_string(),
            transform: clip.transform,
        })
        .collect();

    // Handles and crop edges of the single selection.
    if let Some(clip) = single {
        let screen = screen_box(&clip.transform, &camera, canvas, viewport);
        if app.preview.crop_edit {
            let crop = clip.crop.unwrap_or(CropRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            });
            let inner = Rect::new(
                screen.x + crop.x * screen.width,
                screen.y + crop.y * screen.height,
                crop.width * screen.width,
                crop.height * screen.height,
            );
            if let Some(handle) = hit_resize(point, inner, clip.transform.rotation) {
                let frame = Size::new(
                    clip.transform.width * clip.transform.scale,
                    clip.transform.height * clip.transform.scale,
                );
                app.store.begin_transaction("Crop clip");
                app.preview.gesture = Some(Gesture::crop_clip(
                    &ctx,
                    world,
                    clip.id.clone(),
                    crop,
                    handle,
                    frame,
                ));
                return;
            }
        }

        let rotate = rotate_point(screen);
        if distance(point, rotate) <= 12.0 {
            app.store.begin_transaction("Rotate clip");
            app.preview.gesture = Some(Gesture::rotate_clip(
                &ctx,
                world,
                clip.id.clone(),
                clip.transform,
            ));
            return;
        }
        if let Some(handle) = hit_resize(point, screen, clip.transform.rotation) {
            ctx.targets = clips
                .iter()
                .filter(|other| other.id != clip.id)
                .map(|other| preview_gestures::bounds_of(&other.transform))
                .collect();
            app.store.begin_transaction("Resize clip");
            app.preview.gesture = Some(Gesture::resize_clip(
                &ctx,
                world,
                clip.id.clone(),
                clip.transform,
                handle,
            ));
            return;
        }
        if inside(point, screen, clip.transform.rotation) {
            begin_move(app, &ctx, &clips, vec![clip.id.clone()], world);
            return;
        }
    }

    // Any visible clip under the pointer selects and starts a move.
    if let Some(hit) = preview_gestures::hit_test_clips(&selectable, world) {
        let id = ClipId::from(hit.id.as_str());
        let selection = if app.preview.selection.contains(&id) {
            app.preview.selection.clone()
        } else {
            vec![id]
        };
        if !selection_iter_eq(&app.preview.selection, &selection) {
            app.preview.selection = selection.clone();
            app.store.select_clip(selection.first().cloned());
        }
        app.focus_left_tab();
        let ids: Vec<ClipId> = selection
            .into_iter()
            .filter(|id| clips.iter().any(|clip| &clip.id == id))
            .collect();
        begin_move(app, &ctx, &clips, ids, world);
        return;
    }

    // Empty space: clear and marquee.
    if !app.preview.selection.is_empty() {
        app.preview.selection.clear();
        app.store.select_clip(None);
    }
    app.preview.gesture = Some(Gesture::marquee(&ctx, world, Vec::new(), selectable));
}

fn begin_move(app: &mut App, ctx: &GestureContext, clips: &[Clip], ids: Vec<ClipId>, world: Point) {
    let origins: Vec<(ClipId, Transform)> = ids
        .iter()
        .filter_map(|id| app.store.project().find_clip(id))
        .map(|clip| (clip.id.clone(), clip.transform))
        .collect();
    if origins.is_empty() {
        return;
    }
    let selected: Vec<ClipId> = origins.iter().map(|(id, _)| id.clone()).collect();
    let mut ctx = ctx.clone();
    ctx.targets = clips
        .iter()
        .filter(|clip| !selected.contains(&clip.id))
        .map(|clip| preview_gestures::bounds_of(&clip.transform))
        .collect();
    let bubble = if origins.len() == 1 {
        app.store
            .project()
            .find_clip(&origins[0].0)
            .filter(|clip| clip.kind == ezdit_model::ClipKind::Webcam)
            .map(|clip| clip.id.clone())
    } else {
        None
    };
    app.store.begin_transaction("Move clips");
    app.preview.gesture = Some(Gesture::move_clips(&ctx, world, origins, bubble));
}

fn selection_iter_eq(a: &[ClipId], b: &[ClipId]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(left, right)| left == right)
}

fn update(app: &mut App, point: Point) {
    let world = to_world(app, point);
    // Holding Shift locks the aspect ratio of any resize, like the Lock-ratio toggle.
    let keep_aspect = app.preview.keep_aspect();
    let Some(gesture) = app.preview.gesture.as_ref() else {
        return;
    };
    let update = gesture.update(world, keep_aspect);
    match &update.crop {
        Some((id, crop)) => {
            apply_crop(&mut app.store, id, *crop);
        }
        None => {
            if !update.transforms.is_empty() {
                apply_transforms(&mut app.store, &update.transforms);
            }
            if let Some(block) = &update.blur {
                apply_blur(&mut app.store, block.clone());
            }
        }
    }
    if let Some((target, placement)) = &update.text_placement {
        match target {
            TextTarget::Caption(id) => {
                apply_caption_placement(&mut app.store, id, *placement);
            }
            TextTarget::Keystroke(id) => {
                apply_keystroke_placement(&mut app.store, id, *placement);
            }
        }
    }
    app.preview.guides = update.guides;
    app.preview.marquee = update.marquee;
    app.preview.request_render();
}

fn end(app: &mut App, point: Point, cancelled: bool) {
    let Some(gesture) = app.preview.gesture.take() else {
        return;
    };
    let world = to_world(app, point);
    if gesture.is_marquee() {
        app.preview.marquee = None;
        if !cancelled {
            let ids = gesture.marquee_selection(world);
            if ids.is_empty() {
                app.preview.selection.clear();
                app.store.select_clip(None);
            } else {
                app.store.select_clip(ids.first().cloned());
                app.preview.selection = ids;
                app.focus_left_tab();
            }
        }
        app.preview.request_render();
    } else if cancelled {
        app.store.cancel_transaction();
    } else {
        app.store.commit_transaction();
    }
    app.preview.guides.clear();
    app.preview.marquee = None;
    app.preview.request_render();
}

// ---------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------

fn handle_dot(point: Point, color: Color, size: f32, border: f32) -> El {
    el().absolute(point.x as f32 - size / 2.0, point.y as f32 - size / 2.0)
        .size(size, size)
        .radius(2.0)
        .fill(color)
        .border(border, palette().canvas)
}

fn label_chip(label: &str, at: Point, tone: Color) -> El {
    row()
        .absolute(at.x as f32, at.y as f32)
        .h(14.0)
        .max_w(180.0)
        .px(5.0)
        .radius(3.0)
        .fill(tone)
        .items_center()
        .child(
            text(label.to_string())
                .font(TextStyle::new(9.5, 520.0))
                .color(palette().canvas)
                .truncate(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{self, App};
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    use rune::{Env, Runtime};

    fn runtime(width: f32, height: f32) -> Runtime<App> {
        let mut rt = Runtime::new(App::new(), app::view, (width, height), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn select_screen(rt: &mut Runtime<App>) {
        rt.update(|s, _| {
            let id = ClipId::from("clip-screen");
            s.store.select_clip(Some(id.clone()));
            s.preview.selection = vec![id];
        });
        rt.frame(0.04);
    }

    fn clip_transform(rt: &Runtime<App>, id: &str) -> Transform {
        rt.state
            .store
            .project()
            .find_clip(&ClipId::from(id))
            .expect("demo clip exists")
            .transform
    }

    /// The composition's drawn rect inside the stage, from the effective Fit/Fill viewport.
    fn composition_rect(rt: &Runtime<App>, rect: [f32; 4]) -> (f32, f32, f32, f32) {
        let frame = canvas_frame_rect(&rt.state);
        let view = rt.state.preview.view.effective();
        let canvas = rt.state.preview.view.canvas;
        (
            rect[0] + (view.offset_x - frame.x) as f32,
            rect[1] + (view.offset_y - frame.y) as f32,
            (canvas.width * view.scale) as f32,
            (canvas.height * view.scale) as f32,
        )
    }

    #[test]
    fn dragging_the_selection_moves_the_clip_once() {
        let mut rt = runtime(1440.0, 900.0);
        select_screen(&mut rt);
        let (rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let (x, y, w, h) = composition_rect(&rt, rect);
        let start = (x + w * 0.5, y + h * 0.5);
        let before = clip_transform(&rt, "clip-screen");

        rt.pointer_down(start.0, start.1);
        rt.frame(0.06);
        rt.pointer_move(start.0 + 36.0, start.1 + 18.0);
        rt.frame(0.08);
        rt.pointer_up(start.0 + 36.0, start.1 + 18.0);
        rt.frame(0.1);

        let after = clip_transform(&rt, "clip-screen");
        let scale = rt.state.preview.view.effective().scale;
        let expected = 36.0 / scale;
        assert!(
            (after.x - expected).abs() < 3.0,
            "moved by {:.1} px, expected {expected:.1} (before {})",
            after.x,
            before.x
        );
        assert!(rt.state.store.can_undo(), "the drag is one undo entry");
        assert_eq!(
            rt.state.preview.selection,
            vec![ClipId::from("clip-screen")]
        );
    }

    #[test]
    fn dragging_the_se_corner_resizes_the_clip() {
        let mut rt = runtime(1440.0, 900.0);
        select_screen(&mut rt);
        let (rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let (x, y, w, h) = composition_rect(&rt, rect);
        let before = clip_transform(&rt, "clip-screen");

        let corner = (x + w - 1.0, y + h - 1.0);
        rt.pointer_down(corner.0, corner.1);
        rt.frame(0.06);
        rt.pointer_move(corner.0 - 48.0, corner.1 - 36.0);
        rt.frame(0.08);
        rt.pointer_up(corner.0 - 48.0, corner.1 - 36.0);
        rt.frame(0.1);

        let after = clip_transform(&rt, "clip-screen");
        assert!(
            after.width < before.width,
            "width shrank from {} to {}",
            before.width,
            after.width
        );
        assert!(after.height < before.height);
        assert_eq!(after.x, before.x, "the opposite corner stays put");
    }

    #[test]
    fn marquee_selects_a_clip() {
        let mut rt = runtime(1440.0, 900.0);
        // Give the stage one more frame to report its laid-out size before mapping pointers.
        rt.frame(0.02);
        let (rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let (x, y, w, h) = composition_rect(&rt, rect);
        // Start in the letterbox margin, then sweep across the composition.
        rt.pointer_down(rect[0] + 2.0, rect[1] + 2.0);
        rt.frame(0.04);
        rt.pointer_move(x + w * 0.9, y + h * 0.9);
        rt.frame(0.06);
        rt.pointer_up(x + w * 0.9, y + h * 0.9);
        rt.frame(0.08);
        assert!(
            rt.state
                .preview
                .selection
                .contains(&ClipId::from("clip-screen")),
            "the screen clip is inside the marquee"
        );
    }

    #[test]
    fn caption_over_fullscreen_video_can_be_dragged_and_resized() {
        use ezdit_model::{Caption, CaptionId, Extra};
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.store.execute(
                "Add caption",
                Box::new(|project| {
                    project.captions = vec![Caption {
                        id: CaptionId::from("cap-1"),
                        start: 0.0,
                        end: 4.0,
                        text: "Hello caption".to_string(),
                        words: Vec::new(),
                        style: None,
                        extra: Extra::new(),
                    }];
                    true
                }),
            );
            let clip_id = ClipId::from("clip-screen");
            s.store.select_clip(Some(clip_id.clone()));
            s.preview.selection = vec![clip_id];
        });
        rt.frame(0.02);

        let canvas = Size::new(1920.0, 1080.0);
        let time = rt.state.transport.time();
        let (_, rect) = caption_rects(rt.state.store.project(), time, canvas)
            .into_iter()
            .next()
            .expect("caption is laid out");

        let (overlay_rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let frame = canvas_frame_rect(&rt.state);
        let view = rt.state.preview.view.effective();
        let ox = overlay_rect[0] + (view.offset_x - frame.x) as f32;
        let oy = overlay_rect[1] + (view.offset_y - frame.y) as f32;
        let scale = view.scale as f32;
        let to_screen = |point: Point| (ox + point.x as f32 * scale, oy + point.y as f32 * scale);
        let centre = to_screen(center_of(rect));

        rt.pointer_down(centre.0, centre.1);
        rt.frame(0.04);
        rt.pointer_move(centre.0 + 40.0 * scale, centre.1 - 20.0 * scale);
        rt.frame(0.06);
        rt.pointer_up(centre.0 + 40.0 * scale, centre.1 - 20.0 * scale);
        rt.frame(0.08);

        assert_eq!(
            rt.state.preview.selected_caption,
            Some(CaptionId::from("cap-1")),
            "clicking the caption selects it, not the video behind it"
        );
        assert!(
            rt.state.preview.selection.is_empty(),
            "the clip selection is cleared"
        );
        let placement = rt.state.store.project().captions[0]
            .placement()
            .expect("the drag wrote a placement override");
        let expected_x = (rect.x + rect.width / 2.0 + 40.0) / 1920.0;
        assert!(
            (placement.x - expected_x).abs() < 0.01,
            "caption moved right: placement {placement:?}, expected x {expected_x}"
        );

        // Dragging the SE corner resizes the caption (uniform scale grows).
        let (_, moved_rect) = caption_rects(rt.state.store.project(), time, canvas)
            .into_iter()
            .next()
            .expect("caption still laid out");
        let corner = to_screen(Point::new(
            moved_rect.x + moved_rect.width,
            moved_rect.y + moved_rect.height,
        ));
        rt.pointer_down(corner.0, corner.1);
        rt.frame(0.10);
        rt.pointer_move(corner.0 + 60.0 * scale, corner.1 + 30.0 * scale);
        rt.frame(0.12);
        rt.pointer_up(corner.0 + 60.0 * scale, corner.1 + 30.0 * scale);
        rt.frame(0.14);

        let resized = rt.state.store.project().captions[0]
            .placement()
            .expect("resize kept the placement");
        assert!(
            resized.scale > 1.05,
            "caption grew from its corner handle: {resized:?}"
        );
        assert!(rt.state.store.can_undo(), "the drags are undoable edits");
    }

    #[test]
    fn keystroke_over_fullscreen_video_selects_the_chip() {
        use ezdit_model::{Extra, KeystrokeChip, KeystrokeId, KeystrokeKind};
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.store.execute(
                "Add keystroke",
                Box::new(|project| {
                    project.keystrokes = Some(vec![KeystrokeChip {
                        id: KeystrokeId::from("key-1"),
                        start: 0.0,
                        end: 4.0,
                        text: "Ctrl+P".to_string(),
                        kind: KeystrokeKind::Shortcut,
                        keys: vec!["Ctrl".to_string(), "P".to_string()],
                        modifiers: Default::default(),
                        key_count: 2,
                        extra: Extra::new(),
                    }]);
                    true
                }),
            );
        });
        rt.frame(0.02);

        let canvas = Size::new(1920.0, 1080.0);
        let time = rt.state.transport.time();
        let (_, rect) = keystroke_rects(rt.state.store.project(), time, canvas)
            .into_iter()
            .next()
            .expect("chip is laid out");

        let (overlay_rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let frame = canvas_frame_rect(&rt.state);
        let view = rt.state.preview.view.effective();
        let ox = overlay_rect[0] + (view.offset_x - frame.x) as f32;
        let oy = overlay_rect[1] + (view.offset_y - frame.y) as f32;
        let scale = view.scale as f32;
        let centre = center_of(rect);
        let (x, y) = (ox + centre.x as f32 * scale, oy + centre.y as f32 * scale);

        rt.pointer_down(x, y);
        rt.frame(0.04);
        rt.pointer_move(x + 30.0 * scale, y);
        rt.frame(0.06);
        rt.pointer_up(x + 30.0 * scale, y);
        rt.frame(0.08);

        assert_eq!(
            rt.state.preview.selected_keystroke,
            Some(KeystrokeId::from("key-1")),
            "clicking the chip selects it over the video"
        );
        let chip = &rt.state.store.project().keystrokes.as_ref().unwrap()[0];
        let placement = chip.placement().expect("the drag wrote a placement");
        let expected_x = (centre.x + 30.0) / 1920.0;
        assert!(
            (placement.x - expected_x).abs() < 0.01,
            "chip moved right: {placement:?} expected x {expected_x}"
        );
    }

    #[test]
    fn selected_clip_png_shows_handles() {
        let gpu = Gpu::headless();
        let (w, h) = (1440u32, 900u32);
        let mut rt = runtime(w as f32, h as f32);
        select_screen(&mut rt);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, w, h);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let rgba = target.read(&gpu.device);
        let distinct: std::collections::HashSet<[u8; 3]> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        assert!(distinct.len() > 24, "the stage and handles draw");
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("snapshot.png");
        write_png(&path, w, h, &rgba).expect("png");
        let size = std::fs::metadata(&path).expect("png exists").len();
        assert!(size > 8192, "snapshot is a real image ({size} bytes)");
        if std::env::var_os("EZDT_KEEP_PNG").is_some() {
            std::fs::copy(&path, "/tmp/opencode/ezdit-preview-selection.png").ok();
        } else {
            std::fs::remove_file(&path).ok();
        }
    }

    #[test]
    fn preview_canvas_and_overlay_stay_locked_to_16_by_9() {
        for (w, h) in [(800.0, 1200.0), (1920.0, 600.0)] {
            let mut rt = runtime(w, h);
            rt.update(|s, _| s.preview.request_render());
            rt.frame(0.5);
            let (canvas_rect, _) = rt
                .presented("preview/canvas")
                .expect("preview/canvas is laid out");
            let (overlay_rect, _) = rt
                .presented("preview/overlay")
                .expect("preview/overlay is laid out");
            assert!(
                (canvas_rect[2] - overlay_rect[2]).abs() < 1.0
                    && (canvas_rect[3] - overlay_rect[3]).abs() < 1.0,
                "canvas and overlay match at {w}x{h}"
            );
            let aspect = canvas_rect[2] / canvas_rect[3].max(1.0);
            assert!(
                (aspect - (16.0 / 9.0)).abs() < 0.02,
                "expected 16:9 aspect at {w}x{h}, got {aspect:.4} ({}x{})",
                canvas_rect[2],
                canvas_rect[3]
            );
        }
    }

    #[test]
    fn blur_block_can_be_selected_moved_and_resized_directly() {
        use ezdit_model::BlurBlockId;
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.store.execute(
                "Add blur",
                Box::new(|project| {
                    // Normalized geometry: centre (600, 300) px, 400×200 px extents
                    // on the 1920×1080 demo canvas — the same units the scene uses.
                    project.blurs = Some(vec![BlurBlock {
                        id: BlurBlockId::from("blur-1"),
                        start: 0.0,
                        duration: 4.0,
                        x: 600.0 / 1920.0,
                        y: 300.0 / 1080.0,
                        width: 400.0 / 1920.0,
                        height: 200.0 / 1080.0,
                        strength: 0.85,
                        feather: 0.1,
                        radius: None,
                        follow: Default::default(),
                        fade: None,
                        rotation: 0.0,
                        extra: Default::default(),
                    }]);
                    true
                }),
            );
        });
        rt.frame(0.02);
        assert!(!rt.state.preview.blur_edit, "blur_edit stays false");
        assert!(
            rt.find("preview/toolbar").is_none(),
            "there is no floating Blur button: the block itself is the control"
        );

        let (rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let frame = canvas_frame_rect(&rt.state);
        let view = rt.state.preview.view.effective();
        let ox = rect[0] + (view.offset_x - frame.x) as f32;
        let oy = rect[1] + (view.offset_y - frame.y) as f32;
        let scale = view.scale as f32;

        // Click and drag inside the blur block to select and move it.
        let center = (ox + 600.0 * scale, oy + 300.0 * scale);
        rt.pointer_down(center.0, center.1);
        rt.frame(0.04);
        rt.pointer_move(center.0 + 40.0 * scale, center.1 + 20.0 * scale);
        rt.frame(0.06);
        rt.pointer_up(center.0 + 40.0 * scale, center.1 + 20.0 * scale);
        rt.frame(0.08);

        assert_eq!(
            rt.state.preview.selected_blur,
            Some(BlurBlockId::from("blur-1"))
        );
        let canvas = Size::new(1920.0, 1080.0);
        let moved = rt.state.store.project().blurs.as_ref().unwrap()[0].clone();
        let moved_rect = blur_project_rect(&moved, canvas);
        assert!(moved_rect.x > 420.0, "blur moved right (x={moved_rect:?})");
        assert!(moved_rect.y > 210.0, "blur moved down (y={moved_rect:?})");

        // Drag the SE corner handle to resize it.
        let se = (
            ox + (moved_rect.x + moved_rect.width) as f32 * scale,
            oy + (moved_rect.y + moved_rect.height) as f32 * scale,
        );
        rt.pointer_down(se.0, se.1);
        rt.frame(0.10);
        rt.pointer_move(se.0 - 50.0 * scale, se.1 - 30.0 * scale);
        rt.frame(0.12);
        rt.pointer_up(se.0 - 50.0 * scale, se.1 - 30.0 * scale);
        rt.frame(0.14);

        let resized = rt.state.store.project().blurs.as_ref().unwrap()[0].clone();
        let resized_rect = blur_project_rect(&resized, canvas);
        assert!(
            resized_rect.width < moved_rect.width && resized_rect.height < moved_rect.height,
            "blur resized from {moved_rect:?} to {resized_rect:?}"
        );
    }

    #[test]
    fn clicking_blur_over_fullscreen_video_selects_blur_and_resizes() {
        use ezdit_model::BlurBlockId;
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.store.execute(
                "Fullscreen video and blur",
                Box::new(|project| {
                    if let Some(clip) = project
                        .tracks
                        .iter_mut()
                        .flat_map(|track| track.clips.iter_mut())
                        .find(|clip| clip.id == ClipId::from("clip-screen"))
                    {
                        clip.transform.x = 0.0;
                        clip.transform.y = 0.0;
                        clip.transform.width = 1920.0;
                        clip.transform.height = 1080.0;
                        clip.transform.scale = 1.0;
                    }
                    // Normalized geometry: centre (700, 400) px, 400×200 px extents.
                    project.blurs = Some(vec![BlurBlock {
                        id: BlurBlockId::from("blur-top"),
                        start: 0.0,
                        duration: 4.0,
                        x: 700.0 / 1920.0,
                        y: 400.0 / 1080.0,
                        width: 400.0 / 1920.0,
                        height: 200.0 / 1080.0,
                        strength: 0.85,
                        feather: 0.1,
                        radius: None,
                        follow: Default::default(),
                        fade: None,
                        rotation: 0.0,
                        extra: Default::default(),
                    }]);
                    true
                }),
            );
            // Pre-select the fullscreen video clip behind the blur.
            let clip_id = ClipId::from("clip-screen");
            s.store.select_clip(Some(clip_id.clone()));
            s.preview.selection = vec![clip_id];
        });
        rt.frame(0.02);

        let (rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let frame = canvas_frame_rect(&rt.state);
        let view = rt.state.preview.view.effective();
        let ox = rect[0] + (view.offset_x - frame.x) as f32;
        let oy = rect[1] + (view.offset_y - frame.y) as f32;
        let scale = view.scale as f32;

        // Click inside the blur block (which sits on top of the fullscreen video clip).
        let center = (ox + 700.0 * scale, oy + 400.0 * scale);
        rt.pointer_down(center.0, center.1);
        rt.frame(0.04);
        rt.pointer_up(center.0, center.1);
        rt.frame(0.06);

        assert_eq!(
            rt.state.preview.selected_blur,
            Some(BlurBlockId::from("blur-top")),
            "clicking inside blur selects the blur"
        );
        assert_eq!(
            rt.state.inspector_ui.selected_blur,
            Some(BlurBlockId::from("blur-top")),
            "clicking inside blur opens the inspector blur resizer"
        );
        assert!(
            rt.state.preview.selection.is_empty(),
            "clip selection is cleared"
        );
        assert!(
            rt.state.store.selected_clip().is_none(),
            "store clip selection is cleared"
        );

        // Dragging the SE corner immediately resizes the blur, not the video clip behind it.
        let canvas = Size::new(1920.0, 1080.0);
        let before = rt.state.store.project().blurs.as_ref().unwrap()[0].clone();
        let before_rect = blur_project_rect(&before, canvas);
        let se = (
            ox + (before_rect.x + before_rect.width) as f32 * scale,
            oy + (before_rect.y + before_rect.height) as f32 * scale,
        );
        rt.pointer_down(se.0, se.1);
        rt.frame(0.08);
        rt.pointer_move(se.0 - 60.0 * scale, se.1 - 40.0 * scale);
        rt.frame(0.10);
        rt.pointer_up(se.0 - 60.0 * scale, se.1 - 40.0 * scale);
        rt.frame(0.12);

        let after = rt.state.store.project().blurs.as_ref().unwrap()[0].clone();
        let after_rect = blur_project_rect(&after, canvas);
        assert!(
            after_rect.width < before_rect.width && after_rect.height < before_rect.height,
            "blur resized from {before_rect:?} to {after_rect:?}"
        );
    }

    #[test]
    fn blur_over_fullscreen_video_click_drag_and_shift_resize_selects_blur_not_video() {
        use ezdit_model::BlurBlockId;
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.store.execute(
                "Fullscreen video and blur",
                Box::new(|project| {
                    if let Some(clip) = project
                        .tracks
                        .iter_mut()
                        .flat_map(|track| track.clips.iter_mut())
                        .find(|clip| clip.id == ClipId::from("clip-screen"))
                    {
                        clip.transform.x = 0.0;
                        clip.transform.y = 0.0;
                        clip.transform.width = 1920.0;
                        clip.transform.height = 1080.0;
                        clip.transform.scale = 1.0;
                    }
                    project.blurs = Some(vec![BlurBlock {
                        id: BlurBlockId::from("blur-drag"),
                        start: 0.0,
                        duration: 4.0,
                        x: 700.0 / 1920.0,
                        y: 400.0 / 1080.0,
                        width: 400.0 / 1920.0,
                        height: 200.0 / 1080.0,
                        strength: 0.85,
                        feather: 0.1,
                        radius: None,
                        follow: Default::default(),
                        fade: None,
                        rotation: 0.0,
                        extra: Default::default(),
                    }]);
                    true
                }),
            );
            let clip_id = ClipId::from("clip-screen");
            s.store.select_clip(Some(clip_id.clone()));
            s.preview.selection = vec![clip_id];
        });
        rt.frame(0.02);

        let (rect, _) = rt
            .presented("preview/overlay")
            .expect("overlay is laid out");
        let frame = canvas_frame_rect(&rt.state);
        let view = rt.state.preview.view.effective();
        let ox = rect[0] + (view.offset_x - frame.x) as f32;
        let oy = rect[1] + (view.offset_y - frame.y) as f32;
        let scale = view.scale as f32;
        let canvas = Size::new(1920.0, 1080.0);
        let clip_before = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("fullscreen clip")
            .transform;

        // Click-drag the blur body on top of the fullscreen video.
        let centre = (ox + 700.0 * scale, oy + 400.0 * scale);
        rt.pointer_down(centre.0, centre.1);
        rt.frame(0.04);
        rt.pointer_move(centre.0 + 80.0 * scale, centre.1 + 40.0 * scale);
        rt.frame(0.06);
        rt.pointer_up(centre.0 + 80.0 * scale, centre.1 + 40.0 * scale);
        rt.frame(0.08);

        assert_eq!(
            rt.state.preview.selected_blur,
            Some(BlurBlockId::from("blur-drag")),
            "the blur wins the click over the video underneath"
        );
        assert!(
            rt.state.preview.selection.is_empty() && rt.state.store.selected_clip().is_none(),
            "the video clip is not selected"
        );
        let moved = rt.state.store.project().blurs.as_ref().unwrap()[0].clone();
        let moved_rect = blur_project_rect(&moved, canvas);
        assert!(
            (moved_rect.x - 580.0).abs() < 2.0 && (moved_rect.y - 340.0).abs() < 2.0,
            "blur dragged to {moved_rect:?}, expected ~(580, 340)"
        );

        // Shift-lock (Lock-ratio toggle) SE resize keeps the 2:1 aspect.
        rt.update(|s, _| s.preview.aspect_lock = true);
        rt.frame(0.10);
        let se = (
            ox + (moved_rect.x + moved_rect.width) as f32 * scale,
            oy + (moved_rect.y + moved_rect.height) as f32 * scale,
        );
        rt.pointer_down(se.0, se.1);
        rt.frame(0.12);
        rt.pointer_move(se.0 + 100.0 * scale, se.1 + 10.0 * scale);
        rt.frame(0.14);
        rt.pointer_up(se.0 + 100.0 * scale, se.1 + 10.0 * scale);
        rt.frame(0.16);

        let resized = rt.state.store.project().blurs.as_ref().unwrap()[0].clone();
        let resized_rect = blur_project_rect(&resized, canvas);
        assert!(
            resized_rect.width > moved_rect.width + 50.0,
            "blur grew sideways: {moved_rect:?} -> {resized_rect:?}"
        );
        let ratio = resized_rect.width / resized_rect.height.max(1.0);
        assert!(
            (ratio - 2.0).abs() < 0.05,
            "Shift lock held the 2:1 aspect: ratio {ratio} ({resized_rect:?})"
        );
        let clip_after = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("fullscreen clip")
            .transform;
        assert_eq!(
            clip_after, clip_before,
            "the video underneath is untouched by blur drags"
        );
        assert!(rt.state.store.can_undo(), "blur drags are undoable edits");
    }
}
