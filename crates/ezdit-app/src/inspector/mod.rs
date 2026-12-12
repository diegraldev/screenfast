//! The inspector: every property of the selected clip, the project look, captions, keys,
//! effects and audio, bound to the document store with one undo entry per edit.
//!
//! The panel is generic over [`Host`] so it can sit inside the app shell without owning a second
//! undo stack: the host supplies the project, the playhead, the selection and the store writes.
//! Continuous gestures (scrubbers and sliders) open a store transaction on press and commit it on
//! release, so dragging a value is one undo entry, not one per frame.
//!
//! Layout follows the PWA's inspector (tabs, segmented groups, collapsible cards) but the cards
//! open on Rune springs and every control is a native Rune element.

#![allow(dead_code)]

use std::sync::Arc;

use ezdit_model::{
    BlurBlockId, CameraFocusId, CameraFocusPatch, CameraFocusSegment, Caption, CaptionId,
    CaptionPatch, Clip, ClipId, ClipKind, ClipPatch, KeystrokeId, KeystrokeStylePatch, Project,
    TransformPatch, ZoomId, ZoomSegment,
};
use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, col, el, icon, row, text};

use crate::icons;
use crate::theme::{metrics, palette};
use crate::ui;

pub mod pure;
mod sections;
mod widgets;

pub use widgets::Swatch;

/// Which scope the legacy inspector view was showing.
///
/// The consolidated options panel now derives its scope from the rail and the contextual
/// selection, but the timeline still records the edited element's scope here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    /// The selected clip's properties.
    #[default]
    Clip,
    /// Project-wide settings.
    Project,
}

/// The categories in the vertical icon rail.
///
/// The rail replaces the old right-hand inspector column: each entry selects what the single
/// left options panel shows. `Media` is rendered by the shell (the media bin owns its own host
/// trait); every other variant maps onto the general cards in [`Section`]. Individual elements
/// selected on the timeline or canvas open their own contextual panel instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeftTab {
    /// The media library.
    #[default]
    Media,
    /// Canvas overview and background look.
    Canvas,
    /// General zoom and blur defaults.
    Effects,
    /// General cursor styling.
    Cursor,
    /// General audio mix and SFX.
    Audio,
    /// General captions and keystroke overlay.
    Text,
}

impl LeftTab {
    /// Every rail entry, top to bottom.
    pub const ALL: [Self; 6] = [
        Self::Media,
        Self::Canvas,
        Self::Effects,
        Self::Cursor,
        Self::Audio,
        Self::Text,
    ];

    /// A stable key for element identity and tests.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Media => "media",
            Self::Canvas => "canvas",
            Self::Effects => "effects",
            Self::Cursor => "cursor",
            Self::Audio => "audio",
            Self::Text => "text",
        }
    }

    /// The one-word label under the rail icon.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Media => "Media",
            Self::Canvas => "Canvas",
            Self::Effects => "Effects",
            Self::Cursor => "Cursor",
            Self::Audio => "Audio",
            Self::Text => "Text",
        }
    }

    /// The panel heading.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Media => "MEDIA",
            Self::Canvas => "CANVAS & BACKGROUND",
            Self::Effects => "EFFECTS",
            Self::Cursor => "CURSOR",
            Self::Audio => "AUDIO",
            Self::Text => "TEXT & CAPTIONS",
        }
    }

    /// The rail glyph.
    #[must_use]
    pub fn glyph(self) -> &'static rune::text::Icon {
        match self {
            Self::Media => &icons::FolderOpen,
            Self::Canvas => &icons::Monitor,
            Self::Effects => &icons::Sparkles,
            Self::Cursor => &icons::Pointer,
            Self::Audio => &icons::Volume,
            Self::Text => &icons::Captions,
        }
    }
}

/// The specific element whose contextual panel is open in the left options panel.
///
/// A rail click clears it and returns to that category's general cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextPanel {
    /// A selected timeline clip (video, webcam or audio).
    Clip(ClipId),
    /// A selected zoom segment.
    Zoom(ZoomId),
    /// A selected blur block.
    Blur(BlurBlockId),
    /// A selected camera fullscreen segment.
    CameraFocus(CameraFocusId),
    /// A selected caption.
    Caption(CaptionId),
    /// A selected keystroke chip.
    Keystroke(KeystrokeId),
}

impl ContextPanel {
    /// A stable key for the panel body and tests.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Clip(id) => format!("clip-{}", id.as_str()),
            Self::Zoom(id) => format!("zoom-{}", id.as_str()),
            Self::Blur(id) => format!("blur-{}", id.as_str()),
            Self::CameraFocus(id) => format!("camera-focus-{}", id.as_str()),
            Self::Caption(id) => format!("caption-{}", id.as_str()),
            Self::Keystroke(id) => format!("keystroke-{}", id.as_str()),
        }
    }

    /// The short badge shown in the contextual header.
    #[must_use]
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Clip(_) => "CLIP",
            Self::Zoom(_) => "ZOOM",
            Self::Blur(_) => "BLUR",
            Self::CameraFocus(_) => "CAMERA",
            Self::Caption(_) => "CAPTION",
            Self::Keystroke(_) => "KEYSTROKE",
        }
    }
}

/// One collapsible inspector card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// Clip transform.
    Transform,
    /// Layer appearance.
    Appearance,
    /// Webcam mask and matte.
    Webcam,
    /// Synthetic cursor.
    Cursor,
    /// Clip zoom keyframes and segments.
    Zoom,
    /// Selected zoom segment.
    ZoomSegment,
    /// Selected camera fullscreen segment.
    CameraFocusSegment,
    /// Captions.
    Captions,
    /// Keystroke overlay.
    Keys,
    /// Blur / redaction.
    Blur,
    /// Project background.
    Background,
    /// Clip audio.
    Audio,
    /// Canvas overview.
    Canvas,
}

impl Section {
    /// Every card, in display order.
    pub const ALL: [Self; 13] = [
        Self::Transform,
        Self::Appearance,
        Self::Webcam,
        Self::Cursor,
        Self::Zoom,
        Self::ZoomSegment,
        Self::CameraFocusSegment,
        Self::Captions,
        Self::Keys,
        Self::Blur,
        Self::Background,
        Self::Audio,
        Self::Canvas,
    ];

    /// The stable key used for persistence and element identity.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Transform => "transform",
            Self::Appearance => "appearance",
            Self::Webcam => "webcam",
            Self::Cursor => "cursor",
            Self::Zoom => "zoom",
            Self::ZoomSegment => "zoom-segment",
            Self::CameraFocusSegment => "camera-focus-segment",
            Self::Captions => "captions",
            Self::Keys => "keys",
            Self::Blur => "blur",
            Self::Background => "background",
            Self::Audio => "audio",
            Self::Canvas => "canvas",
        }
    }

    /// The uppercase card title.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Transform => "TRANSFORM",
            Self::Appearance => "APPEARANCE",
            Self::Webcam => "WEBCAM",
            Self::Cursor => "CURSOR",
            Self::Zoom => "ZOOM",
            Self::ZoomSegment => "ZOOM SEGMENT",
            Self::CameraFocusSegment => "CAMERA FULLSCREEN",
            Self::Captions => "CAPTIONS",
            Self::Keys => "KEYS",
            Self::Blur => "BLUR / REDACTION",
            Self::Background => "BACKGROUND",
            Self::Audio => "AUDIO",
            Self::Canvas => "CANVAS",
        }
    }

    /// The leading glyph.
    #[must_use]
    pub fn glyph(self) -> &'static rune::text::Icon {
        match self {
            Self::Transform => &icons::Maximize,
            Self::Appearance => &icons::Wand,
            Self::Webcam => &icons::Video,
            Self::Cursor => &icons::Pointer,
            Self::Zoom | Self::ZoomSegment => &icons::ZoomIn,
            Self::CameraFocusSegment => &icons::Maximize,
            Self::Captions => &icons::Captions,
            Self::Keys => &icons::Keyboard,
            Self::Blur => &icons::Eye,
            Self::Background => &icons::Image,
            Self::Audio => &icons::Volume,
            Self::Canvas => &icons::Monitor,
        }
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or_default()
    }
}

