//! The preview workstream: stage viewport, selection overlay and zero-copy compositor feed.
//!
//! [`overlay::stage`] is the element tree the shell embeds in the centre column. It reserves an
//! [`effect`](rune::El::effect) slot tagged [`PREVIEW_MARK`]; [`PreviewCompositor`] renders the
//! project onto Rune's own GPU device and blits it into that slot. On top, direct manipulation
//! draws crisp resize/rotate handles, snapping guides, marquee selection, inline crop handles and
//! blur-block editing.
//!
//! Gestures mutate the document through [`Store`] transactions: one pointer drag is exactly one
//! undo entry. All geometry is pure (`gesture`, `viewport`, `actions`) and covered by headless
//! tests; the GPU path lives in `gpu`.

pub mod actions;
pub mod gesture;
pub mod gpu;
pub mod overlay;
pub mod render;
pub mod viewport;
pub mod welcome;

pub use gpu::{PREVIEW_MARK, PreviewCompositor};
pub use overlay::stage;
pub use viewport::{FitMode, ViewportState, cap_for_playback};
pub use welcome::welcome;

use ezdit_core::{Point, Rect, Viewport};
use ezdit_editor::preview_gestures::{self, SnapGuide};
use ezdit_model::{
    BlurBlockId, CaptionId, ClipId, CropRect, KeystrokeId, Store, TextPlacement, Transform,
};
use rune::{Key, KeyEvent, NativeSurface};

use crate::preview::render::PreviewRenderer;

/// Everything the preview owns between frames.
pub struct Preview {
    /// Fit, zoom and pan.
    pub view: ViewportState,
    /// Selected clip ids, in selection order.
    pub selection: Vec<ClipId>,
    /// The live gesture, if the pointer is down.
    pub gesture: Option<gesture::Gesture>,
    /// Draw the inline crop frame for the single selection.
    pub crop_edit: bool,
    /// Aspect lock for clip resize.
    pub aspect_lock: bool,
    /// Draw and hit-test blur blocks.
    pub blur_edit: bool,
    /// The blur block being edited.
    pub selected_blur: Option<BlurBlockId>,
    /// The caption being edited on the canvas, if any.
    pub selected_caption: Option<CaptionId>,
    /// The keystroke chip being edited on the canvas, if any.
    pub selected_keystroke: Option<KeystrokeId>,
    /// Whether Shift was held at the last key event. Rune's `Drag` carries no
    /// modifiers, so the overlay tracks Shift here (the Lock-ratio toggle ORs in).
    pub shift_held: bool,
    /// Guides reported by the last gesture sample.
    pub guides: Vec<SnapGuide>,
    /// Marquee rectangle in project space.
    pub marquee: Option<Rect>,
    /// Human-readable renderer status, shown over the stage.
    pub status: Option<String>,
    /// The compositor feed (legacy CPU-upload path, kept for headless thumbnails).
    pub renderer: PreviewRenderer,
    /// Last status reported to the shell, so `tick` only wakes the UI on a change.
    reported_status: Option<String>,
    dirty: bool,
}

impl Preview {
    /// Creates the preview for a project canvas.
    #[must_use]
    pub fn new(canvas_width: f64, canvas_height: f64) -> Self {
        Self {
            view: ViewportState::new(canvas_width, canvas_height),
            selection: Vec::new(),
            gesture: None,
            crop_edit: false,
            aspect_lock: false,
            blur_edit: false,
            selected_blur: None,
            selected_caption: None,
            selected_keystroke: None,
            shift_held: false,
            guides: Vec::new(),
            marquee: None,
            status: None,
            renderer: PreviewRenderer::new(),
            reported_status: None,
            dirty: true,
        }
    }

    /// Records the laid-out stage size.
    pub fn layout(&mut self, width: f32, height: f32) {
        if self.view.layout(width, height) {
            self.dirty = true;
        }
    }

    /// Switches Fit/Fill from the shell's segmented control.
    pub fn set_fit(&mut self, index: usize) {
        self.view.set_fit(FitMode::from_index(index));
        self.dirty = true;
    }

    /// Marks the preview for a new compositor frame.
    pub fn request_render(&mut self) {
        self.dirty = true;
    }

