//! Timeline interaction state: viewport, springs, selection and the live playhead.
//!
//! The state is plain data owned by the app. Handlers mutate it between frames; [`TimelineState::poll`]
//! animates zoom and scroll, and publishes the playhead position through a [`Live`] value so
//! playback never rebuilds the element tree.

use std::collections::HashSet;

use ezdit_core::Transport;
use ezdit_editor::timeline_math::{DEFAULT_PIXELS_PER_SECOND, LABEL_WIDTH as LANE_LABEL_WIDTH};
use ezdit_editor::{
    TimeRange, TimelineLaneVisibility, TimelineSelection, anchored_scroll_left,
    clamp_pixels_per_second, time_at_cursor, time_to_x, visible_time_range,
};
use ezdit_model::{
    BlurBlockId, CameraFocusId, CaptionId, ClipId, KeystrokeId, Project, TrackId, ZoomId,
};
use rune::Live;

use super::geometry::{
    HIDDEN_PLAYHEAD_X, SPRING_REST, clamp_scroll, fit_pixels_per_second, spring_step,
    track_viewport_x, zoom_fraction,
};

/// Width of the fixed label column in points.
pub const LABEL_WIDTH: f64 = LANE_LABEL_WIDTH;

/// Which lane `+` picker popover is currently open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneAddMenu {
    /// The Effects lane `+` menu (Add Zoom / Add Blur).
    Effects,
    /// The unified TEXT lane `+` menu (Add caption / Add keystroke / Generate captions).
    Text,
}

/// Which edge of a block a trim gesture moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// The leading edge.
    Start,
    /// The trailing edge.
    End,
}

/// A timed block on a non-clip lane.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SegmentRef {
    /// An effects-lane zoom block.
    Zoom(ZoomId),
    /// A caption block.
    Caption(CaptionId),
    /// A keystroke chip.
    Keystroke(KeystrokeId),
    /// A blur / redaction block.
    Blur(BlurBlockId),
    /// A camera fullscreen / spotlight segment.
    CameraFocus(CameraFocusId),
}

impl SegmentRef {
    /// Lane slug used in element keys.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Zoom(_) => "zoom",
            Self::Caption(_) => "caption",
            Self::Keystroke(_) => "keystroke",
            Self::Blur(_) => "blur",
            Self::CameraFocus(_) => "camera-focus",
        }
    }

    /// The block id as a string, for keys and accessibility labels.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Zoom(id) => id.as_str(),
            Self::Caption(id) => id.as_str(),
            Self::Keystroke(id) => id.as_str(),
            Self::Blur(id) => id.as_str(),
            Self::CameraFocus(id) => id.as_str(),
        }
    }

    /// The selection value this block maps to.
    #[must_use]
    pub fn selection(&self) -> TimelineSelection {
        match self {
            Self::Zoom(id) => TimelineSelection::Zoom(id.to_string()),
            Self::Caption(id) => TimelineSelection::Caption(id.to_string()),
            Self::Keystroke(id) => TimelineSelection::Keystroke(id.to_string()),
            Self::Blur(id) => TimelineSelection::Blur(id.to_string()),
            Self::CameraFocus(id) => TimelineSelection::CameraFocus(id.to_string()),
        }
    }

    /// The lane block a shared selection value refers to, if it is a segment
    /// (clip selections return `None`).
    #[must_use]
    pub fn from_selection(selection: &TimelineSelection) -> Option<Self> {
        match selection {
            TimelineSelection::Zoom(id) => Some(Self::Zoom(ZoomId::from(id.as_str()))),
            TimelineSelection::Caption(id) => Some(Self::Caption(CaptionId::from(id.as_str()))),
            TimelineSelection::Keystroke(id) => {
                Some(Self::Keystroke(KeystrokeId::from(id.as_str())))
            }
            TimelineSelection::Blur(id) => Some(Self::Blur(BlurBlockId::from(id.as_str()))),
            TimelineSelection::CameraFocus(id) => {
                Some(Self::CameraFocus(CameraFocusId::from(id.as_str())))
            }
            TimelineSelection::Clip(_) => None,
        }
    }
}

/// Stable visual order of every clip: track order, then start time, then id.
fn clip_order(project: &Project) -> Vec<ClipId> {
    let mut order = Vec::new();
    for track in &project.tracks {
        let mut clips: Vec<&ezdit_model::Clip> = track.clips.iter().collect();
        clips.sort_by(|a, b| {
            a.start
                .total_cmp(&b.start)
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });
        order.extend(clips.into_iter().map(|clip| clip.id.clone()));
    }
    order
}

/// One clip taking part in a move gesture.
#[derive(Clone, Debug)]
pub struct ClipMember {
    /// The clip.
    pub clip_id: ClipId,
    /// Track the clip sat on when the gesture started.
    pub track_id: TrackId,
    /// The clip's start when the press started.
    pub origin_start: f64,
}