/// Inspector-owned interface state: rail category, open cards, popups and lane selections.
pub struct InspectorUi {
    /// Legacy scope recorded by timeline selection.
    pub tab: Tab,
    /// The active icon-rail category.
    pub left_tab: LeftTab,
    /// The specific element whose contextual panel is open, if any.
    pub context: Option<ContextPanel>,
    /// The open select popup, if any.
    pub open_select: Option<&'static str>,
    /// Selected zoom block in the Effects lane.
    pub selected_zoom: Option<ZoomId>,
    /// Selected caption block.
    pub selected_caption: Option<CaptionId>,
    /// Selected blur block.
    pub selected_blur: Option<BlurBlockId>,
    /// Selected camera fullscreen segment.
    pub selected_camera_focus: Option<CameraFocusId>,
    /// Selected keystroke chip.
    pub selected_keystroke: Option<KeystrokeId>,
    /// Transient text buffer for the selected caption.
    pub caption_edit: TextEdit,
    /// Caption ID currently mirrored into `caption_edit`.
    pub caption_edit_id: Option<CaptionId>,
    /// Transient text buffer for the selected keystroke chip.
    pub keystroke_edit: TextEdit,
    /// Keystroke ID currently mirrored into `keystroke_edit`.
    pub keystroke_edit_id: Option<KeystrokeId>,
    /// Default scale for newly added zoom segments.
    pub zoom_default_scale: f64,
    /// Default lead-in ramp (seconds) for newly added zoom segments.
    pub zoom_default_lead_in: f64,
    /// Default tail ramp (seconds) for newly added zoom segments.
    pub zoom_default_tail: f64,
    /// Default strength for newly added blur blocks.
    pub blur_default_strength: f64,
    /// Default feather for newly added blur blocks.
    pub blur_default_feather: f64,
    /// Default corner radius for newly added blur blocks.
    pub blur_default_radius: f64,
    /// Default follow mode for newly added blur blocks.
    pub blur_default_follow: ezdit_model::BlurFollowMode,
    open: [bool; Section::ALL.len()],
}

impl Default for InspectorUi {
    fn default() -> Self {
        Self::new()
    }
}

impl InspectorUi {
    /// A fresh panel on the Media rail with every card open.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tab: Tab::Clip,
            left_tab: LeftTab::Media,
            context: None,
            open_select: None,
            selected_zoom: None,
            selected_caption: None,
            selected_blur: None,
            selected_camera_focus: None,
            selected_keystroke: None,
            caption_edit: TextEdit::new(""),
            caption_edit_id: None,
            keystroke_edit: TextEdit::new(""),
            keystroke_edit_id: None,
            zoom_default_scale: pure::ZOOM_DEFAULT_SCALE,
            zoom_default_lead_in: pure::ZOOM_DEFAULT_LEAD_IN,
            zoom_default_tail: pure::ZOOM_DEFAULT_TAIL,
            blur_default_strength: 0.85,
            blur_default_feather: 0.12,
            blur_default_radius: 0.22,
            blur_default_follow: ezdit_model::BlurFollowMode::Fixed,
            open: [true; Section::ALL.len()],
        }
    }

    /// Whether a card is expanded.
    #[must_use]
    pub fn is_open(&self, section: Section) -> bool {
        self.open[section.index()]
    }

    /// Expands or collapses a card.
    pub fn toggle(&mut self, section: Section) {
        let index = section.index();
        self.open[index] = !self.open[index];
    }

    /// Opens the contextual panel for one element.
    pub fn open_context(&mut self, context: ContextPanel) {
        self.context = Some(context);
    }

    /// Returns to the general rail tab.
    pub fn close_context(&mut self) {
        self.context = None;
    }
}

/// What the webcam card shows under the Background blur controls.
///
/// The shell computes this from its matte controller and model download
/// state; scratch/test hosts report [`BlurStatus::Ready`] by default.
#[derive(Clone, Debug, PartialEq)]
pub enum BlurStatus {
    /// Matte ready (or nothing to prepare): render nothing extra.
    Ready,
    /// Segmentation running; fraction `0..=1` when known.
    Preparing(f64),
    /// No matte model installed: offer the one-click download.
    MissingModel,
    /// Model download running; fraction `0..=1`.
    Downloading(f64),
    /// Preparation failed; carries the actionable reason.
    Failed(String),
}