    /// Converts the stage-space viewport into the compositor target's pixels.
    fn pixel_viewport(&self, pixels: [u32; 2]) -> Option<Viewport> {
        self.view.target_viewport(pixels)
    }

    /// Wires the shared media engine into the compositor feed.
    pub fn set_media_engine(&mut self, engine: std::sync::Arc<ezdit_media::MediaEngine>) {
        self.renderer.set_media_engine(engine);
        self.dirty = true;
    }

    /// Keeps the local selection in sync with the document store.
    pub fn sync_selection(&mut self, store: &Store) {
        if self.gesture.is_some() {
            return;
        }
        let stored = store.selected_clip().cloned();
        match stored {
            None => {
                if !self.selection.is_empty() {
                    self.selection.clear();
                }
            }
            Some(id) => {
                if !self.selection.contains(&id) {
                    self.selection = vec![id];
                }
            }
        }
    }

    /// Polls preview-owned state.
    ///
    /// The GPU work belongs to [`PreviewCompositor`], which reads the store, transport and view
    /// directly and renders in Rune's own frame. This only returns `true` when the renderer's
    /// status/error text changed, so a playing transport no longer rebuilds the whole UI tree at
    /// 60 Hz. Synchronous edits already redraw through their own Rune handlers.
    pub fn tick(&mut self, _time: f64, store: &Store, _surface: &NativeSurface, _dpr: f64) -> bool {
        self.sync_selection(store);
        self.dirty = false;
        let changed = self.status != self.reported_status;
        if changed {
            self.reported_status.clone_from(&self.status);
        }
        changed
    }

    /// Whether a resize drag keeps the dragged element's aspect ratio: the Lock-ratio
    /// toggle or Shift held down (tracked from key events, since `Drag` has no mods).
    #[must_use]
    pub fn keep_aspect(&self) -> bool {
        self.aspect_lock || self.shift_held
    }