/// An in-flight clip move.
#[derive(Clone, Debug)]
pub struct ClipDrag {
    /// Project snapshot taken when the press started.
    pub original: Project,
    /// The grabbed clip.
    pub clip_id: ClipId,
    /// Track the grabbed clip started on.
    pub source_track: TrackId,
    /// The grabbed clip's start at the press.
    pub origin_start: f64,
    /// The grabbed clip's duration at the press.
    pub duration: f64,
    /// Track chosen by the latest move while the clip still renders on its source track.
    pub pending_track: Option<TrackId>,
    /// Start time chosen by the latest move.
    pub pending_start: f64,
    /// Every clip moved by this gesture (one for a plain drag, the whole selection otherwise).
    pub members: Vec<ClipMember>,
}

/// An in-flight clip trim.
#[derive(Clone, Debug)]
pub struct TrimDrag {
    /// Project snapshot taken when the press started.
    pub original: Project,
    /// The trimmed clip.
    pub clip_id: ClipId,
    /// Which edge moves.
    pub edge: Edge,
}

/// An in-flight lane block move or trim.
#[derive(Clone, Debug)]
pub struct SegmentDrag {
    /// Project snapshot taken when the press started.
    pub original: Project,
    /// The block being edited.
    pub target: SegmentRef,
    /// `None` moves the whole block; `Some(edge)` trims it.
    pub edge: Option<Edge>,
    /// Block start at the press.
    pub start: f64,
    /// Block end at the press.
    pub end_on_timeline: f64,
}

/// An in-flight fade-pin drag on a clip.
#[derive(Clone, Debug)]
pub struct FadeDrag {
    /// Project snapshot taken when the press started.
    pub original: Project,
    /// The clip whose fade is being dragged.
    pub clip_id: ClipId,
    /// Which pin is grabbed: start = fade-in, end = fade-out.
    pub edge: Edge,
    /// The fade duration when the press started, in seconds.
    pub origin_fade: f64,
}

/// A live marquee / rubber-band box in lane-space points.
#[derive(Clone, Debug)]
pub struct Marquee {
    /// Press point in lane coordinates.
    pub start_x: f64,
    /// Press point in lane coordinates.
    pub start_y: f64,
    /// Latest pointer position in lane coordinates.
    pub current_x: f64,
    /// Latest pointer position in lane coordinates.
    pub current_y: f64,
    /// Whether the box adds to the existing selection (Shift / Ctrl held).
    pub additive: bool,
    /// Clip selection captured when the box started, unioned in additive mode.
    pub base: HashSet<ClipId>,
    /// Lane-block selection captured when the box started, unioned in additive mode.
    pub base_segments: HashSet<SegmentRef>,
}

impl Marquee {
    /// The box as `[x, y, w, h]`, sorted so dragging up or left still yields a positive rect.
    #[must_use]
    pub fn bounds(&self) -> [f32; 4] {
        let x = self.start_x.min(self.current_x);
        let y = self.start_y.min(self.current_y);
        let w = (self.start_x - self.current_x).abs();
        let h = (self.start_y - self.current_y).abs();
        [x as f32, y as f32, w as f32, h as f32]
    }
}

/// What the pointer is currently manipulating.
#[derive(Clone, Debug)]
pub enum Drag {
    /// A clip is being moved (possibly across tracks).
    Clip(ClipDrag),
    /// A clip edge is being trimmed.
    Trim(TrimDrag),
    /// A clip fade pin is being dragged.
    Fade(FadeDrag),
    /// A zoom, caption, keystroke or blur block is being moved or trimmed.
    Segment(SegmentDrag),
    /// A rubber-band box is selecting clips on the lanes.
    Marquee,
    /// The playhead is being scrubbed on the ruler.
    Scrub,
}

/// Timeline viewport and interaction state.
pub struct TimelineState {
    /// Rendered pixels per second (springs toward [`Self::target_pixels_per_second`]).
    pub pixels_per_second: f64,
    /// Requested pixels per second.
    pub target_pixels_per_second: f64,
    /// Rendered horizontal scroll offset.
    pub scroll_left: f64,
    /// Requested horizontal scroll offset.
    pub target_scroll_left: f64,
    /// Vertical scroll offset inside the lane stack.
    pub scroll_top: f64,
    /// Lane viewport size from the last layout pass.
    pub viewport_width: f32,
    /// Lane viewport height from the last layout pass.
    pub viewport_height: f32,
    /// Current timeline selection.
    pub selection: Option<TimelineSelection>,
    /// Every selected clip; the single `selection` mirrors the primary one for legacy readers.
    pub selected_clips: HashSet<ClipId>,
    /// Every lane block (zoom, blur, camera focus, caption, keystroke) selected
    /// together with [`Self::selected_clips`], e.g. by a marquee box spanning
    /// the effects, track and text lanes. Single-click segment selections keep
    /// living in `selection` / `selected_blur` for legacy readers.
    pub selected_segments: HashSet<SegmentRef>,
    /// Last clip clicked without a modifier, anchoring Shift-click ranges.
    pub selection_anchor: Option<ClipId>,
    /// Selected blur block (the shared selection enum has no blur variant).
    pub selected_blur: Option<BlurBlockId>,
    /// Live rubber-band box while dragging on empty lane space.
    pub marquee: Option<Marquee>,
    /// Magnetic snapping is on.
    pub snapping: bool,
    /// Collapsed state for the effects and captions lanes.
    pub lanes: TimelineLaneVisibility,
    /// Time of the active snap guide, if any.
    pub guide: Option<f64>,
    /// The gesture currently in flight.
    pub drag: Option<Drag>,
    /// Which lane `+` picker menu is currently open, if any.
    pub add_menu: Option<LaneAddMenu>,
    /// Page-scroll so the playhead stays in view during playback. A manual horizontal
    /// scroll turns this off; scrubbing or pressing play turns it back on.
    pub auto_follow_playhead: bool,