/// Everything the inspector needs from the application.
///
/// The shell implements this over its [`ezdit_model::Store`]; tests implement it over a scratch
/// store. Edits go through the default helpers so every section talks to `ezdit_model::ops`.
pub trait Host: 'static {
    /// Borrows the current project.
    fn project(&self) -> &Project;
    /// A cheap snapshot used for pure edits.
    fn project_arc(&self) -> Arc<Project>;
    /// The timeline playhead in seconds.
    fn playhead(&self) -> f64;
    /// The selected clip, if any.
    fn selected_clip(&self) -> Option<ClipId>;
    /// Borrows inspector state.
    fn ui(&self) -> &InspectorUi;
    /// Mutably borrows inspector state.
    fn ui_mut(&mut self) -> &mut InspectorUi;
    /// Records a completed project snapshot as one undo entry.
    fn commit(&mut self, label: &'static str, next: Arc<Project>);
    /// Opens a gesture transaction.
    fn begin_gesture(&mut self, label: &'static str);
    /// Closes the gesture transaction, collapsing every intermediate value into one entry.
    fn end_gesture(&mut self);

    /// Applies a hand-written project edit with a fresh `updatedAt`.
    fn edit_project(&mut self, label: &'static str, edit: impl FnOnce(&mut Project) -> bool) {
        let current = self.project_arc();
        let mut next = (*current).clone();
        if !edit(&mut next) {
            return;
        }
        next.updated_at = ezdit_model::now_iso8601();
        self.commit(label, Arc::new(next));
    }

    /// Patches one clip through `ezdit_model::update_clip`.
    fn edit_clip(&mut self, label: &'static str, clip_id: &ClipId, patch: ClipPatch) {
        let project = self.project_arc();
        let next = ezdit_model::update_clip(&project, clip_id, patch);
        self.commit(label, next);
    }

    /// Merges a transform patch.
    fn edit_transform(&mut self, label: &'static str, clip_id: &ClipId, patch: TransformPatch) {
        let project = self.project_arc();
        let next = ezdit_model::set_clip_transform(&project, clip_id, patch);
        self.commit(label, next);
    }

    /// Sets clip gain.
    fn set_volume(&mut self, label: &'static str, clip_id: &ClipId, volume: f64) {
        let project = self.project_arc();
        let next = ezdit_model::set_clip_volume(&project, clip_id, volume);
        self.commit(label, next);
    }

    /// Patches one caption, preserving word timings.
    fn edit_caption(&mut self, label: &'static str, caption_id: &CaptionId, patch: CaptionPatch) {
        let project = self.project_arc();
        let next = ezdit_model::update_caption(&project, caption_id, patch);
        self.commit(label, next);
    }

    /// Replaces the caption track.
    fn set_captions(&mut self, label: &'static str, captions: Vec<Caption>) {
        let project = self.project_arc();
        let next = ezdit_model::set_project_captions(&project, captions);
        self.commit(label, next);
    }

    /// Replaces the zoom lane.
    fn set_zooms(&mut self, label: &'static str, zooms: Vec<ZoomSegment>) {
        let project = self.project_arc();
        let next = ezdit_model::set_project_zooms(&project, zooms);
        self.commit(label, next);
    }

    /// Replaces the blur lane.
    fn set_blurs(&mut self, label: &'static str, blurs: Vec<ezdit_model::BlurBlock>) {
        let project = self.project_arc();
        let next = ezdit_model::set_project_blurs(&project, blurs);
        self.commit(label, next);
    }

    /// Adds a camera fullscreen segment.
    fn add_camera_focus(&mut self, label: &'static str, segment: CameraFocusSegment) {
        let project = self.project_arc();
        let next = ezdit_model::add_camera_focus(&project, segment);
        self.commit(label, next);
    }

    /// Patches one camera fullscreen segment.
    fn edit_camera_focus(
        &mut self,
        label: &'static str,
        id: &CameraFocusId,
        patch: CameraFocusPatch,
    ) {
        let project = self.project_arc();
        let next = ezdit_model::edit_camera_focus(&project, id, patch);
        self.commit(label, next);
    }

    /// Removes a camera fullscreen segment.
    fn remove_camera_focus(&mut self, label: &'static str, id: &CameraFocusId) {
        let project = self.project_arc();
        let next = ezdit_model::remove_camera_focus(&project, id);
        self.commit(label, next);
    }

    /// Replaces the keystroke lane.
    fn set_keystrokes(&mut self, label: &'static str, chips: Vec<ezdit_model::KeystrokeChip>) {
        let project = self.project_arc();
        let next = ezdit_model::set_project_keystrokes(&project, chips);
        self.commit(label, next);
    }

    /// Patches the keystroke overlay presentation.
    fn edit_keystroke_style(&mut self, label: &'static str, patch: KeystrokeStylePatch) {
        let project = self.project_arc();
        let next = ezdit_model::update_keystroke_style(&project, patch);
        self.commit(label, next);
    }

    /// Moves every caption to a global 9-point anchor, clearing per-caption drag
    /// overrides. One undo entry.
    fn set_all_caption_positions(&mut self, position: ezdit_model::CaptionPosition) {
        let project = self.project_arc();
        let next = ezdit_model::set_all_caption_positions(&project, position);
        self.commit("Caption position", next);
    }

    /// Applies one caption style to **every** caption and stores it as the
    /// project-wide default (the general Captions card). One undo entry.
    fn set_all_caption_style(&mut self, style: ezdit_model::CaptionStyle) {
        let project = self.project_arc();
        let next = ezdit_model::set_all_caption_style(&project, style);
        self.commit("Caption style", next);
    }

    /// Applies one caption preset look to **every** caption and stores it as
    /// the project-wide default (the general Captions card). One undo entry.
    fn set_all_caption_preset(&mut self, preset: &'static ezdit_model::CaptionPreset) {
        let project = self.project_arc();
        let next = ezdit_model::apply_caption_preset_to_all(&project, preset);
        self.commit("Caption preset", next);
    }

    /// Moves every keystroke chip to a global 9-point anchor, clearing per-chip drag
    /// overrides. One undo entry.
    fn set_all_keystroke_positions(&mut self, position: ezdit_model::KeystrokePosition) {
        let project = self.project_arc();
        let next = ezdit_model::set_all_keystroke_positions(&project, position);
        self.commit("Keystroke position", next);
    }

    /// Whether recording telemetry is available to regenerate auto-edit.
    ///
    /// The shell overrides this with the telemetry captured alongside the
    /// take; scratch/test hosts default to `false` (button disabled).
    fn can_regenerate_auto_edit(&self, _clip: &ClipId) -> bool {
        false
    }

    /// Regenerates auto-zoom, keystroke chips and SFX for one clip from its
    /// recorded telemetry, as one undo entry. No-op by default.
    fn regenerate_auto_edit(&mut self, _clip: &ClipId) {}

    /// Opens the captions dialog (the shell owns Whisper and the worker).
    /// No-op by default.
    fn open_captions(&mut self) {}

    /// Background-blur readiness for the webcam card. The shell overrides
    /// this with its matte controller + download state; default is ready.
    fn background_blur_status(&self, _clip: &Clip) -> BlurStatus {
        BlurStatus::Ready
    }

    /// Downloads the webcam matte model when missing, or retries matte
    /// preparation when a clip failed. No-op by default.
    fn download_matte_model(&mut self) {}

    /// Cancels an in-flight matte model download. No-op by default.
    fn cancel_matte_download(&mut self) {}
}

fn first_screen_clip(project: &Project) -> Option<&Clip> {
    project
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.kind == ClipKind::Screen)
}

/// Whether the contextual panel still points at an element that exists.
pub(crate) fn context_is_live<S: Host>(state: &S, context: &ContextPanel) -> bool {
    let project = state.project();
    match context {
        ContextPanel::Clip(id) => project.find_clip(id).is_some(),
        ContextPanel::Zoom(id) => project
            .zooms
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|segment| &segment.id == id),
        ContextPanel::Blur(id) => project
            .blurs
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|block| &block.id == id),
        ContextPanel::CameraFocus(id) => {
            project.camera_focus.iter().any(|segment| &segment.id == id)
        }
        ContextPanel::Caption(id) => project.captions.iter().any(|caption| &caption.id == id),
        ContextPanel::Keystroke(id) => project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|chip| &chip.id == id),
    }
}

/// The body of the consolidated left options panel.
///
/// A specific element selected on the timeline or canvas wins over the rail category: the panel
/// becomes that element's contextual inspector until the user presses the back button or picks a
/// rail icon. `LeftTab::Media` is owned by the shell (the media bin has its own host trait).
pub fn options<S: Host>(state: &S, tab: LeftTab) -> El {
    let context = state
        .ui()
        .context
        .clone()
        .filter(|context| context_is_live(state, context));
    match context {
        Some(context) => context_options(state, &context),
        None => general_options(state, tab),
    }
}

fn options_scroll(body: El) -> El {
    col()
        .key("options-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
        .padding(10.0)
        .gap(8.0)
        .child(body)
}

fn context_options<S: Host>(state: &S, context: &ContextPanel) -> El {
    let p = palette();
    let project = state.project();
    let clip = state
        .selected_clip()
        .and_then(|id| project.find_clip(&id))
        .cloned();

    let header = row()
        .key("options-context-header")
        .h(34.0)
        .px(10.0)
        .gap(7.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(icon(&icons::Sliders, 13.0).color(p.steel))
        .child(ui::section_label(context.badge()))
        .child(el().grow(1.0))
        .child(
            ui::icon_button(
                &icons::ChevronLeft,
                "Back to general options",
                ui::Size::Sm,
                |s: &mut S| s.ui_mut().close_context(),
            )
            .key("options-context/back"),
        );

    // Keyed per mode: the contextual body replaces the whole general card set.
    let mut body = col()
        .key(format!("options-body/context/{}", context.key()))
        .w_full()
        .gap(8.0);

    match context {
        ContextPanel::Clip(id) => {
            let Some(clip) = project.find_clip(id).cloned() else {
                return col().key("options-context-missing").w_full().child(header);
            };
            body = body.child(clip_header(state, &clip, project));
            match clip.kind {
                ClipKind::Audio => {
                    body = body.child(sections::audio::view(state, &clip));
                }
                ClipKind::Webcam => {
                    body = body
                        .child(sections::transform::view(state, &clip))
                        .child(sections::webcam::view(state, &clip))
                        .child(sections::appearance::view(state, &clip, false));
                }
                _ => {
                    // No stray Audio/Cursor cards on a video clip: audio lives in the
                    // Audio tab (and on audio clips), cursor styling in the Cursor tab.
                    body = body
                        .child(sections::transform::view(state, &clip))
                        .child(sections::appearance::view(state, &clip, true));
                }
            }
        }
        ContextPanel::Zoom(id) => {
            if let Some(segment) = project
                .zooms
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|segment| &segment.id == id)
                .cloned()
            {
                body = body.child(sections::zoom_segment::view(state, &segment));
            }
        }
        ContextPanel::Blur(id) => {
            if let Some(block) = project
                .blurs
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|block| &block.id == id)
                .cloned()
            {
                body = body.child(sections::blur::item(state, &block));
            }
        }
        ContextPanel::CameraFocus(id) => {
            if let Some(segment) = project
                .camera_focus
                .iter()
                .find(|segment| &segment.id == id)
                .cloned()
            {
                body = body.child(sections::camera_focus_segment::view(state, &segment));
            }
        }
        ContextPanel::Caption(id) => {
            if let Some(caption) = project
                .captions
                .iter()
                .find(|caption| &caption.id == id)
                .cloned()
            {
                body = body.child(sections::captions::item(state, &caption));
            }
        }
        ContextPanel::Keystroke(id) => {
            if let Some(chip) = project
                .keystrokes
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|chip| &chip.id == id)
                .cloned()
            {
                body = body.child(sections::keys::item(
                    state,
                    &chip,
                    clip.as_ref().or_else(|| first_screen_clip(project)),
                ));
            }
        }
    }

    col()
        .key("options-context")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(header)
        .child(options_scroll(body))
}

