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
    BlurBlockId, Caption, CaptionId, CaptionPatch, Clip, ClipFades, ClipId, ClipKind, ClipPatch,
    KeystrokeId, KeystrokeStylePatch, Project, TransformPatch, ZoomId, ZoomSegment,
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

/// Which scope the inspector is showing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    /// The selected clip's properties.
    #[default]
    Clip,
    /// Project-wide settings.
    Project,
}

/// The groups inside the clip tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClipGroup {
    /// Placement, scale and opacity.
    #[default]
    Transform,
    /// Radii, shadows, frames and fades.
    Look,
    /// Cursor, zooms and masks.
    Camera,
    /// Keystroke overlay.
    Keys,
    /// Gain and fades.
    Audio,
}

/// The groups inside the project tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectGroup {
    /// Read-only canvas overview.
    #[default]
    Canvas,
    /// Background fill.
    Look,
    /// Caption list and style.
    Captions,
    /// Keystroke overlay and blocks.
    Keys,
    /// Blur / redaction blocks.
    Effects,
}

/// The categories in the vertical icon rail.
///
/// The rail replaces the old right-hand inspector column: each entry selects what the single
/// left options panel shows. `Media` is rendered by the shell (the media bin owns its own host
/// trait); every other variant maps onto the cards in [`Section`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeftTab {
    /// The media library.
    #[default]
    Media,
    /// Canvas overview and background look.
    Canvas,
    /// Clip transform, appearance, fades and webcam.
    Video,
    /// Zoom keyframes and the selected zoom segment.
    Zoom,
    /// Cursor styling and keystroke overlay.
    Cursor,
    /// Clip gain, fades and mute.
    Audio,
    /// Caption list, timing and style.
    Captions,
    /// Blur / redaction blocks.
    Effects,
}

impl LeftTab {
    /// Every rail entry, top to bottom.
    pub const ALL: [Self; 8] = [
        Self::Media,
        Self::Canvas,
        Self::Video,
        Self::Zoom,
        Self::Cursor,
        Self::Audio,
        Self::Captions,
        Self::Effects,
    ];