    zoom_velocity: f64,
    scroll_velocity: f64,
    playhead: Live<[f32; 2]>,
    playhead_ruler: Live<[f32; 2]>,
    playhead_time: f64,
}

impl std::fmt::Debug for TimelineState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimelineState")
            .field("pixels_per_second", &self.pixels_per_second)
            .field("scroll_left", &self.scroll_left)
            .field("selection", &self.selection)
            .field("drag", &self.drag)
            .finish_non_exhaustive()
    }
}

impl Default for TimelineState {
    fn default() -> Self {
        let pixels_per_second = DEFAULT_PIXELS_PER_SECOND;
        let mut state = Self {
            pixels_per_second,
            target_pixels_per_second: pixels_per_second,
            scroll_left: 0.0,
            target_scroll_left: 0.0,
            scroll_top: 0.0,
            viewport_width: 0.0,
            viewport_height: 0.0,
            selection: None,
            selected_clips: HashSet::new(),
            selected_segments: HashSet::new(),
            selection_anchor: None,
            selected_blur: None,
            marquee: None,
            snapping: true,
            lanes: TimelineLaneVisibility {
                effects: Some(true),
                captions: Some(true),
            },
            guide: None,
            drag: None,
            add_menu: None,
            auto_follow_playhead: true,
            zoom_velocity: 0.0,
            scroll_velocity: 0.0,
            playhead: Live::new([LABEL_WIDTH as f32, 0.0]),
            playhead_ruler: Live::new([0.0, 0.0]),
            playhead_time: 0.0,
        };
        state.sync_playhead(0.0);
        state
    }
}

impl TimelineState {
    /// Builds default timeline state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Toggles a lane `+` picker menu, closing it if already open.
    pub fn toggle_add_menu(&mut self, menu: LaneAddMenu) {
        self.add_menu = if self.add_menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
    }

    /// The live playhead translation, bound with `El::live_offset`.
    #[must_use]
    pub fn playhead(&self) -> &Live<[f32; 2]> {
        &self.playhead
    }

    /// The playhead translation inside the ruler content (label column excluded).
    #[must_use]
    pub fn playhead_ruler(&self) -> &Live<[f32; 2]> {
        &self.playhead_ruler
    }

    /// Records the laid-out lane viewport and clamps both scroll axes to it.
    pub fn set_viewport(&mut self, width: f32, height: f32, content_height: f64, duration: f64) {
        if (self.viewport_width - width).abs() > 0.5 || (self.viewport_height - height).abs() > 0.5
        {
            self.viewport_width = width;
            self.viewport_height = height;
        }
        self.scroll_top = clamp_scroll(
            self.scroll_top,
            content_height,
            f64::from(self.viewport_height),
        );
        let max_scroll = Self::max_scroll(
            duration,
            self.target_pixels_per_second,
            f64::from(self.viewport_width),
        );
        self.target_scroll_left = self.target_scroll_left.clamp(0.0, max_scroll);
        self.scroll_left = self.scroll_left.clamp(0.0, max_scroll);
    }

    /// Horizontal scroll range for the current zoom and duration (track area, excluding labels).
    ///
    /// Content that already fits inside the visible lane width cannot scroll at all; overflowing
    /// content may scroll just past its end by a small margin so the boundary stays reachable.
    pub(crate) fn max_scroll(duration: f64, pixels_per_second: f64, viewport_width: f64) -> f64 {
        let visible_width = (viewport_width - LABEL_WIDTH).max(1.0);
        if !duration.is_finite() || duration <= 0.0 {
            return 0.0;
        }
        let content_width = time_to_x(duration, pixels_per_second);
        if !content_width.is_finite() || content_width <= visible_width {
            return 0.0;
        }
        (content_width - visible_width + 16.0).max(0.0)
    }