    /// Handles preview-owned keys: Escape deselects, Delete removes, arrows nudge.
    ///
    /// Returns `true` when the key was consumed.
    pub fn handle_key(&mut self, event: &KeyEvent, store: &mut Store) -> bool {
        self.shift_held = event.mods.shift;
        if event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.logo {
            return false;
        }
        match &event.key {
            Key::Text(text) => {
                let center = Point::new(self.view.stage.width / 2.0, self.view.stage.height / 2.0);
                let changed = match text.as_str() {
                    "0" => {
                        self.view.reset();
                        true
                    }
                    "+" | "=" => self.view.zoom_at(center, 1.2),
                    "-" | "_" => self.view.zoom_at(center, 1.0 / 1.2),
                    _ => false,
                };
                if changed {
                    self.request_render();
                }
                changed
            }
            Key::Escape => {
                if self.selection.is_empty()
                    && self.selected_blur.is_none()
                    && self.selected_caption.is_none()
                    && self.selected_keystroke.is_none()
                {
                    return false;
                }
                self.selection.clear();
                self.crop_edit = false;
                self.selected_blur = None;
                self.selected_caption = None;
                self.selected_keystroke = None;
                store.select_clip(None);
                self.request_render();
                true
            }
            Key::Delete | Key::Backspace => {
                if let Some(caption_id) = self.selected_caption.clone() {
                    let changed = store.execute(
                        "Delete caption",
                        Box::new(move |project| {
                            let before = project.captions.len();
                            project.captions.retain(|caption| caption.id != caption_id);
                            project.captions.len() != before
                        }),
                    );
                    if changed {
                        self.selected_caption = None;
                        self.request_render();
                    }
                    return changed;
                }
                if let Some(chip_id) = self.selected_keystroke.clone() {
                    let changed = store.execute(
                        "Delete keystroke",
                        Box::new(move |project| {
                            let Some(chips) = project.keystrokes.as_deref() else {
                                return false;
                            };
                            let before = chips.len();
                            let mut next: Vec<_> = chips
                                .iter()
                                .filter(|chip| chip.id != chip_id)
                                .cloned()
                                .collect();
                            next.sort_by(|a, b| a.start.total_cmp(&b.start));
                            if next.len() == before {
                                return false;
                            }
                            project.keystrokes = Some(next);
                            true
                        }),
                    );
                    if changed {
                        self.selected_keystroke = None;
                        self.request_render();
                    }
                    return changed;
                }
                let ids = self.selection.clone();
                if ids.is_empty() {
                    return false;
                }
                let changed = store.execute(
                    "Delete clips",
                    Box::new(move |project| {
                        let mut changed = false;
                        for track in &mut project.tracks {
                            let before = track.clips.len();
                            track.clips.retain(|clip| !ids.contains(&clip.id));
                            changed |= track.clips.len() != before;
                        }
                        changed
                    }),
                );
                if changed {
                    self.selection.clear();
                    self.selected_blur = None;
                    store.select_clip(None);
                    self.request_render();
                }
                true
            }
            Key::Left | Key::Right | Key::Up | Key::Down => {
                // A selected caption/chip nudges its own placement instead of the clips.
                if self.selected_caption.is_some() || self.selected_keystroke.is_some() {
                    let step = if event.mods.shift { 10.0 } else { 1.0 };
                    let (dx, dy) = match &event.key {
                        Key::Left => (-step, 0.0),
                        Key::Right => (step, 0.0),
                        Key::Up => (0.0, -step),
                        Key::Down => (0.0, step),
                        _ => (0.0, 0.0),
                    };
                    let changed = if let Some(id) = self.selected_caption.clone() {
                        let current = store
                            .project()
                            .captions
                            .iter()
                            .find(|caption| caption.id == id)
                            .and_then(ezdit_model::Caption::placement)
                            .unwrap_or(TextPlacement {
                                x: 0.5,
                                y: 0.9,
                                scale: 1.0,
                            });
                        let canvas = store.project().canvas;
                        apply_caption_placement(
                            store,
                            &id,
                            TextPlacement {
                                x: (current.x + dx / f64::from(canvas.width.max(1)))
                                    .clamp(0.0, 1.0),
                                y: (current.y + dy / f64::from(canvas.height.max(1)))
                                    .clamp(0.0, 1.0),
                                scale: current.scale,
                            },
                        )
                    } else if let Some(id) = self.selected_keystroke.clone() {
                        let current = store
                            .project()
                            .keystrokes
                            .as_deref()
                            .unwrap_or_default()
                            .iter()
                            .find(|chip| chip.id == id)
                            .and_then(ezdit_model::KeystrokeChip::placement)
                            .unwrap_or(TextPlacement {
                                x: 0.5,
                                y: 0.9,
                                scale: 1.0,
                            });
                        let canvas = store.project().canvas;
                        apply_keystroke_placement(
                            store,
                            &id,
                            TextPlacement {
                                x: (current.x + dx / f64::from(canvas.width.max(1)))
                                    .clamp(0.0, 1.0),
                                y: (current.y + dy / f64::from(canvas.height.max(1)))
                                    .clamp(0.0, 1.0),
                                scale: current.scale,
                            },
                        )
                    } else {
                        false
                    };
                    if changed {
                        self.request_render();
                    }
                    return changed;
                }
                if self.selection.is_empty() {
                    return false;
                }
                let step = if event.mods.shift { 10.0 } else { 1.0 };
                let (dx, dy) = match &event.key {
                    Key::Left => (-step, 0.0),
                    Key::Right => (step, 0.0),
                    Key::Up => (0.0, -step),
                    Key::Down => (0.0, step),
                    _ => (0.0, 0.0),
                };
                let drafts: Vec<(ClipId, Transform)> = self
                    .selection
                    .iter()
                    .filter_map(|id| store.project().find_clip(id))
                    .map(|clip| {
                        (
                            clip.id.clone(),
                            preview_gestures::sanitize_transform(
                                &preview_gestures::translate_transform(&clip.transform, dx, dy),
                            ),
                        )
                    })
                    .collect();
                if drafts.is_empty() {
                    return false;
                }
                store.begin_transaction("Nudge clips");
                apply_transforms(store, &drafts);
                store.commit_transaction();
                self.request_render();
                true
            }
            _ => false,
        }
    }
}

impl Default for Preview {
    fn default() -> Self {
        Self::new(1920.0, 1080.0)
    }
}