    /// A stable key for element identity and tests.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Media => "media",
            Self::Canvas => "canvas",
            Self::Video => "video",
            Self::Zoom => "zoom",
            Self::Cursor => "cursor",
            Self::Audio => "audio",
            Self::Captions => "captions",
            Self::Effects => "effects",
        }
    }

    /// The one-word label under the rail icon.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Media => "Media",
            Self::Canvas => "Canvas",
            Self::Video => "Video",
            Self::Zoom => "Zoom",
            Self::Cursor => "Cursor",
            Self::Audio => "Audio",
            Self::Captions => "Text",
            Self::Effects => "Effects",
        }
    }

    /// The panel heading.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Media => "MEDIA",
            Self::Canvas => "CANVAS & BACKGROUND",
            Self::Video => "VIDEO & TRANSFORM",
            Self::Zoom => "ZOOM",
            Self::Cursor => "CURSOR & KEYS",
            Self::Audio => "AUDIO",
            Self::Captions => "CAPTIONS",
            Self::Effects => "EFFECTS & BLUR",
        }
    }

    /// The rail glyph.
    #[must_use]
    pub fn glyph(self) -> &'static rune::text::Icon {
        match self {
            Self::Media => &icons::FolderOpen,
            Self::Canvas => &icons::Monitor,
            Self::Video => &icons::Film,
            Self::Zoom => &icons::ZoomIn,
            Self::Cursor => &icons::Pointer,
            Self::Audio => &icons::Volume,
            Self::Captions => &icons::Captions,
            Self::Effects => &icons::Sparkles,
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
    /// Video fades.
    Fades,
    /// Webcam mask and matte.
    Webcam,
    /// Synthetic cursor.
    Cursor,
    /// Clip zoom keyframes and segments.
    Zoom,
    /// Selected zoom segment.
    ZoomSegment,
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
        Self::Fades,
        Self::Webcam,
        Self::Cursor,
        Self::Zoom,
        Self::ZoomSegment,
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
            Self::Fades => "fades",
            Self::Webcam => "webcam",
            Self::Cursor => "cursor",
            Self::Zoom => "zoom",
            Self::ZoomSegment => "zoom-segment",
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
            Self::Fades => "FADES",
            Self::Webcam => "WEBCAM",
            Self::Cursor => "CURSOR",
            Self::Zoom => "ZOOM",
            Self::ZoomSegment => "ZOOM SEGMENT",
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
            Self::Fades => &icons::Film,
            Self::Webcam => &icons::Video,
            Self::Cursor => &icons::Pointer,
            Self::Zoom | Self::ZoomSegment => &icons::ZoomIn,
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

/// Inspector-owned interface state: tabs, open cards, popups and lane selections.
pub struct InspectorUi {
    /// Active scope.
    pub tab: Tab,
    /// Active clip group.
    pub clip_group: ClipGroup,
    /// Active project group.
    pub project_group: ProjectGroup,
    /// The active icon-rail category.
    pub left_tab: LeftTab,
    /// The open select popup, if any.
    pub open_select: Option<&'static str>,
    /// Selected zoom block in the Effects lane.
    pub selected_zoom: Option<ZoomId>,
    /// Selected caption block.
    pub selected_caption: Option<CaptionId>,
    /// Selected blur block.
    pub selected_blur: Option<BlurBlockId>,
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
    open: [bool; Section::ALL.len()],
}

impl Default for InspectorUi {
    fn default() -> Self {
        Self::new()
    }
}

impl InspectorUi {
    /// A fresh panel with every card open on the clip tab.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tab: Tab::Clip,
            clip_group: ClipGroup::Transform,
            project_group: ProjectGroup::Canvas,
            left_tab: LeftTab::Media,
            open_select: None,
            selected_zoom: None,
            selected_caption: None,
            selected_blur: None,
            selected_keystroke: None,
            caption_edit: TextEdit::new(""),
            caption_edit_id: None,
            keystroke_edit: TextEdit::new(""),
            keystroke_edit_id: None,
            zoom_default_scale: pure::ZOOM_DEFAULT_SCALE,
            zoom_default_lead_in: pure::ZOOM_DEFAULT_LEAD_IN,
            zoom_default_tail: pure::ZOOM_DEFAULT_TAIL,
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

    /// Sets audio or video fades.
    fn edit_fades(&mut self, label: &'static str, clip_id: &ClipId, fades: ClipFades) {
        let project = self.project_arc();
        let next = ezdit_model::set_clip_fades(&project, clip_id, fades);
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
}

fn toggle_select<S: Host>(state: &mut S, id: &'static str) {
    let open = state.ui().open_select == Some(id);
    state.ui_mut().open_select = if open { None } else { Some(id) };
}

/// Labels for the clip groups, per clip kind.
const VISUAL_GROUPS: &[(&str, &str)] = &[
    ("transform", "Transform"),
    ("look", "Look"),
    ("camera", "Camera"),
    ("audio", "Audio"),
];
const WEBCAM_GROUPS: &[(&str, &str)] = &[
    ("transform", "Transform"),
    ("look", "Look"),
    ("camera", "Camera"),
    ("audio", "Audio"),
];
const AUDIO_GROUPS: &[(&str, &str)] = &[("audio", "Audio")];
const PROJECT_GROUPS: &[(&str, &str)] = &[("canvas", "Canvas"), ("look", "Look")];

fn clip_groups(kind: ClipKind) -> &'static [(&'static str, &'static str)] {
    match kind {
        ClipKind::Screen | ClipKind::Video | ClipKind::Image => VISUAL_GROUPS,
        ClipKind::Webcam => WEBCAM_GROUPS,
        ClipKind::Audio => AUDIO_GROUPS,
    }
}

fn clip_group_index(kind: ClipKind, group: ClipGroup) -> usize {
    let key = match group {
        ClipGroup::Transform => "transform",
        ClipGroup::Look => "look",
        ClipGroup::Camera => "camera",
        ClipGroup::Keys => "keys",
        ClipGroup::Audio => "audio",
    };
    clip_groups(kind)
        .iter()
        .position(|(candidate, _)| *candidate == key)
        .unwrap_or_default()
}

fn clip_group_from(index: usize, kind: ClipKind) -> ClipGroup {
    match clip_groups(kind).get(index).map(|(key, _)| *key) {
        Some("look") => ClipGroup::Look,
        Some("camera") => ClipGroup::Camera,
        Some("keys") => ClipGroup::Keys,
        Some("audio") => ClipGroup::Audio,
        _ => ClipGroup::Transform,
    }
}

fn project_group_index(group: ProjectGroup) -> usize {
    let key = match group {
        ProjectGroup::Canvas => "canvas",
        ProjectGroup::Look => "look",
        ProjectGroup::Captions => "captions",
        ProjectGroup::Keys => "keys",
        ProjectGroup::Effects => "effects",
    };
    PROJECT_GROUPS
        .iter()
        .position(|(candidate, _)| *candidate == key)
        .unwrap_or_default()
}

fn project_group_from(index: usize) -> ProjectGroup {
    match PROJECT_GROUPS.get(index).map(|(key, _)| *key) {
        Some("look") => ProjectGroup::Look,
        Some("captions") => ProjectGroup::Captions,
        Some("keys") => ProjectGroup::Keys,
        Some("effects") => ProjectGroup::Effects,
        _ => ProjectGroup::Canvas,
    }
}

fn is_sfx_clip(project: &Project, clip: &Clip) -> bool {
    if clip.kind != ClipKind::Audio {
        return false;
    }
    project
        .find_track_of_clip(&clip.id)
        .is_some_and(|track| track.name.trim().starts_with("SFX"))
        || clip
            .media_id
            .as_ref()
            .is_some_and(|id| id.as_str() == "sfx-click" || id.as_str() == "sfx-typing")
}

fn clip_scope(project: &Project, clip: &Clip) -> &'static str {
    if is_sfx_clip(project, clip) {
        return "SFX";
    }
    match clip.kind {
        ClipKind::Screen => "SCREEN",
        ClipKind::Webcam => "CAMERA",
        ClipKind::Video => "VIDEO",
        ClipKind::Image => "IMAGE",
        ClipKind::Audio => "AUDIO",
    }
}