    /// Visible time window with a small overscan band.
    #[must_use]
    pub fn visible_range(&self) -> TimeRange {
        visible_time_range(
            self.scroll_left,
            f64::from(self.viewport_width),
            self.pixels_per_second,
            LABEL_WIDTH,
            120.0,
        )
    }

    /// Horizontal position of a time in viewport points, including the label column.
    #[must_use]
    pub fn x_for_time(&self, time: f64) -> f64 {
        LABEL_WIDTH + time_to_x(time, self.pixels_per_second) - self.scroll_left
    }

    /// Time under a viewport x offset (including the label column).
    #[must_use]
    pub fn time_at(&self, x: f64) -> f64 {
        time_at_cursor(self.scroll_left, x, self.pixels_per_second, LABEL_WIDTH)
    }

    /// Viewport x of `time` if it sits inside the track content area, else `None`.
    ///
    /// The playhead is only ever drawn for `Some` results: a time scrolled left of the
    /// track-header column (or right of the viewport) is hidden outright, never clamped
    /// onto the header and never wrapped modulo the viewport width.
    #[must_use]
    pub fn visible_x_for_time(&self, time: f64) -> Option<f64> {
        track_viewport_x(
            self.x_for_time(time),
            f64::from(self.viewport_width),
            LABEL_WIDTH,
        )
    }

    /// Whether the published playhead is currently inside the track content area.
    #[must_use]
    pub fn playhead_visible(&self) -> bool {
        self.visible_x_for_time(self.playhead_time).is_some()
    }

    /// Publishes the playhead for `time` without running a view pass.
    ///
    /// Outside the track content area the live offsets park at [`HIDDEN_PLAYHEAD_X`], so
    /// playback hides the line cleanly instead of drawing it over the track headers.
    pub fn sync_playhead(&mut self, time: f64) {
        self.playhead_time = time.max(0.0);
        match self.visible_x_for_time(self.playhead_time) {
            Some(x) => {
                let x = x as f32;
                self.playhead.set([x, 0.0]);
                self.playhead_ruler.set([x - LABEL_WIDTH as f32, 0.0]);
            }
            None => {
                self.playhead.set([HIDDEN_PLAYHEAD_X, 0.0]);
                self.playhead_ruler.set([HIDDEN_PLAYHEAD_X, 0.0]);
            }
        }
    }

    /// Re-publishes the playhead after a zoom or scroll change.
    pub fn resync_playhead(&mut self) {
        self.sync_playhead(self.playhead_time);
    }

    /// Animates zoom and scroll toward their targets and keeps the playhead live.
    ///
    /// Returns `true` only when the rendered zoom or scroll changed, which needs a new view pass.
    /// Playback publishes the playhead through `Live` and never asks for one.
    pub fn poll(&mut self, time: f64, dt: f64, duration: f64) -> bool {
        let max_scroll = Self::max_scroll(
            duration,
            self.target_pixels_per_second,
            f64::from(self.viewport_width),
        );
        self.target_scroll_left = self.target_scroll_left.clamp(0.0, max_scroll);
        let mut changed = false;
        let (zoom, zoom_velocity) = spring_step(
            self.pixels_per_second,
            self.zoom_velocity,
            self.target_pixels_per_second,
            dt,
        );
        if (zoom - self.target_pixels_per_second).abs() <= SPRING_REST
            && zoom_velocity.abs() <= SPRING_REST
        {
            if (self.pixels_per_second - self.target_pixels_per_second).abs() > f64::EPSILON {
                self.pixels_per_second = self.target_pixels_per_second;
                self.zoom_velocity = 0.0;
                changed = true;
            }
        } else {
            self.pixels_per_second = clamp_pixels_per_second(zoom);
            self.zoom_velocity = zoom_velocity;
            changed = true;
        }

        let (scroll, scroll_velocity) = spring_step(
            self.scroll_left,
            self.scroll_velocity,
            self.target_scroll_left,
            dt,
        );
        if (scroll - self.target_scroll_left).abs() <= SPRING_REST
            && scroll_velocity.abs() <= SPRING_REST
        {
            if (self.scroll_left - self.target_scroll_left).abs() > f64::EPSILON {
                self.scroll_left = self.target_scroll_left;
                self.scroll_velocity = 0.0;
                changed = true;
            }
        } else {
            self.scroll_left = scroll.max(0.0);
            self.scroll_velocity = scroll_velocity;
            changed = true;
        }

        let clamped = self.scroll_left.clamp(0.0, max_scroll);
        if (clamped - self.scroll_left).abs() > f64::EPSILON {
            self.scroll_left = clamped;
            self.scroll_velocity = 0.0;
        }
        self.sync_playhead(time);
        changed
    }