/// Applies a batch of transforms as one edit.
pub fn apply_transforms(store: &mut Store, drafts: &[(ClipId, Transform)]) -> bool {
    if drafts.is_empty() {
        return false;
    }
    let drafts = drafts.to_vec();
    store.execute(
        "Transform clips",
        Box::new(move |project| {
            let mut changed = false;
            for track in &mut project.tracks {
                for clip in &mut track.clips {
                    if let Some((_, transform)) = drafts.iter().find(|(id, _)| id == &clip.id)
                        && clip.transform != *transform
                    {
                        clip.transform = *transform;
                        changed = true;
                    }
                }
            }
            changed
        }),
    )
}

/// Applies one caption placement override (set by a preview drag) as an edit.
pub fn apply_caption_placement(
    store: &mut Store,
    caption_id: &CaptionId,
    placement: TextPlacement,
) -> bool {
    let next =
        ezdit_model::set_caption_placement(&store.project_arc(), caption_id, Some(placement));
    if std::sync::Arc::ptr_eq(&next, &store.project_arc()) {
        return false;
    }
    store.execute(
        "Move caption",
        Box::new(move |project| {
            *project = (*next).clone();
            true
        }),
    )
}

/// Applies one keystroke placement override (set by a preview drag) as an edit.
pub fn apply_keystroke_placement(
    store: &mut Store,
    chip_id: &KeystrokeId,
    placement: TextPlacement,
) -> bool {
    let next = ezdit_model::set_keystroke_placement(&store.project_arc(), chip_id, Some(placement));
    if std::sync::Arc::ptr_eq(&next, &store.project_arc()) {
        return false;
    }
    store.execute(
        "Move keystroke",
        Box::new(move |project| {
            *project = (*next).clone();
            true
        }),
    )
}

/// Applies one crop as an edit.
pub fn apply_crop(store: &mut Store, clip_id: &ClipId, crop: CropRect) -> bool {
    let clip_id = clip_id.clone();
    store.execute(
        "Crop clip",
        Box::new(move |project| {
            for track in &mut project.tracks {
                for clip in &mut track.clips {
                    if clip.id == clip_id && clip.crop != Some(crop) {
                        clip.crop = Some(crop);
                        return true;
                    }
                }
            }
            false
        }),
    )
}