fn general_options<S: Host>(state: &S, tab: LeftTab) -> El {
    let project = state.project();
    let clip = state
        .selected_clip()
        .and_then(|id| project.find_clip(&id))
        .cloned();
    // Keyed per tab: switching rail categories swaps whole card sets, and an unkeyed
    // body makes Rune reuse sibling identity across categories (debug warning).
    let mut body = col()
        .key(format!("options-body/{}", tab.key()))
        .w_full()
        .gap(8.0);
    match tab {
        LeftTab::Media => {}
        LeftTab::Canvas => {
            body = body
                .child(sections::project::view(state))
                .child(sections::background::view(state));
        }
        LeftTab::Effects => {
            body = body
                .child(sections::zoom::general(state))
                .child(sections::blur::general(state));
        }
        LeftTab::Cursor => body = body.child(sections::cursor::general(state)),
        LeftTab::Audio => body = body.child(sections::audio::general(state)),
        LeftTab::Text => {
            body = body
                .child(sections::captions::general(state))
                .child(sections::keys::general(
                    state,
                    clip.as_ref().or_else(|| first_screen_clip(project)),
                ));
        }
    }
    options_scroll(body)
}

fn empty_hint(title: &'static str, detail: &'static str) -> El {
    let p = palette();
    col()
        .w_full()
        .padding(14.0)
        .gap(5.0)
        .radius(8.0)
        .border(1.0, p.line_strong)
        .border_dash(4.0, 4.0)
        .child(text(title).font(TextStyle::new(12.0, 560.0)).color(p.ink))
        .child(
            text(detail)
                .font(TextStyle::new(10.5, 430.0))
                .color(p.faint),
        )
}

fn clip_header<S: Host>(_state: &S, clip: &Clip, project: &Project) -> El {
    let p = palette();
    let track = project.find_track_of_clip(&clip.id);
    let kind_glyph = match clip.kind {
        ClipKind::Screen => &icons::Monitor,
        ClipKind::Webcam => &icons::Video,
        ClipKind::Video => &icons::Film,
        ClipKind::Image => &icons::Image,
        ClipKind::Audio => &icons::Music,
    };
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            el().size(30.0, 30.0)
                .radius(6.0)
                .items_center()
                .justify_center()
                .fill(p.raised)
                .border(1.0, p.line_strong)
                .child(icon(kind_glyph, 15.0).color(p.muted)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(clip.name.clone())
                        .font(TextStyle::new(12.0, 520.0))
                        .color(p.ink)
                        .truncate(),
                )
                .child(
                    text(format!(
                        "{} · {:.2}s",
                        track.map(|track| track.name.as_str()).unwrap_or("Track"),
                        clip.duration
                    ))
                    .font(TextStyle::new(10.0, 430.0))
                    .color(p.faint)
                    .truncate(),
                ),
        )
}

/// The panel width the shell gives the consolidated options panel.
pub const DEFAULT_WIDTH: f32 = metrics::MEDIA_W;

/// A full panel at the default width, for embedding and tests.
pub fn sized<S: Host>(state: &S) -> El {
    options(state, state.ui().left_tab)
        .w(DEFAULT_WIDTH)
        .h_full()
}

/// The caption sorted by start time, used by the captions card.
pub(crate) fn sorted_captions(project: &Project) -> Vec<Caption> {
    let mut captions = project.captions.clone();
    captions.sort_by(|a, b| a.start.total_cmp(&b.start));
    captions
}