    /// Zooms to a new pixels-per-second, keeping the time under `anchor_x` fixed.
    ///
    /// The scroll target and rendered offset are clamped immediately so a zoom-out can never
    /// leave the viewport parked past the end of the project.
    pub fn zoom_to(&mut self, pixels_per_second: f64, anchor_x: Option<f32>, duration: f64) {
        let next = clamp_pixels_per_second(pixels_per_second);
        let offset = f64::from(anchor_x.unwrap_or(self.viewport_width * 0.5));
        let anchor_time = self.time_at(offset);
        self.target_pixels_per_second = next;
        let max_scroll = Self::max_scroll(duration, next, f64::from(self.viewport_width));
        self.target_scroll_left =
            anchored_scroll_left(anchor_time, next, offset, LABEL_WIDTH).clamp(0.0, max_scroll);
        self.scroll_left = self.scroll_left.clamp(0.0, max_scroll);
        if self.scroll_left > self.target_scroll_left {
            self.scroll_left = self.target_scroll_left;
        }
        self.scroll_velocity = 0.0;
    }

    /// Multiplies the zoom by `factor` around `anchor_x`.
    pub fn zoom_by(&mut self, factor: f64, anchor_x: Option<f32>, duration: f64) {
        self.zoom_to(self.target_pixels_per_second * factor, anchor_x, duration);
    }

    /// Sets the zoom from the toolbar slider's `0..=1` position.
    pub fn zoom_fraction_to(&mut self, fraction: f64, anchor_x: Option<f32>, duration: f64) {
        self.zoom_to(
            super::geometry::pixels_per_second_at(fraction),
            anchor_x,
            duration,
        );
    }

    /// The toolbar slider's current position.
    #[must_use]
    pub fn zoom_fraction(&self) -> f64 {
        zoom_fraction(self.target_pixels_per_second)
    }

    /// Frames the whole project in the lane viewport.
    pub fn fit(&mut self, duration: f64) {
        let width = f64::from(self.viewport_width) - LABEL_WIDTH;
        self.target_pixels_per_second = fit_pixels_per_second(duration, width);
        self.target_scroll_left = 0.0;
        self.scroll_top = 0.0;
    }

    /// Scrolls by a wheel delta, clamping both axes without momentum overshoot.
    pub fn scroll_by(&mut self, dx: f64, dy: f64, content_height: f64, duration: f64) {
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        let viewport = f64::from(self.viewport_height);
        let max_scroll = Self::max_scroll(
            duration,
            self.target_pixels_per_second,
            f64::from(self.viewport_width),
        );
        // A manual horizontal scroll takes over from playback paging until the user
        // scrubs or presses play again (see `scrub` / `App::toggle_play`).
        if dx.abs() > f64::EPSILON {
            self.auto_follow_playhead = false;
        }
        self.target_scroll_left = (self.target_scroll_left - dx).clamp(0.0, max_scroll);
        self.scroll_left = (self.scroll_left - dx).clamp(0.0, max_scroll);
        self.scroll_velocity = 0.0;
        self.scroll_top = clamp_scroll(self.scroll_top + dy, content_height, viewport);
        self.resync_playhead();
    }

    /// Selects a single clip, replacing any multi-selection.
    pub fn select_clip(&mut self, clip_id: &ClipId, store: &mut ezdit_model::Store) {
        self.selected_blur = None;
        self.selected_segments.clear();
        self.selection_anchor = Some(clip_id.clone());
        if self.selected_clips.len() != 1 || !self.selected_clips.contains(clip_id) {
            self.selected_clips.clear();
            self.selected_clips.insert(clip_id.clone());
        }
        self.selection = Some(TimelineSelection::Clip(clip_id.to_string()));
        store.select_clip(Some(clip_id.clone()));
    }

    /// Adds or removes one clip from the selection (`Ctrl` / `Cmd` click).
    pub fn toggle_clip(&mut self, clip_id: &ClipId, store: &mut ezdit_model::Store) {
        self.selected_blur = None;
        self.selected_segments.clear();
        if !self.selected_clips.remove(clip_id) {
            self.selected_clips.insert(clip_id.clone());
            self.selection_anchor = Some(clip_id.clone());
        }
        self.sync_primary_selection(Some(clip_id), store);
    }