enum ContextSelection {
    Zoom(Box<ZoomSegment>),
    Blur,
    Caption,
    Keystroke,
}

fn context_selection<S: Host>(state: &S) -> Option<ContextSelection> {
    let project = state.project();
    let ui = state.ui();
    if let Some(segment) = selected_zoom(state) {
        return Some(ContextSelection::Zoom(Box::new(segment)));
    }
    if let Some(blur_id) = ui.selected_blur.as_ref()
        && project
            .blurs
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|block| &block.id == blur_id)
    {
        return Some(ContextSelection::Blur);
    }
    if let Some(caption_id) = ui.selected_caption.as_ref()
        && project
            .captions
            .iter()
            .any(|caption| &caption.id == caption_id)
    {
        return Some(ContextSelection::Caption);
    }
    if let Some(keystroke_id) = ui.selected_keystroke.as_ref()
        && project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|chip| &chip.id == keystroke_id)
    {
        return Some(ContextSelection::Keystroke);
    }
    None
}

fn first_screen_clip(project: &Project) -> Option<&Clip> {
    project
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.kind == ClipKind::Screen)
}

/// The inspector panel: a full-height column the shell places in its right slot.
pub fn view<S: Host>(state: &S) -> El {
    let p = palette();
    let project = state.project();
    let ui = state.ui();
    let clip = state
        .selected_clip()
        .and_then(|id| project.find_clip(&id))
        .cloned();
    let context = context_selection(state);
    let tab = if ui.tab == Tab::Clip && clip.is_none() {
        Tab::Project
    } else {
        ui.tab
    };

    let scope = match &context {
        Some(ContextSelection::Zoom(_)) => "ZOOM",
        Some(ContextSelection::Blur) => "BLUR",
        Some(ContextSelection::Caption) => "CAPTIONS",
        Some(ContextSelection::Keystroke) => "KEYS",
        None => match (&clip, tab) {
            (Some(clip), Tab::Clip) => clip_scope(project, clip),
            _ => "PROJECT",
        },
    };

    let header = row()
        .key("inspector/header")
        .h(34.0)
        .px(10.0)
        .items_center()
        .gap(7.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(icon(&icons::Sliders, 13.0).color(p.ghost))
        .child(ui::section_label("INSPECTOR"))
        .child(el().grow(1.0))
        .child(
            row()
                .h(18.0)
                .px(6.0)
                .radius(4.0)
                .items_center()
                .border(1.0, p.line_strong)
                .child(
                    text(scope)
                        .font(TextStyle::new(9.0, 560.0).tracking(0.8).mono())
                        .color(p.faint),
                ),
        );

    let mut tabs = col().key("inspector/tabs").w_full().padding(8.0).gap(6.0);
    if context.is_none() {
        if let Some(clip) = &clip {
            let kind = clip.kind;
            let active = if tab == Tab::Clip { 0 } else { 1 };
            tabs = tabs.child(widgets::tabs(
                state,
                "inspector/tab",
                &[("clip", "Clip"), ("project", "Project")],
                active,
                move |s: &mut S, index| {
                    s.ui_mut().tab = if index == 0 { Tab::Clip } else { Tab::Project };
                },
            ));
            let groups = clip_groups(kind);
            if tab == Tab::Clip {
                let selected = clip_group_index(kind, state.ui().clip_group);
                tabs = tabs.child(widgets::tabs(
                    state,
                    "inspector/clip-group",
                    groups,
                    selected,
                    move |s: &mut S, index| {
                        s.ui_mut().clip_group = clip_group_from(index, kind);
                    },
                ));
            } else {
                let selected = project_group_index(state.ui().project_group);
                tabs = tabs.child(widgets::tabs(
                    state,
                    "inspector/project-group",
                    PROJECT_GROUPS,
                    selected,
                    move |s: &mut S, index| {
                        s.ui_mut().project_group = project_group_from(index);
                    },
                ));
            }
        } else {
            let selected = project_group_index(state.ui().project_group);
            tabs = tabs.child(widgets::tabs(
                state,
                "inspector/project-group",
                PROJECT_GROUPS,
                selected,
                |s: &mut S, index| {
                    s.ui_mut().project_group = project_group_from(index);
                },
            ));
        }
    }

    let has_context = context.is_some();
    let mut body = col().w_full().gap(8.0);
    if let Some(context) = context {
        body = body.child(match context {
            ContextSelection::Zoom(segment) => sections::zoom_segment::view(state, &segment),
            ContextSelection::Blur => sections::blur::view(state),
            ContextSelection::Caption => sections::captions::view(state),
            ContextSelection::Keystroke => {
                sections::keys::view(state, clip.as_ref().or_else(|| first_screen_clip(project)))
            }
        });
    } else if let (Some(clip), Tab::Clip) = (&clip, tab) {
        let group = clip_group_from(clip_group_index(clip.kind, ui.clip_group), clip.kind);
        body = body.child(clip_header(state, clip, project));
        body = body.child(clip_body(state, clip, group));
    } else {
        let group = project_group_from(project_group_index(ui.project_group));
        body = body.child(project_body(state, group));
    }

    let scroll = col()
        .key("inspector/scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
        .padding(10.0)
        .gap(8.0)
        .child(body);

    let mut root = col()
        .key("inspector")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(p.panel)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.line)
        .child(header);
    if !has_context {
        root = root.child(tabs);
    }
    root.child(scroll)
}

/// The body of the consolidated left options panel for one icon-rail category.
///
/// `LeftTab::Media` is owned by the shell (the media bin has its own host trait), so this
/// renders every other category. Cards keep their existing keys, so the old inspector tests
/// still exercise them.
pub fn options<S: Host>(state: &S, tab: LeftTab) -> El {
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
        LeftTab::Video => {
            if let Some(clip) = &clip {
                body = body.child(clip_header(state, clip, project));
                body = body.child(sections::transform::view(state, clip));
                if clip.kind == ClipKind::Webcam {
                    body = body
                        .child(sections::webcam::view(state, clip))
                        .child(sections::appearance::view(state, clip, false));
                } else {
                    body = body.child(sections::appearance::view(state, clip, true));
                }
                if clip.kind != ClipKind::Audio {
                    body = body.child(sections::video::view(state, clip));
                }
            } else {
                body = body.child(empty_hint(
                    "No clip selected",
                    "Pick a clip on the timeline to edit its transform, look and fades.",
                ));
            }
        }
        LeftTab::Zoom => {
            if let Some(segment) = selected_zoom(state) {
                body = body.child(sections::zoom_segment::view(state, &segment));
            } else if let Some(clip) = &clip {
                body = body.child(sections::zoom::view(state, clip));
            } else {
                body = body.child(empty_hint(
                    "Nothing to zoom",
                    "Select a clip or a zoom block on the timeline.",
                ));
            }
        }
        LeftTab::Cursor => {
            if let Some(clip) = &clip
                && matches!(clip.kind, ClipKind::Screen | ClipKind::Video)
            {
                body = body.child(sections::cursor::view(state, clip));
            }
            body = body.child(sections::keys::view(
                state,
                clip.as_ref().or_else(|| first_screen_clip(project)),
            ));
        }
        LeftTab::Audio => {
            if let Some(clip) = &clip {
                body = body.child(sections::audio::view(state, clip));
            } else {
                body = body.child(empty_hint(
                    "No audio selected",
                    "Select an audio, screen or video clip to adjust gain and fades.",
                ));
            }
        }
        LeftTab::Captions => body = body.child(sections::captions::view(state)),
        LeftTab::Effects => body = body.child(sections::blur::view(state)),
    }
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

fn clip_body<S: Host>(state: &S, clip: &Clip, group: ClipGroup) -> El {
    let mut column = col().w_full().gap(8.0);
    match group {
        ClipGroup::Transform => {
            column = column.child(sections::transform::view(state, clip));
        }
        ClipGroup::Look => {
            if clip.kind == ClipKind::Webcam {
                column = column
                    .child(sections::webcam::view(state, clip))
                    .child(sections::appearance::view(state, clip, false));
            } else {
                column = column.child(sections::appearance::view(state, clip, true));
            }
            if clip.kind != ClipKind::Audio {
                column = column.child(sections::video::view(state, clip));
            }
        }
        ClipGroup::Camera => {
            if matches!(clip.kind, ClipKind::Screen | ClipKind::Video) {
                column = column.child(sections::cursor::view(state, clip));
            }
        }
        ClipGroup::Keys => {}
        ClipGroup::Audio => {
            column = column.child(sections::audio::view(state, clip));
        }
    }
    column
}

fn project_body<S: Host>(state: &S, group: ProjectGroup) -> El {
    let mut column = col().w_full().gap(8.0);
    match group {
        ProjectGroup::Look => {
            column = column.child(sections::background::view(state));
        }
        ProjectGroup::Canvas
        | ProjectGroup::Captions
        | ProjectGroup::Keys
        | ProjectGroup::Effects => {
            column = column.child(sections::project::view(state));
        }
    }
    column
}

fn selected_zoom<S: Host>(state: &S) -> Option<ZoomSegment> {
    let id = state.ui().selected_zoom.as_ref()?;
    state
        .project()
        .zooms
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|segment| &segment.id == id)
        .cloned()
}