/// Applies one blur-block edit.
pub fn apply_blur(store: &mut Store, block: ezdit_model::BlurBlock) -> bool {
    store.execute(
        "Edit blur",
        Box::new(move |project| {
            let Some(blocks) = project.blurs.as_mut() else {
                return false;
            };
            let Some(existing) = blocks.iter_mut().find(|candidate| candidate.id == block.id)
            else {
                return false;
            };
            if *existing == block {
                return false;
            }
            *existing = block;
            true
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_model::{Clip, ClipId, ClipKind, Project, ProjectId, Track, TrackId, TrackKind};

    fn store() -> Store {
        let mut project = Project::blank(ProjectId::from("preview-ops"), "Preview ops");
        project.tracks = vec![Track {
            id: TrackId::from("track"),
            kind: TrackKind::Video,
            name: "Screen".to_string(),
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::from("clip"),
                name: "Screen".to_string(),
                kind: ClipKind::Screen,
                start: 0.0,
                duration: 2.0,
                source_in: 0.0,
                media_id: None,
                transform: Transform {
                    x: 10.0,
                    y: 10.0,
                    width: 100.0,
                    height: 80.0,
                    ..Transform::default()
                },
                keyframes: Default::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: Default::default(),
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Default::default(),
            }],
            extra: Default::default(),
        }];
        Store::new(project)
    }

    #[test]
    fn transform_batches_are_one_undo_entry() {
        let mut store = store();
        let moved = Transform {
            x: 200.0,
            ..store
                .project()
                .find_clip(&ClipId::from("clip"))
                .unwrap()
                .transform
        };
        store.begin_transaction("Move clip");
        assert!(apply_transforms(
            &mut store,
            &[(ClipId::from("clip"), moved)]
        ));
        store.commit_transaction();
        assert_eq!(
            store
                .project()
                .find_clip(&ClipId::from("clip"))
                .unwrap()
                .transform
                .x,
            200.0
        );
        assert!(store.undo());
        assert_eq!(
            store
                .project()
                .find_clip(&ClipId::from("clip"))
                .unwrap()
                .transform
                .x,
            10.0
        );
    }

    #[test]
    fn playback_ticks_do_not_rebuild_the_ui_tree() {
        let store = store();
        let surface = rune::NativeSurface::new();
        let mut preview = Preview::new(1920.0, 1080.0);
        preview.layout(960.0, 540.0);
        assert!(
            !preview.tick(0.0, &store, &surface, 1.0),
            "an unchanged status does not wake the UI"
        );
        assert!(
            !preview.tick(1.0 / 60.0, &store, &surface, 1.0),
            "a playing clock does not wake the UI"
        );
        assert!(
            !preview.tick(2.0 / 60.0, &store, &surface, 1.0),
            "playback never rebuilds the tree frame after frame"
        );
    }

    #[test]
    fn a_renderer_status_change_wakes_the_ui_once() {
        let store = store();
        let surface = rune::NativeSurface::new();
        let mut preview = Preview::new(1920.0, 1080.0);
        preview.layout(960.0, 540.0);
        assert!(!preview.tick(0.0, &store, &surface, 1.0));
        preview.status = Some("The preview renderer stopped.".to_string());
        assert!(
            preview.tick(0.0, &store, &surface, 1.0),
            "a new error text redraws the status overlay"
        );
        assert!(
            !preview.tick(0.0, &store, &surface, 1.0),
            "the same status does not wake the UI again"
        );
        preview.status = None;
        assert!(preview.tick(0.0, &store, &surface, 1.0));
    }

    #[test]
    fn fit_and_fill_change_the_rendered_viewport_and_request_a_frame() {
        let mut preview = Preview::new(1920.0, 1080.0);
        preview.layout(800.0, 800.0);
        let fit_pixels = preview.view.render_size(1.0);
        assert_eq!(fit_pixels, [800, 450], "Fit keeps the 16:9 canvas aspect");
        let fit = preview
            .pixel_viewport(fit_pixels)
            .expect("the stage has a viewport");
        assert!((fit.scale - 800.0 / 1920.0).abs() < 1e-9);
        assert_eq!(fit.offset_y, 0.0, "the target is the composition rect");

        preview.dirty = false;
        preview.set_fit(1);
        assert!(preview.dirty, "switching Fit/Fill redraws immediately");
        let fill = preview
            .pixel_viewport([800, 800])
            .expect("the stage has a viewport");
        assert!(fill.scale > fit.scale, "Fill covers the stage");
        assert!(fill.offset_x < 0.0, "Fill crops the horizontal overflow");
    }

    #[test]
    fn store_edits_redraw_through_their_handler_not_through_poll() {
        let mut store = store();
        let surface = rune::NativeSurface::new();
        let mut preview = Preview::new(1920.0, 1080.0);
        preview.layout(960.0, 540.0);
        assert!(!preview.tick(0.0, &store, &surface, 1.0));

        assert!(store.execute(
            "Rename project",
            Box::new(|project| {
                project.name = "Renamed".to_string();
                true
            }),
        ));
        assert!(
            !preview.tick(0.0, &store, &surface, 1.0),
            "the edit's own Rune handler redraws; poll must not rebuild the tree"
        );
    }

    #[test]
    fn crop_and_delete_edit_the_document() {
        let mut store = store();
        let crop = CropRect {
            x: 0.1,
            y: 0.1,
            width: 0.8,
            height: 0.8,
        };
        assert!(apply_crop(&mut store, &ClipId::from("clip"), crop));
        assert_eq!(
            store
                .project()
                .find_clip(&ClipId::from("clip"))
                .unwrap()
                .crop,
            Some(crop)
        );

        let mut preview = Preview::new(1920.0, 1080.0);
        preview.selection = vec![ClipId::from("clip")];
        assert!(preview.handle_key(
            &KeyEvent {
                key: Key::Delete,
                mods: rune::Mods::default(),
            },
            &mut store,
        ));
        assert!(
            store.project().find_clip(&ClipId::from("clip")).is_none(),
            "the clip is deleted"
        );
        assert!(store.undo(), "delete is one undo entry");
        assert!(store.project().find_clip(&ClipId::from("clip")).is_some());
    }
}