    /// Selects every clip between the anchor and `clip_id` in track order (`Shift` click).
    ///
    /// With no anchor yet the clicked clip simply becomes the selection and the anchor.
    pub fn select_clip_range(
        &mut self,
        project: &Project,
        clip_id: &ClipId,
        store: &mut ezdit_model::Store,
    ) {
        self.selected_blur = None;
        self.selected_segments.clear();
        let order = clip_order(project);
        let Some(target) = order.iter().position(|id| id == clip_id) else {
            self.select_clip(clip_id, store);
            return;
        };
        let anchor = self
            .selection_anchor
            .as_ref()
            .and_then(|anchor| order.iter().position(|id| id == anchor))
            .unwrap_or(target);
        let (lo, hi) = if anchor <= target {
            (anchor, target)
        } else {
            (target, anchor)
        };
        self.selected_clips = order[lo..=hi].iter().cloned().collect();
        self.selection = Some(TimelineSelection::Clip(clip_id.to_string()));
        store.select_clip(Some(clip_id.clone()));
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(clip_id.clone());
        }
    }

    /// Replaces the selection with `clips`, mirroring the first into the store.
    pub fn replace_selection(&mut self, clips: HashSet<ClipId>, store: &mut ezdit_model::Store) {
        self.selected_segments.clear();
        self.selected_clips = clips;
        let primary = self
            .selection_anchor
            .as_ref()
            .filter(|anchor| self.selected_clips.contains(*anchor))
            .cloned()
            .or_else(|| self.selected_clips.iter().next().cloned());
        self.selection = primary
            .as_ref()
            .map(|id| TimelineSelection::Clip(id.to_string()));
        if self.selection_anchor.is_none() {
            self.selection_anchor = primary.clone();
        } else if primary.is_none() {
            self.selection_anchor = None;
        }
        store.select_clip(primary);
    }

    /// Every lane block currently selected, whichever field holds it: the
    /// marquee multi-selection, the single `selection`, or the single blur.
    fn selected_segment_snapshot(&self) -> HashSet<SegmentRef> {
        let mut segments = self.selected_segments.clone();
        if let Some(segment) = self.selection.as_ref().and_then(SegmentRef::from_selection) {
            segments.insert(segment);
        }
        if let Some(blur) = &self.selected_blur {
            segments.insert(SegmentRef::Blur(blur.clone()));
        }
        segments
    }

    /// Starts a rubber-band selection at `x`, `y` in lane-space points.
    pub fn begin_marquee(&mut self, x: f64, y: f64, additive: bool) {
        // Snapshot before clearing the single-blur field below, so an additive
        // box unions the previous block selection as well as the clips.
        let (base, base_segments) = if additive {
            (
                self.selected_clips.clone(),
                self.selected_segment_snapshot(),
            )
        } else {
            (HashSet::new(), HashSet::new())
        };
        self.selected_blur = None;
        self.marquee = Some(Marquee {
            start_x: x,
            start_y: y,
            current_x: x,
            current_y: y,
            additive,
            base,
            base_segments,
        });
        self.drag = Some(Drag::Marquee);
    }

    /// Moves the live rubber-band box to `x`, `y`.
    pub fn update_marquee(&mut self, x: f64, y: f64) {
        if let Some(marquee) = self.marquee.as_mut() {
            marquee.current_x = x;
            marquee.current_y = y;
        }
    }

    /// Commits the clips and lane blocks caught by the live box, unioning the
    /// bases in additive mode. Both sets stay selected together (clips in
    /// `selected_clips`, blocks in `selected_segments`) so every lane highlights
    /// while dragging and after release, and one Delete removes them all.
    pub fn apply_marquee(
        &mut self,
        clips: Vec<ClipId>,
        segments: Vec<SegmentRef>,
        store: &mut ezdit_model::Store,
    ) {
        let Some(marquee) = self.marquee.as_ref() else {
            return;
        };
        let mut next = if marquee.additive {
            marquee.base.clone()
        } else {
            HashSet::new()
        };
        next.extend(clips);
        let mut next_segments = if marquee.additive {
            marquee.base_segments.clone()
        } else {
            HashSet::new()
        };
        next_segments.extend(segments);
        // `replace_selection` clears the segment set, so restore the marquee's
        // blocks (and drop the single-blur field) afterwards.
        self.replace_selection(next, store);
        self.selected_segments = next_segments;
        self.selected_blur = None;
    }

    /// Keeps `selection` and the store pointing at a live member after a toggle.
    fn sync_primary_selection(
        &mut self,
        preferred: Option<&ClipId>,
        store: &mut ezdit_model::Store,
    ) {
        if self.selected_clips.is_empty() {
            self.selection = None;
            self.selection_anchor = None;
            store.select_clip(None);
            return;
        }
        let primary = preferred
            .filter(|id| self.selected_clips.contains(*id))
            .cloned()
            .or_else(|| {
                self.selection_anchor
                    .as_ref()
                    .filter(|id| self.selected_clips.contains(*id))
                    .cloned()
            })
            .or_else(|| self.selected_clips.iter().next().cloned());
        self.selection = primary
            .as_ref()
            .map(|id| TimelineSelection::Clip(id.to_string()));
        self.selection_anchor = primary.clone();
        store.select_clip(primary);
    }

    /// Selects an arbitrary timeline block, clearing any clip selection.
    pub fn select_segment(&mut self, target: &SegmentRef, store: &mut ezdit_model::Store) {
        self.selected_clips.clear();
        self.selected_segments.clear();
        self.selection_anchor = None;
        self.marquee = None;
        if let SegmentRef::Blur(id) = target {
            self.selected_blur = Some(id.clone());
            self.selection = None;
            store.select_clip(None);
            return;
        }
        self.selected_blur = None;
        self.selection = Some(target.selection());
        store.select_clip(None);
    }

    /// Whether a lane block is selected, individually or as part of a
    /// multi-lane (marquee) selection.
    #[must_use]
    pub fn segment_is_selected(&self, target: &SegmentRef) -> bool {
        if self.selected_segments.contains(target) {
            return true;
        }
        match target {
            SegmentRef::Blur(id) => self.selected_blur.as_ref() == Some(id),
            other => self.is_selected(&other.selection()),
        }
    }

    /// Clears the selection.
    pub fn clear_selection(&mut self, store: &mut ezdit_model::Store) {
        self.selection = None;
        self.selected_clips.clear();
        self.selected_segments.clear();
        self.selection_anchor = None;
        self.selected_blur = None;
        self.marquee = None;
        store.select_clip(None);
    }

    /// Whether `selection` is the current one, individually or as part of the
    /// multi-lane (marquee) segment selection.
    #[must_use]
    pub fn is_selected(&self, selection: &TimelineSelection) -> bool {
        self.selection.as_ref() == Some(selection)
            || self
                .selected_segments
                .iter()
                .any(|segment| &segment.selection() == selection)
    }

    /// Whether a clip is selected, individually or as part of the multi-selection.
    #[must_use]
    pub fn clip_is_selected(&self, clip_id: &ClipId) -> bool {
        self.selected_clips.contains(clip_id)
            || matches!(self.selection, Some(TimelineSelection::Clip(ref id)) if id == clip_id.as_str())
    }

    /// The live marquee box as `[x, y, w, h]` while one is open.
    #[must_use]
    pub fn marquee_bounds(&self) -> Option<[f32; 4]> {
        self.marquee.as_ref().map(Marquee::bounds)
    }

    /// Starts a clip move gesture carrying every selected clip.
    pub fn begin_clip_drag(&mut self, project: &Project, clip_id: &ClipId, track_id: &TrackId) {
        let Some(clip) = project.find_clip(clip_id) else {
            return;
        };
        let members = if self.selected_clips.contains(clip_id) && self.selected_clips.len() > 1 {
            self.selected_clips
                .iter()
                .filter_map(|id| {
                    let track = project.find_track_of_clip(id)?;
                    if track.locked {
                        return None;
                    }
                    let clip = project.find_clip(id)?;
                    Some(ClipMember {
                        clip_id: id.clone(),
                        track_id: track.id.clone(),
                        origin_start: clip.start,
                    })
                })
                .collect()
        } else {
            vec![ClipMember {
                clip_id: clip_id.clone(),
                track_id: track_id.clone(),
                origin_start: clip.start,
            }]
        };
        self.drag = Some(Drag::Clip(ClipDrag {
            original: project.clone(),
            clip_id: clip_id.clone(),
            source_track: track_id.clone(),
            origin_start: clip.start,
            duration: clip.duration,
            pending_track: None,
            pending_start: clip.start,
            members,
        }));
    }

    /// Starts a clip trim gesture.
    pub fn begin_trim(&mut self, project: &Project, clip_id: &ClipId, edge: Edge) {
        self.drag = Some(Drag::Trim(TrimDrag {
            original: project.clone(),
            clip_id: clip_id.clone(),
            edge,
        }));
    }

    /// Starts a fade-pin drag, capturing the fade the pin sits at.
    pub fn begin_fade(
        &mut self,
        project: &Project,
        clip_id: &ClipId,
        edge: Edge,
        origin_fade: f64,
    ) {
        self.drag = Some(Drag::Fade(FadeDrag {
            original: project.clone(),
            clip_id: clip_id.clone(),
            edge,
            origin_fade,
        }));
    }

    /// Starts a lane block move or trim.
    pub fn begin_segment(
        &mut self,
        project: &Project,
        target: SegmentRef,
        edge: Option<Edge>,
        start: f64,
        end_on_timeline: f64,
    ) {
        self.drag = Some(Drag::Segment(SegmentDrag {
            original: project.clone(),
            target,
            edge,
            start,
            end_on_timeline,
        }));
    }

    /// Track that will receive the dragged clip on release.
    #[must_use]
    pub fn pending_drop_track(&self) -> Option<&TrackId> {
        match self.drag.as_ref() {
            Some(Drag::Clip(drag)) => drag.pending_track.as_ref(),
            _ => None,
        }
    }

    /// Ends the current gesture, keeping whatever the store already holds.
    pub fn end_drag(&mut self) {
        self.drag = None;
        self.guide = None;
        self.marquee = None;
    }

    /// Scrub on the ruler: seek and publish immediately.
    pub fn scrub(&mut self, transport: &Transport, x: f64, duration: f64) {
        // Scrubbing returns control to playback paging even after a manual scroll.
        self.auto_follow_playhead = true;
        let time = self.time_at(x).clamp(0.0, duration.max(0.0));
        transport.seek(time);
        self.sync_playhead(time);
        self.drag = Some(Drag::Scrub);
    }

    /// Keeps the playhead in view during playback by paging the scroll offset.
    ///
    /// Returns `true` when this call page-scrolled. That matters beyond the offset
    /// itself: clips are baked into the element tree at build time, so a page must
    /// trigger a view rebuild in the same poll. Without it the clips stay painted at
    /// the old scroll offset while the live playhead teleports back to the left edge —
    /// the playhead appears to loop inside a static viewport while playback continues.
    /// With the rebuild, content and playhead page together and the playhead's
    /// content-relative position only ever advances.
    pub fn follow_playhead(&mut self, time: f64) -> bool {
        if !self.auto_follow_playhead {
            return false;
        }
        let viewport = f64::from(self.viewport_width);
        if !viewport.is_finite() || viewport <= LABEL_WIDTH + 48.0 {
            return false;
        }
        let x = self.x_for_time(time);
        let right = viewport - 48.0;
        if x <= right && x >= LABEL_WIDTH {
            return false;
        }
        let next_scroll = (time_to_x(time, self.pixels_per_second) - 48.0).max(0.0);
        let changed = (next_scroll - self.scroll_left).abs() > 1e-9;
        self.target_scroll_left = next_scroll;
        self.scroll_left = next_scroll;
        self.scroll_velocity = 0.0;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zoomed_state() -> TimelineState {
        let mut state = TimelineState::new();
        state.viewport_width = 900.0;
        state.viewport_height = 200.0;
        state.pixels_per_second = 100.0;
        state.target_pixels_per_second = 100.0;
        state
    }

    #[test]
    fn playhead_is_hidden_left_of_the_track_headers_and_right_of_the_viewport() {
        let mut state = zoomed_state();
        // t=2s at 100px/s with 500px scrolled: x = 176 + 200 - 500 < header width.
        state.scroll_left = 500.0;
        assert_eq!(state.visible_x_for_time(2.0), None);
        state.sync_playhead(2.0);
        assert!(
            !state.playhead_visible(),
            "never drawn over the header column"
        );
        // t=20s: x = 176 + 2000 - 500 = 1676 > viewport width.
        assert_eq!(state.visible_x_for_time(20.0), None);
        state.sync_playhead(20.0);
        assert!(!state.playhead_visible());
        // Inside the content area: visible at its exact (unclamped) x.
        state.scroll_left = 0.0;
        assert_eq!(state.visible_x_for_time(2.0), Some(376.0));
        state.sync_playhead(2.0);
        assert!(state.playhead_visible());
    }

    #[test]
    fn playback_paging_advances_without_looping_or_wrapping() {
        let mut state = zoomed_state();
        let mut last_scroll = state.scroll_left;
        let mut pages = 0usize;
        // 30 s of playback at 100 px/s across a 900 pt viewport (visible span ~7.2 s).
        for step in 0..=600 {
            let time = f64::from(step) * 0.05;
            if state.follow_playhead(time) {
                pages += 1;
            }
            assert!(
                state.scroll_left >= last_scroll - 1e-9,
                "forward playback never scrolls backwards/wraps: {} -> {} at t={time}",
                last_scroll,
                state.scroll_left
            );
            last_scroll = state.scroll_left;
            let x = state.x_for_time(time);
            assert!(
                (LABEL_WIDTH..=900.0).contains(&x),
                "playhead stays inside the track content area at t={time}: x={x}"
            );
            // Content-relative offset only advances; the page jump is a scroll change,
            // not a playhead wrap.
            assert!(time_to_x(time, state.pixels_per_second) >= state.scroll_left - 48.0 - 1e-9);
        }
        assert!(pages >= 2, "paging re-scrolled several times: {pages}");
        assert!(state.scroll_left > 0.0, "the viewport followed playback");
        state.sync_playhead(30.0);
        assert!(
            state.playhead_visible(),
            "still in view after the final page"
        );
    }

    #[test]
    fn manual_horizontal_scroll_disables_following_until_scrub() {
        let mut state = zoomed_state();
        state.scroll_by(-200.0, 0.0, 200.0, 60.0);
        assert!(!state.auto_follow_playhead, "manual scroll takes over");
        let parked = state.scroll_left;
        // Playback at a time far right of the parked viewport must not page-scroll.
        assert!(!state.follow_playhead(59.0));
        assert_eq!(state.scroll_left, parked);
        // Vertical-only scrolling does not disable following.
        let mut vertical = zoomed_state();
        vertical.scroll_by(0.0, 40.0, 500.0, 60.0);
        assert!(vertical.auto_follow_playhead);
        assert!(vertical.follow_playhead(59.0), "paging still active");
        // Scrubbing re-enables following.
        let transport = Transport::default();
        state.scrub(&transport, 400.0, 60.0);
        assert!(state.auto_follow_playhead, "scrub re-enables following");
    }
}