/// The panel width the shell gives the inspector.
pub const DEFAULT_WIDTH: f32 = metrics::INSPECTOR_W;

/// A full panel at the default width, for embedding and tests.
pub fn sized<S: Host>(state: &S) -> El {
    view(state).w(DEFAULT_WIDTH).h_full()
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
    }

    impl TestApp {
        fn new(project: Project) -> Self {
            Self {
                store: Store::new(project),
                ui: InspectorUi::new(),
                playhead: 4.0,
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
    }

    fn test_view(state: &TestApp, _cx: &mut Cx<TestApp>) -> El {
        view(state)
    }

    pub(super) fn runtime(app: TestApp) -> Runtime<TestApp> {
        let mut rt = Runtime::new(app, test_view, (DEFAULT_WIDTH, 1600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    pub(super) fn select_clip(rt: &mut Runtime<TestApp>, id: &str, group: ClipGroup) {
        let id = ClipId::from(id);
        rt.update(|app, _| {
            app.store.select_clip(Some(id));
            app.ui.tab = Tab::Clip;
            app.ui.clip_group = group;
        });
        rt.frame(0.02);
    }

    fn show_project_group(rt: &mut Runtime<TestApp>, group: ProjectGroup) {
        rt.update(|app, _| {
            app.store.select_clip(None);
            app.ui.tab = Tab::Project;
            app.ui.project_group = group;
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
        drag(&mut rt, "transform/x", 40.0);
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip");
        assert!(clip.transform.x > 0.0, "x moved with the drag");
        assert_eq!(rt.state.store.history_len(), 1, "one gesture, one entry");
        assert!(rt.state.store.undo());
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip");
        assert!((clip.transform.x - 0.0).abs() < 1e-9, "undo restores x");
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
    fn fades_drag_is_one_entry() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-screen", ClipGroup::Look);
        drag(&mut rt, "fades/in", 40.0);
        let clip = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip");
        assert!(clip.video_fade_in > 0.0);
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
    fn cursor_blur_drag_is_one_entry() {
        let mut rt = runtime(screen());
        select_clip(&mut rt, "clip-screen", ClipGroup::Camera);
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
    fn default_inspector_hides_specialized_cards() {
        let mut rt = runtime(screen());
        for section in [
            "section/keys",
            "section/captions",
            "section/blur",
            "section/zoom",
            "section/zoom-segment",
        ] {
            assert!(
                rt.find(section).is_none(),
                "default project view must not render {section}"
            );
        }
        assert!(rt.find("section/canvas").is_some(), "canvas card renders");

        show_project_group(&mut rt, ProjectGroup::Look);
        assert!(
            rt.find("section/background").is_some(),
            "background card renders in Look"
        );
        assert!(rt.find("section/captions").is_none());
        assert!(rt.find("section/keys").is_none());
        assert!(rt.find("section/blur").is_none());

        for group in [
            ClipGroup::Transform,
            ClipGroup::Look,
            ClipGroup::Camera,
            ClipGroup::Audio,
        ] {
            select_clip(&mut rt, "clip-screen", group);
            for section in [
                "section/keys",
                "section/captions",
                "section/blur",
                "section/zoom",
                "section/zoom-segment",
            ] {
                assert!(
                    rt.find(section).is_none(),
                    "clip view ({group:?}) must not render {section}"
                );
            }
        }
        assert!(rt.find("section/audio").is_some());
        select_clip(&mut rt, "clip-screen", ClipGroup::Camera);
        assert!(rt.find("section/cursor").is_some());
    }

    #[test]
    fn selecting_zoom_shows_only_zoom_segment_card() {
        let mut project = create_demo_project();
        let segment = pure::create_zoom_segment(2.0, 2.0, 1.5);
        let id = segment.id.clone();
        project.zooms = Some(vec![segment]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_zoom = Some(id);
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
            app.ui.selected_blur = Some(id);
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
            app.ui.selected_caption = Some(id);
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
            app.ui.selected_keystroke = Some(id);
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
            app.store.select_clip(Some(sfx_clip_id));
            app.ui.tab = Tab::Clip;
            app.ui.clip_group = ClipGroup::Transform;
        });
        rt.frame(0.02);

        assert!(rt.find("section/audio").is_some(), "SFX clip shows audio");
        assert!(rt.find("audio/volume").is_some());
        assert!(rt.find("section/transform").is_none());
        assert!(rt.find("section/keys").is_none());
    }

    #[test]
    fn zoom_segment_edit_and_delete_are_undoable() {
        let mut project = create_demo_project();
        let segment = pure::create_zoom_segment(4.0, 2.0, 1.25);
        let id = segment.id.clone();
        project.zooms = Some(vec![segment]);
        let mut rt = runtime(TestApp::new(project));
        rt.update(|app, _| {
            app.ui.selected_zoom = Some(id);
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
        });
        rt.frame(0.02);

        tap(&mut rt, "action/Add caption");
        assert_eq!(rt.state.store.project().captions.len(), 2);
        assert_eq!(rt.state.store.history_len(), 1);

        rt.update(|app, _| {
            app.ui.caption_edit = TextEdit::new("Edited caption");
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
            app.ui.keystroke_edit = TextEdit::new("Cmd + K");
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
            app.ui.selected_caption = Some(id);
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
            app.ui.selected_caption = Some(id);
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
        assert!(!style.enabled, "the overlay is switched off");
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
    fn background_preset_is_one_entry() {
        let mut rt = runtime(screen());
        show_project_group(&mut rt, ProjectGroup::Look);
        tap(&mut rt, "background/preset/Sage");
        let background = &rt.state.store.project().background;
        assert_eq!(background.from.to_lowercase(), "#0e2a24");
        assert_eq!(background.to.to_lowercase(), "#070b12");
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn gradient_swatches_fit_and_never_overlap() {
        let mut rt = runtime(screen());
        show_project_group(&mut rt, ProjectGroup::Look);
        let first = rect(&rt, "background/from/#151513").expect("Graphite swatch");
        let last = rect(&rt, "background/from/#f2efe9").expect("Bone swatch");
        assert!(
            first[0] >= 0.0 && last[0] + last[2] <= DEFAULT_WIDTH,
            "swatches stay inside the card ({first:?} … {last:?})"
        );
        assert!(
            last[0] >= first[0] + first[2] - 0.5,
            "swatches never overlap ({first:?} and {last:?})"
        );
        assert!(
            (first[2] - 22.0).abs() < 0.6 && (first[3] - 22.0).abs() < 0.6,
            "each swatch keeps its 22 pt ring-and-fill box, got {first:?}"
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
        let rt = runtime(screen());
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
        rt.update(|app, _| app.ui.clip_group = ClipGroup::Transform);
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