/// A right-aligned small value used in list rows.
pub(crate) fn meta(value: impl Into<String>) -> El {
    let p = palette();
    text(value.into())
        .font(TextStyle::new(9.5, 460.0).mono())
        .color(p.faint)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ezdit_model::{
        Caption, CaptionId, CaptionStyle, ClipId, Extra, Project, Store, create_demo_project,
    };
    use rune::{Cx, El, Env, Runtime};

    use super::*;

    /// A scratch host: the real store, the inspector's own UI state and a movable playhead.
    pub(super) struct TestApp {
        store: Store,
        ui: InspectorUi,
        playhead: f64,
        blur_status: BlurStatus,
    }

    impl TestApp {
        fn new(project: Project) -> Self {
            Self {
                store: Store::new(project),
                ui: InspectorUi::new(),
                playhead: 4.0,
                blur_status: BlurStatus::Ready,
            }
        }
    }

    impl Host for TestApp {
        fn project(&self) -> &Project {
            self.store.project()
        }

        fn project_arc(&self) -> Arc<Project> {
            self.store.project_arc()
        }

        fn playhead(&self) -> f64 {
            self.playhead
        }

        fn selected_clip(&self) -> Option<ClipId> {
            self.store.selected_clip().cloned()
        }

        fn ui(&self) -> &InspectorUi {
            &self.ui
        }

        fn ui_mut(&mut self) -> &mut InspectorUi {
            &mut self.ui
        }

        fn commit(&mut self, label: &'static str, next: Arc<Project>) {
            if Arc::ptr_eq(&self.store.project_arc(), &next) {
                return;
            }
            self.store.execute(
                label,
                Box::new(move |project| {
                    *project = (*next).clone();
                    true
                }),
            );
        }

        fn begin_gesture(&mut self, label: &'static str) {
            self.store.begin_transaction(label);
        }

        fn end_gesture(&mut self) {
            self.store.commit_transaction();
        }

        fn background_blur_status(&self, _clip: &Clip) -> BlurStatus {
            self.blur_status.clone()
        }
    }

    /// The old card groups, kept so the tests read the same.
    #[derive(Clone, Copy, Debug)]
    enum ClipGroup {
        Transform,
        Look,
        Camera,
        Keys,
        Audio,
    }

    /// The old project groups, kept so the tests read the same.
    #[derive(Clone, Copy, Debug)]
    enum ProjectGroup {
        Canvas,
        Look,
        Captions,
        Keys,
        Effects,
    }

    fn test_view(state: &TestApp, _cx: &mut Cx<TestApp>) -> El {
        options(state, state.ui.left_tab)
    }

    pub(super) fn runtime(app: TestApp) -> Runtime<TestApp> {
        let mut rt = Runtime::new(app, test_view, (DEFAULT_WIDTH, 1600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn select_clip(rt: &mut Runtime<TestApp>, id: &str, _group: ClipGroup) {
        let id = ClipId::from(id);
        rt.update(|app, _| {
            app.store.select_clip(Some(id.clone()));
            app.ui.open_context(ContextPanel::Clip(id));
        });
        rt.frame(0.02);
    }

    fn show_project_group(rt: &mut Runtime<TestApp>, group: ProjectGroup) {
        rt.update(|app, _| {
            app.store.select_clip(None);
            app.ui.close_context();
            app.ui.left_tab = match group {
                ProjectGroup::Canvas | ProjectGroup::Look => LeftTab::Canvas,
                ProjectGroup::Captions | ProjectGroup::Keys => LeftTab::Text,
                ProjectGroup::Effects => LeftTab::Effects,
            };
        });
        rt.frame(0.02);
    }

    fn rect(rt: &Runtime<TestApp>, key: &str) -> Option<[f32; 4]> {
        rt.presented(key).map(|(rect, _)| rect)
    }

    fn tap(rt: &mut Runtime<TestApp>, key: &str) {
        let rect = rect(rt, key).unwrap_or([f32::NAN; 4]);
        assert!(rect[2] > 0.0, "{key} is not laid out");
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        rt.pointer_down(x, y);
        rt.frame(0.03);
        rt.pointer_up(x, y);
        rt.frame(0.06);
    }

    fn drag(rt: &mut Runtime<TestApp>, key: &str, dx: f32) {
        let rect = rect(rt, key).unwrap_or([f32::NAN; 4]);
        assert!(rect[2] > 0.0, "{key} is not laid out");
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        rt.pointer_down(x, y);
        rt.frame(0.03);
        for step in 1..=3 {
            rt.pointer_move(x + dx * step as f32 / 3.0, y);
            rt.frame(0.03 + 0.01 * step as f64);
        }
        rt.pointer_up(x + dx, y);
        rt.frame(0.08);
    }

    pub(super) fn screen() -> TestApp {
        TestApp::new(create_demo_project())
    }

    #[test]
    fn transform_drag_is_one_undo_entry() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-screen", ClipGroup::Transform);
        // Position/size numerals are gone (the preview resizer owns them); opacity
        // and rotation remain on the card.
        for gone in [
            "transform/x",
            "transform/y",
            "transform/width",
            "transform/height",
            "transform/scale",
        ] {
            assert!(rt.find(gone).is_none(), "{gone} must be gone");
        }
        drag(&mut rt, "transform/opacity", -40.0);
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip");
        assert!(clip.transform.opacity < 1.0, "opacity moved with the drag");
        assert_eq!(rt.state.store.history_len(), 1, "one gesture, one entry");
        assert!(rt.state.store.undo());
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip");
        assert!(
            (clip.transform.opacity - 1.0).abs() < 1e-9,
            "undo restores opacity"
        );
    }

    #[test]
    fn appearance_radius_drag_is_one_entry() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-screen", ClipGroup::Look);
        drag(&mut rt, "appearance/radius", 30.0);
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip");
        assert!(clip.transform.radius > 0.0);
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn webcam_shape_choice_is_one_entry() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-webcam", ClipGroup::Look);
        tap(&mut rt, "webcam/shape/2");
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-webcam"))
            .expect("webcam clip");
        assert_eq!(
            clip.mask.as_ref().map(|mask| mask.shape),
            Some(ezdit_model::MaskShape::Square)
        );
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn webcam_card_offers_model_download_when_blur_model_is_missing() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-webcam", ClipGroup::Look);
        // Ready: no status row, no download affordance.
        assert!(rt.find("webcam/blur/download").is_none());

        rt.update(|app, _| {
            app.blur_status = BlurStatus::MissingModel;
        });
        rt.frame(0.04);
        assert!(
            rt.find("webcam/blur/download").is_some(),
            "missing matte model must offer a one-click download in the panel"
        );

        rt.update(|app, _| {
            app.blur_status = BlurStatus::Downloading(0.5);
        });
        rt.frame(0.06);
        assert!(rt.find("webcam/blur/download-cancel").is_some());
        assert!(rt.find("webcam/blur/download").is_none());

        rt.update(|app, _| {
            app.blur_status = BlurStatus::Failed("model file is corrupt".to_owned());
        });
        rt.frame(0.08);
        assert!(
            rt.find("webcam/blur/retry").is_some(),
            "a failed matte must surface its reason with a retry"
        );
    }

    #[test]
    fn cursor_blur_drag_is_one_entry() {
        let mut rt = runtime(screen());
        // Cursor styling lives in the Cursor tab now, not on the video clip panel.
        rt.update(|app, _| {
            app.store.select_clip(Some(ClipId::from("clip-screen")));
            app.ui.close_context();
            app.ui.left_tab = LeftTab::Cursor;
        });
        rt.frame(0.02);
        drag(&mut rt, "cursor/motion-blur", 30.0);
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip");
        assert!(clip.effects.motion_blur > 0.0);
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn general_tabs_do_not_list_individual_items() {
        let mut rt = runtime(screen());
        show_project_group(&mut rt, ProjectGroup::Effects);
        assert!(rt.find("section/zoom").is_some(), "zoom defaults render");
        assert!(rt.find("section/blur").is_some(), "blur defaults render");
        assert!(
            rt.find("zoom/segment/zoom-1").is_none(),
            "individual zoom segments stay out of the general tab"
        );

        show_project_group(&mut rt, ProjectGroup::Captions);
        assert!(rt.find("section/captions").is_some());
        assert!(rt.find("section/keys").is_some());
        assert!(
            rt.find("caption/cap-1").is_none(),
            "individual captions stay out of the general tab"
        );

        show_project_group(&mut rt, ProjectGroup::Canvas);
        assert!(rt.find("section/canvas").is_some(), "canvas card renders");
        assert!(
            rt.find("section/background").is_some(),
            "background card renders"
        );

        select_clip(&mut rt, "clip-screen", ClipGroup::Transform);
        assert!(rt.find("section/transform").is_some());
        assert!(
            rt.find("section/cursor").is_none(),
            "no stray Cursor card on a video clip"
        );
        assert!(
            rt.find("section/audio").is_none(),
            "no stray Audio card on a video clip"
        );
    }

    #[test]
    fn context_back_button_returns_to_the_general_tab() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-screen", ClipGroup::Transform);
        assert!(rt.find("options-context/back").is_some());
        assert!(rt.find("options-body/context/clip-clip-screen").is_some());
        tap(&mut rt, "options-context/back");
        assert!(
            rt.state.ui.context.is_none(),
            "the back button closes the contextual panel"
        );
        assert!(rt.find("options-body/canvas").is_some() || rt.state.ui.left_tab == LeftTab::Media);
    }

    #[test]
    fn numeric_fade_controls_are_gone_from_every_card() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-screen", ClipGroup::Look);
        for key in ["fades/in", "fades/out"] {
            assert!(rt.find(key).is_none(), "{key} must be gone");
        }
        select_clip(&mut rt, "clip-mic", ClipGroup::Audio);
        for key in ["audio/fade-in", "audio/fade-out"] {
            assert!(rt.find(key).is_none(), "{key} must be gone");
        }

        let block = pure::create_blur_block(2.0);
        let id = block.id.clone();
        rt.update(|app, _| {
            app.store.execute(
                "Add blur",
                Box::new(move |project| {
                    project.blurs = Some(vec![block]);
                    true
                }),
            );
            app.ui.selected_blur = Some(id.clone());
            app.ui.open_context(ContextPanel::Blur(id));
        });
        rt.frame(0.02);
        assert!(rt.find("blur/fade").is_none(), "blur fade is gone");
    }

    #[test]
    fn selecting_zoom_shows_only_zoom_segment_card() {
        let mut project = create_demo_project();
        let segment = pure::create_zoom_segment(2.0, 2.0, 1.5);
        let id = segment.id.clone();
        project.zooms = Some(vec![segment]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_zoom = Some(id.clone());
            app.ui.open_context(ContextPanel::Zoom(id));
        });
        rt.frame(0.02);

        assert!(rt.find("section/zoom-segment").is_some());
        for other in [
            "section/blur",
            "section/captions",
            "section/keys",
            "section/canvas",
            "section/background",
        ] {
            assert!(rt.find(other).is_none(), "must not render {other}");
        }
    }

    #[test]
    fn selecting_blur_shows_only_blur_card() {
        let mut project = create_demo_project();
        let block = pure::create_blur_block(2.0);
        let id = block.id.clone();
        project.blurs = Some(vec![block]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_blur = Some(id.clone());
            app.ui.open_context(ContextPanel::Blur(id));
        });
        rt.frame(0.02);

        assert!(rt.find("section/blur").is_some());
        for other in [
            "section/zoom-segment",
            "section/captions",
            "section/keys",
            "section/canvas",
            "section/background",
        ] {
            assert!(rt.find(other).is_none(), "must not render {other}");
        }
    }

    #[test]
    fn selecting_caption_shows_only_captions_card() {
        let mut project = create_demo_project();
        let caption = pure::create_caption(2.0);
        let id = caption.id.clone();
        project.captions.push(caption);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_caption = Some(id.clone());
            app.ui.open_context(ContextPanel::Caption(id));
        });
        rt.frame(0.02);

        assert!(rt.find("section/captions").is_some());
        for other in [
            "section/zoom-segment",
            "section/blur",
            "section/keys",
            "section/canvas",
            "section/background",
        ] {
            assert!(rt.find(other).is_none(), "must not render {other}");
        }
    }

    #[test]
    fn selecting_keystroke_shows_only_keys_card() {
        let mut project = create_demo_project();
        let chip = pure::create_keystroke(2.0);
        let id = chip.id.clone();
        project.keystrokes = Some(vec![chip]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_keystroke = Some(id.clone());
            app.ui.open_context(ContextPanel::Keystroke(id));
        });
        rt.frame(0.02);

        assert!(rt.find("section/keys").is_some());
        for other in [
            "section/zoom-segment",
            "section/blur",
            "section/captions",
            "section/canvas",
            "section/background",
        ] {
            assert!(rt.find(other).is_none(), "must not render {other}");
        }
    }

    #[test]
    fn selecting_sfx_clip_shows_audio_options() {
        let mut project = create_demo_project();
        let sfx_clip_id = ClipId::from("sfx-click-1");
        project.tracks.push(ezdit_model::Track {
            id: ezdit_model::TrackId::from("track-sfx"),
            kind: ezdit_model::TrackKind::Audio,
            name: "SFX".to_owned(),
            muted: false,
            locked: false,
            clips: vec![ezdit_model::Clip {
                id: sfx_clip_id.clone(),
                media_id: Some(ezdit_model::AssetId::from("sfx-click")),
                kind: ClipKind::Audio,
                name: "Click".to_owned(),
                start: 1.0,
                duration: 0.07,
                source_in: 0.0,
                volume: 1.0,
                muted: false,
                fade_in: 0.005,
                fade_out: 0.005,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                transform: ezdit_model::Transform::default(),
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                effects: ezdit_model::ClipEffects::default(),
                keyframes: ezdit_model::ClipKeyframes::default(),
                extra: Extra::new(),
            }],
            extra: Extra::new(),
        });
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.store.select_clip(Some(sfx_clip_id.clone()));
            app.ui.open_context(ContextPanel::Clip(sfx_clip_id));
        });
        rt.frame(0.02);

        assert!(rt.find("section/audio").is_some(), "SFX clip shows audio");
        assert!(rt.find("audio/volume").is_some());
        assert!(rt.find("section/transform").is_none());
        assert!(rt.find("section/keys").is_none());
    }

    #[test]
    fn webcam_card_has_no_border_or_shape_transitions_and_adds_camera_fullscreen() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-webcam", ClipGroup::Look);
        for gone in ["webcam/border", "webcam/border-color", "webcam/transition"] {
            assert!(
                rt.find(gone).is_none(),
                "{gone} must be gone from the webcam card"
            );
        }
        assert!(
            rt.find("action/Camera Fullscreen").is_some(),
            "the prominent Camera Fullscreen action renders"
        );
        assert!(
            rt.find("webcam/shadow").is_some(),
            "the shadow slider stays"
        );
        assert!(
            rt.find("webcam/blur-strength").is_some(),
            "background blur controls stay"
        );

        tap(&mut rt, "action/Camera Fullscreen");
        let segments = rt.state.store.project().camera_focus.clone();
        assert_eq!(segments.len(), 1, "one segment added at the playhead");
        assert!(
            (segments[0].start - 4.0).abs() < 1e-9,
            "starts at the playhead"
        );
        assert!(
            (segments[0].end - segments[0].start - 3.0).abs() < 1e-9,
            "3.0s long"
        );
        assert_eq!(segments[0].transition_in, 0.45);
        assert_eq!(segments[0].transition_out, 0.45);
        assert_eq!(rt.state.store.history_len(), 1, "one undo entry");
        assert!(
            rt.find("section/camera-focus-segment").is_some(),
            "adding selects the segment and opens its contextual card"
        );
        assert!(rt.find("camera-focus/start").is_some());
        assert!(rt.find("camera-focus/end").is_some());
        assert!(rt.find("camera-focus/transition").is_some());
    }

    #[test]
    fn webcam_camera_focus_list_row_opens_the_segment_card() {
        let mut project = create_demo_project();
        let segment = pure::create_camera_focus_segment(2.0);
        let id = segment.id.clone();
        project.camera_focus = vec![segment];
        let mut rt = runtime(TestApp::new(project));
        select_clip(&mut rt, "clip-webcam", ClipGroup::Look);
        tap(&mut rt, &format!("webcam/camera-focus/{id}"));
        assert_eq!(rt.state.ui.selected_camera_focus.as_ref(), Some(&id));
        assert!(rt.find("section/camera-focus-segment").is_some());
    }

    #[test]
    fn camera_focus_transition_edit_and_delete_are_undoable() {
        let mut project = create_demo_project();
        let segment = pure::create_camera_focus_segment(2.0);
        let id = segment.id.clone();
        project.camera_focus = vec![segment];
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_camera_focus = Some(id.clone());
            app.ui.open_context(ContextPanel::CameraFocus(id));
        });
        rt.frame(0.02);
        assert!(rt.find("camera-focus/transition").is_some());

        drag(&mut rt, "camera-focus/transition", -60.0);
        let segments = rt.state.store.project().camera_focus.clone();
        assert!(
            segments[0].transition_in < 0.45,
            "transition shortened: {}",
            segments[0].transition_in
        );
        assert_eq!(segments[0].transition_out, segments[0].transition_in);
        assert_eq!(rt.state.store.history_len(), 1, "one gesture, one entry");

        tap(&mut rt, "action/Delete camera fullscreen");
        assert!(rt.state.store.project().camera_focus.is_empty());
        assert_eq!(rt.state.store.history_len(), 2);
    }

    #[test]
    fn zoom_segment_edit_and_delete_are_undoable() {
        let mut project = create_demo_project();
        let segment = pure::create_zoom_segment(4.0, 2.0, 1.25);
        let id = segment.id.clone();
        project.zooms = Some(vec![segment]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_zoom = Some(id.clone());
            app.ui.open_context(ContextPanel::Zoom(id));
        });
        rt.frame(0.02);
        assert!(
            rt.find("zoom-segment/scale").is_some(),
            "the selected segment opens its editor"
        );
        drag(&mut rt, "zoom-segment/lead-in", 16.0);
        let segments = rt.state.store.project().zooms.clone().unwrap_or_default();
        assert!(
            (segments[0].ramp_in.unwrap_or(1.0) - 1.0).abs() > 1e-6,
            "lead-in ramp edited"
        );
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn caption_add_edit_and_delete_are_undoable() {
        let mut project = create_demo_project();
        let caption = pure::create_caption(4.0);
        let id = caption.id.clone();
        project.captions.push(caption);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_caption = Some(id);
            app.ui.left_tab = LeftTab::Text;
            app.ui.close_context();
        });
        rt.frame(0.02);

        tap(&mut rt, "action/Add caption");
        assert_eq!(rt.state.store.project().captions.len(), 2);
        assert_eq!(rt.state.store.history_len(), 1);

        rt.update(|app, _| {
            let id = app.ui.selected_caption.clone().expect("the new caption");
            app.ui.open_context(ContextPanel::Caption(id));
            app.ui.caption_edit = TextEdit::new("Edited caption");
            app.ui.caption_edit_id = app.ui.selected_caption.clone();
        });
        rt.frame(0.02);
        tap(&mut rt, "captions/apply");
        assert_eq!(rt.state.store.project().captions[1].text, "Edited caption");
        assert_eq!(rt.state.store.history_len(), 2);

        tap(&mut rt, "action/Delete caption");
        assert_eq!(rt.state.store.project().captions.len(), 1);
        assert_eq!(rt.state.store.history_len(), 3);
    }

    #[test]
    fn keystroke_add_and_edit_are_undoable() {
        let mut project = create_demo_project();
        let chip = pure::create_keystroke(2.0);
        let id = chip.id.clone();
        project.keystrokes = Some(vec![chip]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_keystroke = Some(id);
            app.ui.left_tab = LeftTab::Text;
            app.ui.close_context();
        });
        rt.frame(0.02);

        tap(&mut rt, "action/Add block at playhead");
        let blocks = rt
            .state
            .store
            .project()
            .keystrokes
            .clone()
            .unwrap_or_default();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].text, "Enter");
        assert_eq!(rt.state.store.history_len(), 1);

        rt.update(|app, _| {
            let id = app.ui.selected_keystroke.clone().expect("the new chip");
            app.ui.open_context(ContextPanel::Keystroke(id));
            app.ui.keystroke_edit = TextEdit::new("Cmd + K");
            app.ui.keystroke_edit_id = app.ui.selected_keystroke.clone();
        });
        rt.frame(0.02);
        tap(&mut rt, "keys/apply");
        let blocks = rt
            .state
            .store
            .project()
            .keystrokes
            .clone()
            .unwrap_or_default();
        assert_eq!(blocks[1].text, "Cmd + K");
        assert_eq!(blocks[1].keys, vec!["Cmd", "K"]);
        assert_eq!(rt.state.store.history_len(), 2);
    }

    #[test]
    fn caption_font_choice_is_one_entry() {
        let mut project = create_demo_project();
        let id = CaptionId::from("cap-1");
        project.captions.push(Caption {
            id: id.clone(),
            start: 1.0,
            end: 2.5,
            text: "Hello world".to_owned(),
            words: Vec::new(),
            style: None,
            extra: Extra::new(),
        });
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_caption = Some(id.clone());
            app.ui.open_context(ContextPanel::Caption(id));
        });
        rt.frame(0.02);
        tap(&mut rt, "captions/font/1");
        let caption = &rt.state.store.project().captions[0];
        assert_eq!(
            caption.style.as_ref().map(|style| style.font),
            Some(ezdit_model::CaptionFont::Serif)
        );
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn caption_general_style_applies_to_all_captions_and_the_default() {
        let mut project = create_demo_project();
        project.captions = vec![pure::create_caption(1.0), pure::create_caption(3.0)];
        // The second caption carries a stale per-caption override: a global
        // edit must overwrite it, not leave it behind.
        project.captions[1].style = Some(CaptionStyle {
            size: 99.0,
            ..CaptionStyle::default()
        });
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.left_tab = LeftTab::Text;
            app.ui.close_context();
        });
        rt.frame(0.02);
        assert!(
            rt.find("captions/margin").is_some(),
            "the general card exposes space-from-border"
        );

        tap(&mut rt, "captions/font/1");
        let project = rt.state.store.project();
        assert!(
            project
                .captions
                .iter()
                .all(|caption| caption.style.as_ref().map(|s| s.font)
                    == Some(ezdit_model::CaptionFont::Serif)),
            "every caption took the global font"
        );
        assert_eq!(
            project.caption_style().map(|style| style.font),
            Some(ezdit_model::CaptionFont::Serif),
            "the project default follows"
        );
        assert_eq!(rt.state.store.history_len(), 1, "one undo entry");

        tap(&mut rt, "captions/preset/saas-card");
        let project = rt.state.store.project();
        assert!(
            project.captions.iter().all(|caption| caption
                .style
                .as_ref()
                .and_then(|style| style.background_color.as_deref())
                == Some("#0f172a")),
            "every caption took the global preset"
        );
        assert_eq!(rt.state.store.history_len(), 2);

        // A caption added now inherits the global default look.
        tap(&mut rt, "action/Add caption");
        let project = rt.state.store.project();
        let added = project.captions.last().expect("caption added");
        assert_eq!(
            added
                .style
                .as_ref()
                .and_then(|s| s.background_color.as_deref()),
            Some("#0f172a"),
            "new captions inherit the project default"
        );
    }

    #[test]
    fn keystroke_margin_slider_updates_overlay_style() {
        let mut project = create_demo_project();
        let chip = pure::create_keystroke(2.0);
        project.keystrokes = Some(vec![chip]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.left_tab = LeftTab::Text;
            app.ui.close_context();
        });
        rt.frame(0.02);
        assert!(
            rt.find("keys/margin").is_some(),
            "keys margin slider renders"
        );
        drag(&mut rt, "keys/margin", 40.0);
        let style = rt
            .state
            .store
            .project()
            .keystroke_style
            .clone()
            .expect("overlay style stored");
        let margin = style.margin.expect("margin written");
        assert!(
            margin > 32.0 && margin <= 200.0,
            "drag raised the margin from its 32px default, got {margin}"
        );
        assert_eq!(rt.state.store.history_len(), 1, "one gesture, one entry");
    }

    #[test]
    fn caption_retime_drag_is_one_entry() {
        let mut project = create_demo_project();
        let id = CaptionId::from("cap-1");
        project.captions.push(Caption {
            id: id.clone(),
            start: 1.0,
            end: 2.5,
            text: "Hello world".to_owned(),
            words: Vec::new(),
            style: Some(CaptionStyle::default()),
            extra: Extra::new(),
        });
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_caption = Some(id.clone());
            app.ui.open_context(ContextPanel::Caption(id));
        });
        rt.frame(0.02);
        drag(&mut rt, "captions/end", 20.0);
        let caption = &rt.state.store.project().captions[0];
        assert!(caption.end > 2.5);
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn keys_overlay_toggle_is_one_entry() {
        let mut project = create_demo_project();
        let chip = pure::create_keystroke(2.0);
        let id = chip.id.clone();
        project.keystrokes = Some(vec![chip]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_keystroke = Some(id);
            app.ui.left_tab = LeftTab::Text;
            app.ui.close_context();
        });
        rt.frame(0.02);
        tap(&mut rt, "toggle/Keystroke overlay");
        let style = rt
            .state
            .store
            .project()
            .keystroke_style
            .clone()
            .unwrap_or_default();
        assert!(
            style.enabled,
            "the overlay was off by default and the toggle switches it on"
        );
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn caption_grid_pick_moves_all_captions_and_clears_overrides() {
        let placement = ezdit_model::TextPlacement {
            x: 0.2,
            y: 0.2,
            scale: 1.5,
        };
        let mut project = create_demo_project();
        let mut first = pure::create_caption(1.0);
        first.style = Some(CaptionStyle {
            position: ezdit_model::CaptionPosition::Top,
            ..CaptionStyle::default()
        });
        first = first.with_placement(Some(placement));
        let second = pure::create_caption(3.0);
        project.captions = vec![first, second];
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.left_tab = LeftTab::Text;
            app.ui.close_context();
        });
        rt.frame(0.02);
        for index in 0..9 {
            assert!(
                rt.find(&format!("captions/anchor/{index}")).is_some(),
                "captions/anchor/{index} is on the grid"
            );
        }

        tap(&mut rt, "captions/anchor/0");
        let captions = &rt.state.store.project().captions;
        assert!(
            captions
                .iter()
                .all(|caption| caption.style.as_ref().map(|style| style.position)
                    == Some(ezdit_model::CaptionPosition::TopLeft)),
            "every caption moved to top-left"
        );
        assert!(
            captions.iter().all(|caption| caption.placement().is_none()),
            "the drag override is cleared by the global pick"
        );
        assert_eq!(rt.state.store.history_len(), 1, "one undo entry");
        assert!(rt.state.store.undo());
        assert_eq!(
            rt.state.store.project().captions[0].placement(),
            Some(placement),
            "undo restores the override"
        );
    }

    #[test]
    fn keystroke_grid_pick_moves_all_chips_and_clears_overrides() {
        let placement = ezdit_model::TextPlacement {
            x: 0.8,
            y: 0.8,
            scale: 2.0,
        };
        let mut project = create_demo_project();
        let first = pure::create_keystroke(1.0).with_placement(Some(placement));
        let second = pure::create_keystroke(2.0);
        project.keystrokes = Some(vec![first, second]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.left_tab = LeftTab::Text;
            app.ui.close_context();
        });
        rt.frame(0.02);
        for index in 0..9 {
            assert!(
                rt.find(&format!("keys/anchor/{index}")).is_some(),
                "keys/anchor/{index} is on the grid"
            );
        }

        tap(&mut rt, "keys/anchor/4");
        let project = rt.state.store.project();
        assert_eq!(
            project.keystroke_style.as_ref().map(|style| style.position),
            Some(ezdit_model::KeystrokePosition::MiddleCenter),
            "the global pick centres every chip"
        );
        assert!(
            project
                .keystrokes
                .as_deref()
                .unwrap_or_default()
                .iter()
                .all(|chip| chip.placement().is_none()),
            "per-chip overrides are cleared"
        );
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn blur_add_and_geometry_are_undoable() {
        let mut project = create_demo_project();
        let block = pure::create_blur_block(1.0);
        let id = block.id.clone();
        project.blurs = Some(vec![block]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_blur = Some(id);
            app.ui.left_tab = LeftTab::Effects;
            app.ui.close_context();
        });
        rt.frame(0.02);

        tap(&mut rt, "action/Add block at playhead");
        let blocks = rt.state.store.project().blurs.clone().unwrap_or_default();
        assert_eq!(blocks.len(), 2, "blur block added");
        assert!((blocks[1].start - 4.0).abs() < 1e-9);
        assert_eq!(rt.state.store.history_len(), 1);
        assert!(
            rt.find("blur/x").is_none()
                && rt.find("blur/y").is_none()
                && rt.find("blur/width").is_none()
                && rt.find("blur/height").is_none(),
            "position and size scrubbers are removed from the inspector"
        );
        drag(&mut rt, "blur/rotation", 20.0);
        let blocks = rt.state.store.project().blurs.clone().unwrap_or_default();
        assert!(blocks[1].rotation != 0.0, "the rotation changed");
        assert_eq!(rt.state.store.history_len(), 2);
    }

    #[test]
    fn background_rgb_sliders_edit_hex_and_clear_legacy_preset() {
        let mut project = create_demo_project();
        project.background.from = "#102030".to_owned();
        project.background.to = "#405060".to_owned();
        project.background.preset = Some(ezdit_model::GradientPreset::Aurora);
        let mut rt = runtime(TestApp::new(project));
        show_project_group(&mut rt, ProjectGroup::Look);

        // Gradient presets, the motion picker and the swatch row are gone;
        // start/end colours are RGB sliders (0-255 per channel) instead.
        for gone in [
            "background/preset/Sage",
            "background/motion",
            "background/from/#151513",
            "background/to/#f2efe9",
        ] {
            assert!(rt.find(gone).is_none(), "{gone} must be gone");
        }
        for present in [
            "background/from/r",
            "background/from/g",
            "background/from/b",
            "background/to/r",
            "background/to/g",
            "background/to/b",
        ] {
            assert!(rt.find(present).is_some(), "{present} slider is present");
        }

        // Scrubbing Start R by +40pt adds 10 (dx/4, step 1): #10 -> #1a.
        drag(&mut rt, "background/from/r", 40.0);
        let background = &rt.state.store.project().background;
        assert_eq!(background.from.to_lowercase(), "#1a2030");
        assert_eq!(
            background.preset, None,
            "editing an RGB channel clears the legacy preset"
        );
        assert_eq!(rt.state.store.history_len(), 1, "one drag, one entry");
    }

    #[test]
    fn background_rgb_sliders_fit_inside_the_card() {
        let mut rt = runtime(screen());
        show_project_group(&mut rt, ProjectGroup::Look);
        let first = rect(&rt, "background/from/r").expect("start R slider");
        let last = rect(&rt, "background/to/b").expect("end B slider");
        assert!(
            first[0] >= 0.0 && last[0] + last[2] <= DEFAULT_WIDTH,
            "RGB sliders stay inside the card ({first:?} … {last:?})"
        );
        assert!(
            last[1] >= first[1] + first[3] - 0.5,
            "the end-colour sliders sit below the start-colour ones"
        );
    }

    #[test]
    fn audio_mute_and_volume_bind_to_the_document() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-mic", ClipGroup::Audio);
        tap(&mut rt, "toggle/Mute clip");
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-mic"))
            .expect("narration clip");
        assert!(clip.muted, "mute is written");
        assert_eq!(rt.state.store.history_len(), 1);
        assert!(
            rt.find("audio/volume").is_some(),
            "the volume slider is visible"
        );
    }

    #[test]
    fn canvas_card_lists_project_stats() {
        let mut rt = runtime(screen());
        rt.update(|app, _| app.ui.left_tab = LeftTab::Canvas);
        rt.frame(0.02);
        assert!(rt.find("section/canvas").is_some(), "canvas card renders");
        let scope = rt.state.store.project().canvas;
        assert_eq!(scope.width, 1920);
    }

    #[test]
    fn inspector_png_is_not_blank() {
        use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};

        let gpu = Gpu::headless();
        let (w, h) = (DEFAULT_WIDTH as u32, 900u32);
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-webcam", ClipGroup::Look);
        for step in 1..=20 {
            rt.frame(0.1 + step as f64 * 0.1);
        }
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
        assert!(
            distinct.len() > 24,
            "the inspector draws cards and controls, not one fill"
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("snapshot.png");
        write_png(&path, w, h, &rgba).expect("png");
        let size = std::fs::metadata(&path).expect("png exists").len();
        assert!(size > 8192, "snapshot is a real image ({size} bytes)");
    }
}
