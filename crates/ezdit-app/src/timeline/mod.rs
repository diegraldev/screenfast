//! The timeline: ruler, playhead, tracks, clips, effects/caption/key lanes.
//!
//! Painted natively with Rune. The playhead is a [`rune::Live`] pair driven by the transport, so
//! playback never rebuilds the element tree; zoom and scroll spring toward their targets in
//! `poll`. Drags are pure edits from [`edit`] wrapped in one store transaction, so a move, trim or
//! cross-track drop is exactly one undo entry.
//!
//! Element keys are stable and drive the headless tests:
//! `timeline`, `timeline/toolbar/*`, `timeline/ruler`, `timeline/lanes`,
//! `timeline/track/<id>`, `timeline/clip/<id>`, `timeline/segment/<kind>/<id>`,
//! `timeline/playhead`, `timeline/snap-guide`.

mod edit;
mod geometry;
mod lanes;
mod paint;
mod state;

use std::collections::HashSet;
use std::sync::Arc;

use ezdit_editor::timeline_math::{RULER_HEIGHT, SNAP_THRESHOLD_PX, TIMELINE_TOOLBAR_HEIGHT};
use ezdit_editor::{
    CROSSFADE_EPSILON, ClipMove, TimeRange, TimelineLaneVisibility, TimelineSelection, TrackLayout,
    TrackLayoutRow, clip_intersects_range, collect_snap_targets, find_crossfades, layout_tracks,
    move_clips, snap_move, snap_time, splittable_clips_at_time, timeline_density,
};
use ezdit_model::{Clip, ClipId, Project, Track, TrackId, TrackKind, ZoomId};
use rune::tok::TextStyle;
use rune::{Color, El, KeyEvent, Phase, col, el, row, text};

use crate::app::App;
use crate::shell;
use crate::theme::{metrics, palette};

use self::state::{Drag as Gesture, Edge, SegmentRef};

pub use self::state::TimelineState;

/// Time spans of every TEXT block (captions first, then keystrokes), in lane order.
pub(crate) fn text_spans(project: &Project) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = project
        .captions
        .iter()
        .map(|caption| (caption.start, caption.end))
        .collect();
    spans.extend(
        project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|chip| (chip.start, chip.end)),
    );
    spans
}

/// Height of the unified TEXT lane for this project: the collapsed add-strip when the lane
/// is collapsed, otherwise packed from the overlapping caption/keystroke spans.
pub(crate) fn text_lane_height_for(project: &Project, layout: &TrackLayout) -> f64 {
    if layout.captions_collapsed {
        layout.captions_height
    } else {
        let (_, rows) = geometry::pack_text_rows(&text_spans(project));
        geometry::text_lane_height(rows)
    }
}

/// Extra height the TEXT lane adds beyond the captions row already in the editor layout.
fn text_extra_height(project: &Project, layout: &TrackLayout) -> f64 {
    text_lane_height_for(project, layout) - layout.captions_height
}

/// Responsive timeline height: fits every lane in the current window until the user
/// manually drags the splitter (see `App::responsive_window`).
#[must_use]
pub fn auto_timeline_height(app: &App, window_height: f32) -> f32 {
    geometry::auto_timeline_height(content_height(app), window_height)
}

/// The timeline panel, ready to mount in the shell.
#[must_use]
pub fn panel(app: &App) -> El {
    if app.collapse.timeline {
        return rail(app);
    }
    let p = palette();
    let mut root = col()
        .key("timeline")
        .w_full()
        .h(app.timeline_h)
        .min_h(0.0)
        .fill(p.panel)
        .clip_rounded(0.0)
        .motion(rune::Spring::NONE)
        .focusable(true)
        .role("region")
        .label("Timeline")
        .on_key(on_key)
        .child(shell::wide_splitter(
            "timeline-splitter",
            false,
            |s: &mut App, phase, dy| s.resize_panel(shell::Panel::Timeline, phase, dy),
        ))
        .child(lanes::toolbar(app))
        .child(lanes::ruler(app))
        .child(body(app));
    if let Some(popover) = lanes::add_menu_popover(app) {
        root = root.child(popover);
    }
    root
}

fn rail(app: &App) -> El {
    let p = palette();
    let _ = app;
    col()
        .key("timeline")
        .w_full()
        .h(metrics::RAIL_W)
        .role("button")
        .label("Expand timeline panel")
        .expanded(false)
        .focusable(true)
        .items_center()
        .justify_center()
        .fill(p.panel)
        .on_press(|s: &mut App| s.toggle_timeline())
        .child(
            text("TIMELINE")
                .font(TextStyle::new(10.0, 560.0).tracking(0.9))
                .color(p.faint),
        )
}

fn body(app: &App) -> El {
    let p = palette();
    let project = app.store.project();
    let density =
        timeline_density(f64::from(app.timeline_h) - TIMELINE_TOOLBAR_HEIGHT - RULER_HEIGHT);
    let metrics = ezdit_editor::density_metrics(density);
    let layout = lane_layout(project, app.timeline.lanes, app.timeline_h);
    let viewport = f64::from(app.timeline.viewport_height).max(1.0);
    let total_content = geometry::content_height(&layout, text_extra_height(project, &layout));
    let scroll_top = geometry::clamp_scroll(app.timeline.scroll_top, total_content, viewport);
    let overscan = 160.0;
    let visible = |top: f64, height: f64| {
        ezdit_editor::is_row_visible(top - scroll_top, height, 0.0, viewport, overscan)
    };

    let mut children = vec![
        el().key("timeline/lanes-bg")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(palette().surface),
    ];

    if visible(layout.effects_top, layout.effects_height) {
        children.push(lanes::effects_lane(app, &layout, scroll_top));
    }
    if visible(layout.video_strip_top, metrics.top_strip) {
        children.push(lanes::strip_lane(
            app,
            "timeline/strip/video",
            "VIDEO",
            layout.video_strip_top - scroll_top,
            metrics.top_strip,
            TrackKind::Video,
        ));
    }
    for row in &layout.rows {
        if !visible(row.top, row.height) {
            continue;
        }
        children.push(lanes::track_lane(app, row, scroll_top));
    }
    if visible(layout.bottom_top, metrics.bottom_strip) {
        children.push(lanes::strip_lane(
            app,
            "timeline/strip/audio",
            "AUDIO",
            layout.bottom_top - scroll_top,
            metrics.bottom_strip,
            TrackKind::Audio,
        ));
    }
    let text_height = text_lane_height_for(project, &layout);
    if visible(layout.captions_top, text_height) {
        children.push(lanes::text_lane(app, &layout, scroll_top));
    }

    // A subtle boundary at the end of the project content makes the right edge unambiguous.
    // `duration()` floors at 1 s, so an empty project would otherwise draw a phantom
    // end marker at t = 1.0 s over bare lanes.
    let duration = project.duration();
    let has_clips = project.clips().next().is_some();
    if has_clips
        && duration > 0.0
        && let Some(x) = app.timeline.visible_x_for_time(duration)
    {
        children.push(
            el().key("timeline/end-marker")
                .absolute(x as f32, 0.0)
                .w(1.0)
                .h_full()
                .fill(palette().line_strong.alpha(0.6)),
        );
    }

    // The marquee rides over the lanes while a rubber-band drag is in flight.
    if let Some([x, y, w, h]) = app.timeline.marquee_bounds() {
        children.push(
            el().key("timeline/marquee")
                .absolute(x, y)
                .w(w.max(1.0))
                .h(h.max(1.0))
                .radius(2.0)
                .fill(p.steel.alpha(0.12))
                .border(1.0, p.steel.alpha(0.6)),
        );
    }

    // The playhead rides over every lane; its translation is a live value. It is only
    // built inside the track content area — when it scrolls out, the live offset parks
    // off-screen (see `TimelineState::sync_playhead`) instead of bleeding over the
    // track-header column on the left.
    if app.timeline.playhead_visible() {
        children.push(
            el().key("timeline/playhead")
                .absolute(0.0, 0.0)
                .w(1.0)
                .h_full()
                .fill(palette().steel)
                .live_offset(app.timeline.playhead()),
        );
    }
    if let Some(guide) = app.timeline.guide
        && let Some(x) = app.timeline.visible_x_for_time(guide)
    {
        children.push(
            el().key("timeline/snap-guide")
                .absolute(x as f32, 0.0)
                .w(1.0)
                .h_full()
                .fill(palette().warning),
        );
    }

    el().key("timeline/lanes")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(palette().surface)
        .clip_rounded(0.0)
        .on_layout(|s: &mut App, rect: [f32; 4]| {
            let content = content_height(s);
            let duration = s.store.project().duration();
            s.timeline.set_viewport(rect[2], rect[3], content, duration);
        })
        .on_wheel(|s: &mut App, event, _| {
            wheel(s, event);
            true
        })
        .on_drag(|s: &mut App, d, tx| lanes_drag(s, d, tx))
        .children(children)
}

fn on_key(app: &mut App, event: &KeyEvent, _tx: &mut rune::Tx) -> bool {
    match &event.key {
        rune::Key::Text(value) if value == "s" && !event.mods.cmd && !event.mods.ctrl => {
            split_at_playhead(app);
            true
        }
        rune::Key::Delete | rune::Key::Backspace => {
            delete_selected(app);
            true
        }
        _ => false,
    }
}

/// Full lane stack height in points (effects, tracks and the unified TEXT lane).
#[must_use]
pub fn content_height(app: &App) -> f64 {
    let project = app.store.project();
    let layout = lane_layout(project, app.timeline.lanes, app.timeline_h);
    geometry::content_height(&layout, text_extra_height(project, &layout))
}

/// The lane stack with every generated SFX track folded into one row.
fn lane_layout(project: &Project, lanes: TimelineLaneVisibility, timeline_h: f32) -> TrackLayout {
    let density = timeline_density(f64::from(timeline_h) - TIMELINE_TOOLBAR_HEIGHT - RULER_HEIGHT);
    let has_effects = project.zooms.as_deref().is_some_and(|z| !z.is_empty())
        || project.blurs.as_deref().is_some_and(|b| !b.is_empty())
        || !project.camera_focus.is_empty();
    let has_text = !project.captions.is_empty()
        || project
            .keystrokes
            .as_deref()
            .is_some_and(|chips| !chips.is_empty());
    let effective = TimelineLaneVisibility {
        effects: if has_effects {
            Some(true)
        } else {
            lanes.effects
        },
        captions: if has_text { Some(true) } else { lanes.captions },
    };
    let layout = layout_tracks(&project.tracks, density, effective);
    // The AUDIO strip heads its group just like VIDEO heads the video group; the
    // editor layout places it after the audio rows, so swap them here.
    geometry::audio_strip_above_audio_rows(geometry::merge_sfx_rows(layout, &project.tracks))
}

/// Shared lane row with a fixed label column and the given block children.
pub(crate) fn lane(_app: &App, key: String, y: f64, height: f64, label: El, blocks: Vec<El>) -> El {
    let p = palette();
    row()
        .key(key.clone())
        .absolute(0.0, y as f32)
        .w_full()
        .h(height as f32)
        .child(
            row()
                .w(state::LABEL_WIDTH as f32)
                .h_full()
                .px(8.0)
                .gap(6.0)
                .items_center()
                .fill(p.surface)
                .border_sides([0.0, 1.0, 0.0, 0.0], p.line)
                .child(label),
        )
        .child(
            el().key(format!("{key}/blocks"))
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .clip_rounded(0.0)
                .children(blocks),
        )
}

// ---------------------------------------------------------------------------------------------
// Handlers

fn wheel(app: &mut App, event: rune::WheelEvent) {
    let duration = app.store.project().duration();
    let content = content_height(app);
    if event.mods.cmd || event.mods.ctrl {
        let factor = (-f64::from(event.dy) * 0.0025).exp();
        app.timeline.zoom_by(factor, Some(event.x), duration);
    } else if event.mods.shift {
        app.timeline
            .scroll_by(f64::from(event.dy), 0.0, content, duration);
    } else {
        app.timeline
            .scroll_by(f64::from(event.dx), f64::from(event.dy), content, duration);
    }
}

fn commit(app: &mut App, label: &'static str, next: Project) {
    let store = &mut app.store;
    if next == *store.project() {
        return;
    }
    store.execute(
        label,
        Box::new(move |project| {
            if *project == next {
                return false;
            }
            *project = next;
            true
        }),
    );
}

/// The clips a split would consider: the current selection, or every clip.
fn split_candidates(app: &App, project: &Project) -> Vec<ClipId> {
    if app.timeline.selected_clips.is_empty() {
        match &app.timeline.selection {
            Some(TimelineSelection::Clip(id)) => vec![ClipId::from(id.clone())],
            _ => project.clips().map(|clip| clip.id.clone()).collect(),
        }
    } else {
        app.timeline.selected_clips.iter().cloned().collect()
    }
}

/// Whether Split has anything to do right now: a candidate clip straddles the playhead.
#[must_use]
pub fn can_split(app: &App) -> bool {
    let project = app.store.project();
    let candidates = split_candidates(app, project);
    !splittable_clips_at_time(project, &candidates, app.transport.time()).is_empty()
}

/// Whether Delete has a selection to remove (clips, a block, or a blur).
#[must_use]
pub fn can_delete(app: &App) -> bool {
    !app.timeline.selected_clips.is_empty()
        || !app.timeline.selected_segments.is_empty()
        || app.timeline.selected_blur.is_some()
        || app.timeline.selection.is_some()
}

/// Splits every selected clip, or every clip under the playhead when nothing is selected.
pub fn split_at_playhead(app: &mut App) {
    let time = app.transport.time();
    let project = app.store.project();
    let candidates = split_candidates(app, project);
    let targets = splittable_clips_at_time(project, &candidates, time);
    if targets.is_empty() {
        app.toast_info("Nothing to split", "Move the playhead over a clip first.");
        return;
    }
    let next = edit::split_at(project, &targets, time);
    commit(app, "Split clips", next);
}

/// Deletes every selected clip and lane block, all in one undo entry.
pub fn delete_selected(app: &mut App) {
    // A marquee multi-selection can hold clips and lane blocks (effects/text)
    // together; they delete as one project edit, hence one undo entry.
    if !app.timeline.selected_clips.is_empty() || !app.timeline.selected_segments.is_empty() {
        let ids: Vec<ClipId> = app.timeline.selected_clips.iter().cloned().collect();
        let segments: Vec<SegmentRef> = app.timeline.selected_segments.iter().cloned().collect();
        let next = edit::delete_items(app.store.project(), &ids, &segments);
        commit(app, "Delete selection", next);
        app.timeline.clear_selection(&mut app.store);
        sync_inspector_selection(app);
        return;
    }
    if let Some(id) = app.timeline.selected_blur.clone() {
        let next = edit::delete_blur(app.store.project(), &id);
        commit(app, "Delete blur", next);
        app.timeline.selected_blur = None;
        sync_inspector_selection(app);
        return;
    }
    let Some(selection) = app.timeline.selection.clone() else {
        return;
    };
    let next = edit::delete_selection(app.store.project(), &selection);
    commit(app, "Delete block", next);
    app.timeline.clear_selection(&mut app.store);
    sync_inspector_selection(app);
}

fn sync_inspector_selection(app: &mut App) {
    app.inspector_ui.selected_zoom = None;
    app.inspector_ui.selected_caption = None;
    app.inspector_ui.selected_keystroke = None;
    app.inspector_ui.selected_camera_focus = None;
    app.inspector_ui.selected_blur = app.timeline.selected_blur.clone();
    app.preview.selected_blur = app.timeline.selected_blur.clone();
    if app.timeline.selected_blur.is_some() {
        app.focus_left_tab();
        return;
    }
    match &app.timeline.selection {
        Some(TimelineSelection::Zoom(id)) => {
            app.inspector_ui.selected_zoom = Some(ZoomId::from(id.as_str()));
        }
        Some(TimelineSelection::Caption(id)) => {
            app.inspector_ui.selected_caption = Some(ezdit_model::CaptionId::from(id.as_str()));
        }
        Some(TimelineSelection::Keystroke(id)) => {
            app.inspector_ui.selected_keystroke = Some(ezdit_model::KeystrokeId::from(id.as_str()));
        }
        Some(TimelineSelection::CameraFocus(id)) => {
            app.inspector_ui.selected_camera_focus =
                Some(ezdit_model::CameraFocusId::from(id.as_str()));
        }
        Some(TimelineSelection::Clip(_)) | Some(TimelineSelection::Blur(_)) | None => {}
    }
    app.focus_left_tab();
}

fn begin_transaction(app: &mut App, label: &'static str) {
    if !app.store.in_transaction() {
        app.store.begin_transaction(label);
    }
}

fn finish_gesture(app: &mut App, cancelled: bool) {
    if cancelled {
        app.store.cancel_transaction();
    } else {
        app.store.commit_transaction();
    }
    app.timeline.end_drag();
}

pub(crate) fn select_clip(app: &mut App, clip_id: &ClipId) {
    app.timeline.select_clip(clip_id, &mut app.store);
    app.inspector_ui.tab = crate::inspector::Tab::Clip;
    sync_inspector_selection(app);
}

pub(crate) fn scrub(app: &mut App, d: &mut rune::Drag) {
    let duration = app.store.project().duration();
    app.timeline.scrub(&app.transport, f64::from(d.x), duration);
    if d.phase == Phase::Up {
        app.timeline.end_drag();
    }
}

/// Rubber-band selection on empty lane space.
fn lanes_drag(app: &mut App, d: &mut rune::Drag, tx: &mut rune::Tx) {
    match d.phase {
        Phase::Down => {
            let x = f64::from(d.x);
            let y = f64::from(d.y);
            // The label column never starts a box; every other empty space in
            // the lanes body does — effects/TEXT/strip lanes, empty space
            // below the tracks and timestamps past the project duration
            // included. A press on a clip or lane block belongs to that
            // block's own gesture instead.
            if x < state::LABEL_WIDTH {
                return;
            }
            if clip_at(app, x, y) || segment_at(app, x, y) {
                return;
            }
            let mods = tx.mods();
            let additive = mods.shift || mods.cmd || mods.ctrl;
            if !additive {
                app.timeline.clear_selection(&mut app.store);
                sync_inspector_selection(app);
            }
            app.timeline.begin_marquee(x, y, additive);
        }
        Phase::Move => {
            if app.timeline.marquee.is_none() {
                return;
            }
            app.timeline.update_marquee(f64::from(d.x), f64::from(d.y));
            marquee_select(app);
        }
        Phase::Up => {
            if app.timeline.marquee.is_some() {
                marquee_select(app);
                app.timeline.end_drag();
            }
        }
    }
}

/// The lane stack scroll offset actually applied by the last view pass.
fn lane_scroll(app: &App, layout: &TrackLayout) -> f64 {
    let viewport = f64::from(app.timeline.viewport_height).max(1.0);
    geometry::clamp_scroll(
        app.timeline.scroll_top,
        geometry::content_height(layout, text_extra_height(app.store.project(), layout)),
        viewport,
    )
}

/// The layout row that owns a track, folding every SFX track into the merged SFX row.
fn row_for<'a>(
    layout: &'a TrackLayout,
    tracks: &[Track],
    track: &Track,
) -> Option<&'a TrackLayoutRow> {
    layout
        .rows
        .iter()
        .find(|row| row.track_id == track.id)
        .or_else(|| {
            if geometry::is_sfx_track(track) {
                layout.rows.iter().find(|row| {
                    tracks
                        .iter()
                        .any(|other| other.id == row.track_id && geometry::is_sfx_track(other))
                })
            } else {
                None
            }
        })
}

/// Whether a lane block (zoom, blur, camera focus, caption or keystroke)
/// covers `(x, y)` in lane coordinates. Presses there belong to the block's
/// own move/trim gesture, so they must not start a marquee.
fn segment_at(app: &App, x: f64, y: f64) -> bool {
    let project = app.store.project();
    let layout = lane_layout(project, app.timeline.lanes, app.timeline_h);
    let scroll = lane_scroll(app, &layout);
    let block_hit = |start: f64, end: f64| {
        let (offset, width) = block_span(app, start, end);
        let left = state::LABEL_WIDTH + f64::from(offset);
        x >= left && x <= left + f64::from(width)
    };

    // Effects lane blocks fill their lane (3pt inset, like clip blocks).
    let effects_top = layout.effects_top - scroll;
    if !layout.effects_collapsed
        && y >= effects_top + 2.0
        && y < effects_top + layout.effects_height - 2.0
    {
        let zooms = project.zooms.as_deref().unwrap_or_default();
        if zooms.iter().any(|zoom| block_hit(zoom.start, zoom.end)) {
            return true;
        }
        let blurs = project.blurs.as_deref().unwrap_or_default();
        if blurs
            .iter()
            .any(|blur| block_hit(blur.start, blur.start + blur.duration))
        {
            return true;
        }
        if project
            .camera_focus
            .iter()
            .any(|segment| block_hit(segment.start, segment.end))
        {
            return true;
        }
    }

    // Unified TEXT lane pills sit in packed sub-rows inside the lane.
    let text_height = text_lane_height_for(project, &layout);
    let text_top = layout.captions_top - scroll;
    if !layout.captions_collapsed && y >= text_top && y < text_top + text_height {
        let (rows, row_count) = geometry::pack_text_rows(&text_spans(project));
        for (index, caption) in project.captions.iter().enumerate() {
            let (pill_y, pill_h) = geometry::text_pill_rect(rows[index], row_count, text_height);
            if y >= text_top + pill_y
                && y < text_top + pill_y + pill_h
                && block_hit(caption.start, caption.end)
            {
                return true;
            }
        }
        let keystroke_offset = project.captions.len();
        for (index, chip) in project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let (pill_y, pill_h) =
                geometry::text_pill_rect(rows[keystroke_offset + index], row_count, text_height);
            if y >= text_top + pill_y
                && y < text_top + pill_y + pill_h
                && block_hit(chip.start, chip.end)
            {
                return true;
            }
        }
    }
    false
}

/// Whether a clip block covers `(x, y)` in lane coordinates.
fn clip_at(app: &App, x: f64, y: f64) -> bool {
    let project = app.store.project();
    let layout = lane_layout(project, app.timeline.lanes, app.timeline_h);
    let scroll = lane_scroll(app, &layout);
    for track in &project.tracks {
        let Some(row) = row_for(&layout, &project.tracks, track) else {
            continue;
        };
        let top = row.top - scroll;
        if y < top + 3.0 || y > top + row.height - 3.0 {
            continue;
        }
        for clip in &track.clips {
            let (offset, width) = block_span(app, clip.start, clip.start + clip.duration);
            let left = state::LABEL_WIDTH + f64::from(offset);
            if x >= left && x <= left + f64::from(width) {
                return true;
            }
        }
    }
    false
}

/// Selects every item whose time span and lane intersect the live box: clips on
/// the video/audio tracks, effects blocks (zoom, blur, camera focus) on the
/// effects lane, and text blocks (captions, keystrokes) on the text lane.
fn marquee_select(app: &mut App) {
    let Some(marquee) = app.timeline.marquee.clone() else {
        return;
    };
    let [x, y, w, h] = marquee.bounds();
    let x0 = f64::from(x).max(state::LABEL_WIDTH);
    let x1 = (f64::from(x) + f64::from(w)).max(x0);
    let y0 = f64::from(y);
    let y1 = f64::from(y) + f64::from(h);
    let a = app.timeline.time_at(x0);
    let b = app.timeline.time_at(x1);
    let range = TimeRange {
        start: a.min(b),
        end: a.max(b),
    };
    let mut ids = Vec::new();
    let mut segments: Vec<SegmentRef> = Vec::new();
    {
        let project = app.store.project();
        let layout = lane_layout(project, app.timeline.lanes, app.timeline_h);
        let scroll = lane_scroll(app, &layout);
        for track in &project.tracks {
            let Some(row) = row_for(&layout, &project.tracks, track) else {
                continue;
            };
            let top = row.top - scroll;
            if top + row.height < y0 || top > y1 {
                continue;
            }
            for clip in &track.clips {
                if clip_intersects_range(clip.start, clip.duration, range) {
                    ids.push(clip.id.clone());
                }
            }
        }
        // Effects lane: zoom, blur and camera-focus blocks fill the lane, so a
        // vertical overlap with the lane catches every block in the time range.
        if !layout.effects_collapsed {
            let top = layout.effects_top - scroll;
            if !(top + layout.effects_height < y0 || top > y1) {
                for zoom in project.zooms.as_deref().unwrap_or_default() {
                    if clip_intersects_range(zoom.start, zoom.end - zoom.start, range) {
                        segments.push(SegmentRef::Zoom(zoom.id.clone()));
                    }
                }
                for blur in project.blurs.as_deref().unwrap_or_default() {
                    if clip_intersects_range(blur.start, blur.duration, range) {
                        segments.push(SegmentRef::Blur(blur.id.clone()));
                    }
                }
                for segment in &project.camera_focus {
                    if clip_intersects_range(segment.start, segment.end - segment.start, range) {
                        segments.push(SegmentRef::CameraFocus(segment.id.clone()));
                    }
                }
            }
        }
        // Text lane: captions and keystrokes sit in packed sub-rows, so each
        // pill is tested against the box individually, like `segment_at`.
        if !layout.captions_collapsed {
            let text_height = text_lane_height_for(project, &layout);
            let text_top = layout.captions_top - scroll;
            if !(text_top + text_height < y0 || text_top > y1) {
                let (rows, row_count) = geometry::pack_text_rows(&text_spans(project));
                let pill_intersects = |pill_top: f64, pill_height: f64| {
                    !(pill_top + pill_height < y0 || pill_top > y1)
                };
                for (index, caption) in project.captions.iter().enumerate() {
                    let (pill_y, pill_h) =
                        geometry::text_pill_rect(rows[index], row_count, text_height);
                    if pill_intersects(text_top + pill_y, pill_h)
                        && clip_intersects_range(caption.start, caption.end - caption.start, range)
                    {
                        segments.push(SegmentRef::Caption(caption.id.clone()));
                    }
                }
                let keystroke_offset = project.captions.len();
                for (index, chip) in project
                    .keystrokes
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                {
                    let (pill_y, pill_h) = geometry::text_pill_rect(
                        rows[keystroke_offset + index],
                        row_count,
                        text_height,
                    );
                    if pill_intersects(text_top + pill_y, pill_h)
                        && clip_intersects_range(chip.start, chip.end - chip.start, range)
                    {
                        segments.push(SegmentRef::Keystroke(chip.id.clone()));
                    }
                }
            }
        }
    }
    app.timeline.apply_marquee(ids, segments, &mut app.store);
    sync_inspector_selection(app);
}

fn clip_drag(
    app: &mut App,
    d: &mut rune::Drag,
    tx: &mut rune::Tx,
    clip_id: &ClipId,
    track_id: &TrackId,
) {
    match d.phase {
        Phase::Down => {
            let mods = tx.mods();
            if mods.cmd || mods.ctrl {
                // Ctrl / Cmd click toggles this clip without starting a move.
                app.timeline.toggle_clip(clip_id, &mut app.store);
                sync_inspector_selection(app);
                return;
            }
            if mods.shift {
                // Shift click extends the selection from the last anchor.
                let project = app.store.project_arc();
                app.timeline
                    .select_clip_range(&project, clip_id, &mut app.store);
                sync_inspector_selection(app);
                return;
            }
            // Dragging a clip that is already part of a multi-selection keeps the whole set.
            let keep_multi = app.timeline.selected_clips.contains(clip_id)
                && app.timeline.selected_clips.len() > 1;
            if !keep_multi {
                select_clip(app, clip_id);
            }
            let edge = if d.w > 18.0 && d.x <= 7.0 {
                Some(Edge::Start)
            } else if d.w > 18.0 && d.x >= d.w - 7.0 {
                Some(Edge::End)
            } else {
                None
            };
            if let Some(edge) = edge {
                app.timeline.begin_trim(app.store.project(), clip_id, edge);
                begin_transaction(app, "Trim clip");
            } else {
                app.timeline
                    .begin_clip_drag(app.store.project(), clip_id, track_id);
                begin_transaction(app, "Move clip");
            }
        }
        Phase::Move => match app.timeline.drag {
            Some(Gesture::Trim(_)) => trim_move(app, d),
            Some(Gesture::Clip(_)) => clip_move(app, d),
            _ => {}
        },
        Phase::Up => {
            apply_pending_drop(app);
            finish_gesture(app, d.escaped())
        }
    }
}

fn apply_pending_drop(app: &mut App) {
    let pending = match app.timeline.drag.as_ref() {
        Some(Gesture::Clip(drag)) => drag.pending_track.clone().map(|track| {
            (
                drag.original.clone(),
                drag.clip_id.clone(),
                track,
                drag.pending_start,
            )
        }),
        _ => None,
    };
    if let Some((original, clip_id, track, start)) = pending {
        let next = move_clips(
            &original,
            &[ClipMove {
                clip_id,
                track_id: Some(track),
                start,
            }],
        );
        commit(app, "Move clip", next);
    }
}

fn clip_move(app: &mut App, d: &mut rune::Drag) {
    let time = app.transport.time();
    let (next, guide, target, start, multi) = {
        let Some(Gesture::Clip(drag)) = app.timeline.drag.as_ref() else {
            return;
        };
        let pps = app.timeline.pixels_per_second.max(1.0);
        let multi = drag.members.len() > 1;
        let layout = lane_layout(&drag.original, app.timeline.lanes, app.timeline_h);
        let source_kind = drag
            .original
            .tracks
            .iter()
            .find(|track| track.id == drag.source_track)
            .map(|track| track.kind);
        let source_row = layout
            .rows
            .iter()
            .find(|row| row.track_id == drag.source_track);
        let center = source_row.map_or(0.0, |row| row.top + row.height * 0.5) + f64::from(d.dy);
        // A multi-clip drag keeps every clip on its own track; a single drag may change tracks.
        let target = if multi {
            drag.source_track.clone()
        } else {
            layout
                .rows
                .iter()
                .find(|row| {
                    center >= row.top
                        && center < row.top + row.height
                        && Some(row.kind) == source_kind
                        && !drag
                            .original
                            .tracks
                            .iter()
                            .any(|track| track.id == row.track_id && track.locked)
                })
                .map_or_else(|| drag.source_track.clone(), |row| row.track_id.clone())
        };

        let raw = drag.origin_start + f64::from(d.dx) / pps;
        let (start, guide) = if app.timeline.snapping {
            let excluded: HashSet<ClipId> =
                drag.members.iter().map(|m| m.clip_id.clone()).collect();
            let targets = collect_snap_targets(&drag.original, &excluded, time);
            let snapped = snap_move(raw, drag.duration, &targets, SNAP_THRESHOLD_PX / pps, None);
            (snapped.start, snapped.guide)
        } else {
            (raw.max(0.0), None)
        };
        let same_track = multi || target == drag.source_track;
        let next = if same_track {
            let delta = start - drag.origin_start;
            let moves: Vec<ClipMove> = if multi {
                drag.members
                    .iter()
                    .map(|member| ClipMove {
                        clip_id: member.clip_id.clone(),
                        track_id: Some(member.track_id.clone()),
                        start: (member.origin_start + delta).max(0.0),
                    })
                    .collect()
            } else {
                vec![ClipMove {
                    clip_id: drag.clip_id.clone(),
                    track_id: Some(target.clone()),
                    start,
                }]
            };
            move_clips(&drag.original, &moves)
        } else {
            drag.original.clone()
        };
        (next, guide, target, start, multi)
    };
    let cross_track =
        !multi
            && app.timeline.drag.as_ref().is_some_and(
                |drag| matches!(drag, Gesture::Clip(clip) if clip.source_track != target),
            );
    if cross_track {
        if let Some(Gesture::Clip(drag)) = app.timeline.drag.as_mut() {
            drag.pending_track = Some(target);
            drag.pending_start = start;
        }
    } else {
        commit(app, "Move clip", next);
    }
    app.timeline.guide = guide;
}

fn trim_move(app: &mut App, d: &mut rune::Drag) {
    let time = app.transport.time();
    let (next, guide) = {
        let Some(Gesture::Trim(drag)) = app.timeline.drag.as_ref() else {
            return;
        };
        let Some(clip) = drag.original.find_clip(&drag.clip_id) else {
            return;
        };
        let pps = app.timeline.pixels_per_second.max(1.0);
        let origin = match drag.edge {
            Edge::Start => clip.start,
            Edge::End => clip.start + clip.duration,
        };
        let raw = (origin + f64::from(d.dx) / pps).max(0.0);
        let excluded: HashSet<ClipId> = [drag.clip_id.clone()].into_iter().collect();
        let targets = collect_snap_targets(&drag.original, &excluded, time);
        let snapped = if app.timeline.snapping {
            snap_time(
                raw,
                &targets,
                SNAP_THRESHOLD_PX / pps,
                Some(ezdit_editor::tick_interval(pps)),
            )
        } else {
            ezdit_editor::SnapResult {
                time: raw,
                target: None,
            }
        };
        let next = edit::trim_clip(&drag.original, &drag.clip_id, drag.edge, snapped.time);
        (next, snapped.target.map(|target| target.time))
    };
    commit(app, "Trim clip", next);
    app.timeline.guide = guide;
}

/// Dragging a fade pin: the pin element owns the gesture, so it wins over the clip's own
/// move/trim handling only inside its hitbox at the clip's top corners.
fn fade_drag(app: &mut App, d: &mut rune::Drag, clip_id: &ClipId, edge: Edge) {
    match d.phase {
        Phase::Down => {
            select_clip(app, clip_id);
            let origin_fade =
                app.store
                    .project()
                    .find_clip(clip_id)
                    .map_or(0.0, |clip| match edge {
                        Edge::Start => edit::clip_fades(clip).0,
                        Edge::End => edit::clip_fades(clip).1,
                    });
            app.timeline
                .begin_fade(app.store.project(), clip_id, edge, origin_fade);
            begin_transaction(app, "Fade clip");
        }
        Phase::Move => {
            let Some(Gesture::Fade(drag)) = app.timeline.drag.as_ref() else {
                return;
            };
            let pps = app.timeline.pixels_per_second.max(1.0);
            let raw = geometry::fade_drag_value(drag.origin_fade, d.dx, pps, edge == Edge::Start);
            let next = edit::set_clip_fade(&drag.original, clip_id, edge, raw);
            commit(app, "Fade clip", next);
        }
        Phase::Up => finish_gesture(app, d.escaped()),
    }
}

pub(crate) fn segment_drag(
    app: &mut App,
    d: &mut rune::Drag,
    target: &SegmentRef,
    edge: Option<Edge>,
) {
    match d.phase {
        Phase::Down => {
            app.timeline.select_segment(target, &mut app.store);
            sync_inspector_selection(app);
            let (start, end) =
                edit::segment_bounds(app.store.project(), target).unwrap_or((0.0, 0.0));
            app.timeline
                .begin_segment(app.store.project(), target.clone(), edge, start, end);
            begin_transaction(app, "Edit block");
        }
        Phase::Move => {
            let time = app.transport.time();
            let (next, guide) = {
                let Some(Gesture::Segment(drag)) = app.timeline.drag.as_ref() else {
                    return;
                };
                let pps = app.timeline.pixels_per_second.max(1.0);
                let raw = match drag.edge {
                    Some(Edge::Start) => drag.start + f64::from(d.dx) / pps,
                    Some(Edge::End) => drag.end_on_timeline + f64::from(d.dx) / pps,
                    None => drag.start + f64::from(d.dx) / pps,
                };
                let excluded = HashSet::new();
                let targets = collect_snap_targets(&drag.original, &excluded, time);
                let snapped = if app.timeline.snapping {
                    snap_time(
                        raw.max(0.0),
                        &targets,
                        SNAP_THRESHOLD_PX / pps,
                        Some(ezdit_editor::tick_interval(pps)),
                    )
                } else {
                    ezdit_editor::SnapResult {
                        time: raw.max(0.0),
                        target: None,
                    }
                };
                let next = match drag.edge {
                    Some(edge) => {
                        edit::trim_segment(&drag.original, &drag.target, edge, snapped.time)
                    }
                    None => edit::move_segment(&drag.original, &drag.target, snapped.time),
                };
                (next, snapped.target.map(|target| target.time))
            };
            commit(app, "Edit block", next);
            app.timeline.guide = guide;
        }
        Phase::Up => finish_gesture(app, d.escaped()),
    }
}

/// Direction used by lane label controls.
pub(crate) fn toggle_mute(app: &mut App, track_id: &TrackId) {
    let muted = app
        .store
        .project()
        .tracks
        .iter()
        .find(|track| &track.id == track_id)
        .is_some_and(|track| track.muted);
    let next = edit::set_track_muted(app.store.project(), track_id, !muted);
    commit(app, "Mute track", next);
}

/// Mutes or unmutes every generated SFX track from the unified lane header.
pub(crate) fn toggle_sfx_mute(app: &mut App) {
    let muted = app
        .store
        .project()
        .tracks
        .iter()
        .filter(|track| geometry::is_sfx_track(track))
        .all(|track| track.muted);
    let next = edit::set_sfx_muted(app.store.project(), !muted);
    commit(app, "Mute SFX", next);
}

/// Locks or unlocks every generated SFX track from the unified lane header.
pub(crate) fn toggle_sfx_lock(app: &mut App) {
    let locked = app
        .store
        .project()
        .tracks
        .iter()
        .filter(|track| geometry::is_sfx_track(track))
        .all(|track| track.locked);
    let next = edit::set_sfx_locked(app.store.project(), !locked);
    commit(app, "Lock SFX", next);
}

/// Locks or unlocks a track.
pub(crate) fn toggle_lock(app: &mut App, track_id: &TrackId) {
    let locked = app
        .store
        .project()
        .tracks
        .iter()
        .find(|track| &track.id == track_id)
        .is_some_and(|track| track.locked);
    let next = edit::set_track_locked(app.store.project(), track_id, !locked);
    commit(app, "Lock track", next);
}

pub(crate) fn add_zoom(app: &mut App) {
    let time = app.transport.time();
    let (next, id) = edit::insert_zoom_at(app.store.project(), time);
    commit(app, "Add zoom", next);
    app.timeline
        .select_segment(&SegmentRef::Zoom(id), &mut app.store);
    sync_inspector_selection(app);
}

pub(crate) fn add_camera_focus(app: &mut App) {
    let time = app.transport.time();
    let (next, id) = edit::insert_camera_focus_at(app.store.project(), time);
    commit(app, "Add camera fullscreen", next);
    app.timeline
        .select_segment(&SegmentRef::CameraFocus(id), &mut app.store);
    sync_inspector_selection(app);
}

pub(crate) fn add_blur(app: &mut App) {
    let time = app.transport.time();
    let (next, id) = edit::insert_blur_at(app.store.project(), time);
    commit(app, "Add blur", next);
    app.timeline
        .select_segment(&SegmentRef::Blur(id), &mut app.store);
    sync_inspector_selection(app);
}

pub(crate) fn add_caption(app: &mut App) {
    let time = app.transport.time();
    let (next, id) = edit::insert_caption_at(app.store.project(), time);
    commit(app, "Add caption", next);
    app.timeline
        .select_segment(&SegmentRef::Caption(id), &mut app.store);
    sync_inspector_selection(app);
}

pub(crate) fn add_keystroke(app: &mut App) {
    let time = app.transport.time();
    let (next, id) = edit::insert_keystroke_at(app.store.project(), time);
    commit(app, "Add keystroke", next);
    app.timeline
        .select_segment(&SegmentRef::Keystroke(id), &mut app.store);
    sync_inspector_selection(app);
}

pub(crate) fn add_track(app: &mut App, kind: TrackKind) {
    let next = ezdit_editor::ops::add_track(app.store.project(), kind, None);
    commit(app, "Add track", next);
}

/// Shared block width in points for a start and end time.
pub(crate) fn block_span(app: &App, start: f64, end: f64) -> (f32, f32) {
    let pps = app.timeline.pixels_per_second.max(1.0);
    let x = ezdit_editor::time_to_x(start, pps) - app.timeline.scroll_left;
    let width = ((end - start) * pps).max(2.0);
    (x as f32, width as f32)
}

/// Renders fade and crossfade seams for a video track.
pub(crate) fn crossfade_marks(app: &App, track: &Track, height: f64) -> Vec<El> {
    if track.kind != TrackKind::Video {
        return Vec::new();
    }
    find_crossfades(&track.clips, CROSSFADE_EPSILON)
        .into_iter()
        .map(|mark| {
            el().key(format!("timeline/crossfade/{}", mark.left_clip_id))
                .absolute(app.timeline.x_for_time(mark.time) as f32 - 4.0, 3.0)
                .size(8.0, (height - 6.0) as f32)
                .radius(2.0)
                .fill(palette().steel.alpha(0.22))
        })
        .collect()
}

/// The `(bed, accent)` colour pair for `track` within `project`.
///
/// Colour follows the track, not the clip kind: the n-th video track cycles cobalt blue →
/// emerald → cyan → indigo and the n-th audio track cycles violet → amber → coral → lime, so
/// adjacent tracks never share a hue. Generated SFX tracks take the fuchsia SFX pair. A track
/// that is not in the project falls back to the first colour of its kind.
#[must_use]
pub fn track_colors(project: &Project, track: &Track) -> (Color, Color) {
    if geometry::is_sfx_track(track) {
        return crate::theme::sfx_color();
    }
    let index = project
        .tracks
        .iter()
        .filter(|candidate| candidate.kind == track.kind && !geometry::is_sfx_track(candidate))
        .position(|candidate| candidate.id == track.id)
        .unwrap_or(0);
    match track.kind {
        TrackKind::Video => crate::theme::video_track_color(index),
        TrackKind::Audio => crate::theme::audio_track_color(index),
    }
}

/// The clip colour pair `(bed, accent)` for a kind.
///
/// Kept for kind-only callers: the timeline itself colours clips by track (see
/// [`track_colors`]), so two video tracks never collapse onto one hue.
#[must_use]
pub fn clip_colors(kind: ezdit_model::ClipKind) -> (Color, Color) {
    let p = palette();
    match kind {
        ezdit_model::ClipKind::Screen | ezdit_model::ClipKind::Video => {
            (p.lane_screen, p.accent_screen)
        }
        ezdit_model::ClipKind::Webcam => (p.lane_webcam, p.accent_webcam),
        ezdit_model::ClipKind::Image => (p.lane_caption, p.accent_caption),
        ezdit_model::ClipKind::Audio => (p.lane_audio, p.accent_audio),
    }
}

/// The tile label used by lane headers.
#[must_use]
pub fn tile_label(label: &str) -> El {
    text(label.to_owned())
        .font(TextStyle::new(9.5, 600.0).tracking(0.8))
        .color(palette().faint)
        .truncate()
}

/// A small labelled lane action (plus, add track) used by the lane headers.
pub(crate) fn lane_action(
    label: &'static str,
    glyph: &'static rune::text::Icon,
    help: &'static str,
    on_press: impl Fn(&mut App) + 'static,
) -> El {
    let p = palette();
    row()
        .role("button")
        .label(label)
        .help(help)
        .focusable(true)
        .h(18.0)
        .px(4.0)
        .gap(3.0)
        .radius(4.0)
        .items_center()
        .hover_fill(p.raised)
        .on_press(move |s: &mut App| on_press(s))
        .child(rune::icon(glyph, 11.0).color(p.ghost))
}

/// One circular fade pin at a clip's top corner. The pin owns its drag gesture, so it wins
/// hit-testing over the clip's move/trim handling inside its own hitbox only. Lit solid when
/// the clip is selected or the fade is non-zero; a faint handle otherwise, brightening on hover.
fn fade_pin(clip_id: &ClipId, edge: Edge, center_x: f32, accent: Color, strong: bool) -> El {
    let (slug, label, help) = match edge {
        Edge::Start => ("fade-in", "Fade-in handle", "Drag to adjust the fade-in"),
        Edge::End => ("fade-out", "Fade-out handle", "Drag to adjust the fade-out"),
    };
    let pin_id = clip_id.clone();
    el().key(format!("timeline/clip/{clip_id}/{slug}"))
        .absolute(
            center_x - geometry::FADE_PIN_SIZE * 0.5,
            geometry::FADE_PIN_TOP,
        )
        .size(geometry::FADE_PIN_SIZE, geometry::FADE_PIN_SIZE)
        .radius(geometry::FADE_PIN_SIZE * 0.5)
        .items_center()
        .justify_center()
        .fill(if strong { accent } else { accent.alpha(0.3) })
        .border(1.5, Color::WHITE.alpha(if strong { 0.9 } else { 0.45 }))
        .hover_fill(accent)
        .cursor(rune::Cursor::ResizeEw)
        .hit()
        .label(label)
        .help(help)
        .on_drag(move |s: &mut App, d, _| fade_drag(s, d, &pin_id, edge))
        .child(
            el().size(4.0, 4.0)
                .radius(2.0)
                .fill(Color::WHITE.alpha(0.9)),
        )
}

/// The embedded-audio peaks for a clip tile, sliced to the clip's source
/// window, plus the translucent tint to paint them with.
///
/// Only clips whose asset carries audio (`has_audio`) get a graph — screen
/// and webcam recordings with muxed system/mic audio included — and only
/// once the waveform worker in `App` has produced peaks. A muted clip (or a
/// muted track) dims the graph further.
fn embedded_waveform(app: &App, track: &Track, clip: &Clip) -> Option<(Arc<Vec<f64>>, Color)> {
    if clip.kind == ezdit_model::ClipKind::Image {
        return None;
    }
    let media_id = clip.media_id.as_ref()?;
    let project = app.store.project();
    let asset = project
        .assets
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|asset| &asset.id == media_id)?;
    if !asset.metadata.has_audio {
        return None;
    }
    let peaks = app.waveform_peaks(media_id)?;
    if peaks.is_empty() {
        return None;
    }
    let sliced: Arc<Vec<f64>> = if asset.metadata.duration.is_finite()
        && asset.metadata.duration > 0.0
    {
        let from = (clip.source_in.max(0.0) / asset.metadata.duration * peaks.len() as f64).floor()
            as usize;
        let to = (((clip.source_in + clip.duration).max(clip.source_in) / asset.metadata.duration)
            * peaks.len() as f64)
            .ceil() as usize;
        let from = from.min(peaks.len());
        let to = to.clamp(from + 1, peaks.len());
        Arc::new(peaks[from..to].to_vec())
    } else {
        peaks
    };
    if sliced.is_empty() {
        return None;
    }
    let (_, accent) = track_colors(project, track);
    let muted = clip.muted || track.muted;
    let color = accent.alpha(if muted { 0.22 } else { 0.55 });
    Some((sliced, color))
}

/// A clip on a track: a clean solid block with a subtle border, name and duration.
pub(crate) fn clip_view(app: &App, track: &Track, clip: &Clip, height: f64) -> El {
    let p = palette();
    let (x, width) = block_span(app, clip.start, clip.start + clip.duration);
    let selected = app.timeline.clip_is_selected(&clip.id);
    let (lane, accent) = track_colors(app.store.project(), track);
    let glyph = match clip.kind {
        ezdit_model::ClipKind::Screen => &crate::icons::Monitor,
        ezdit_model::ClipKind::Webcam => &crate::icons::Video,
        ezdit_model::ClipKind::Video => &crate::icons::Film,
        ezdit_model::ClipKind::Image => &crate::icons::Image,
        ezdit_model::ClipKind::Audio => &crate::icons::Music,
    };
    let clip_id = clip.id.clone();
    let track_id = track.id.clone();
    let duration_label = ezdit_editor::format_duration(clip.duration);
    let body_height = (height - 6.0).max(8.0);
    let mut block = el()
        .key(format!("timeline/clip/{}", clip.id))
        .absolute(x, 3.0)
        .w(width)
        .h(body_height as f32)
        .radius(5.0)
        .clip_rounded(5.0)
        .fill(lane)
        .border(1.0, if selected { accent } else { accent.alpha(0.7) })
        .role("button")
        .label(format!("{} clip, {duration_label}", clip.name))
        .focusable(true)
        .on_drag(move |s: &mut App, d, tx| clip_drag(s, d, tx, &clip_id, &track_id))
        .child(el().absolute(0.0, 0.0).w(3.0).h_full().fill(accent))
        .child(
            row()
                .absolute(8.0, 0.0)
                .w((width - 12.0).max(0.0))
                .h_full()
                .gap(4.0)
                .items_center()
                .child(
                    el().size(14.0, 14.0)
                        .radius(3.0)
                        .items_center()
                        .justify_center()
                        .fill(accent.alpha(0.22))
                        .child(rune::icon(glyph, 9.0).color(accent)),
                )
                .child(
                    text(clip.name.clone())
                        .font(TextStyle::new(9.5, 520.0))
                        .color(p.ink)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(duration_label)
                        .font(TextStyle::new(8.5, 460.0).mono())
                        .color(p.muted)
                        .truncate(),
                ),
        );
    // Embedded-audio waveform along the bottom ~42% of the tile, so speech
    // and sound inside a screen/webcam recording stay visible without a
    // separate audio lane. It paints under the name row and the pins.
    if let Some((peaks, waveform_color)) = embedded_waveform(app, track, clip) {
        let strip_height = (body_height as f32 * 0.42).max(4.0);
        let strip_top = (body_height as f32 - strip_height).max(0.0);
        let waveform_key = format!("timeline/clip/{}/waveform", clip.id);
        block = block.child(
            rune::canvas_with(move |size, _| {
                paint::waveform_shape(size[0], size[1], &peaks, waveform_color)
            })
            .key(waveform_key)
            .absolute(0.0, strip_top)
            .w_full()
            .h(strip_height),
        );
    }
    // Fade envelope + draggable pins (video and audio clips). The pin hitbox is only the
    // pin circle at the top corners, so trimming and moving the clip stay effortless.
    let (fade_in_s, fade_out_s) = edit::clip_fades(clip);
    let pps = app.timeline.pixels_per_second.max(1.0);
    let (fade_in_px, fade_out_px) = (fade_in_s * pps, fade_out_s * pps);
    if fade_in_s > 0.001 || fade_out_s > 0.001 {
        let ramp_fill = Color::BLACK.alpha(0.38);
        let curve_line = Color::WHITE.alpha(0.85);
        let curve_key = format!("timeline/clip/{}/fade-curve", clip.id);
        block = block.child(
            rune::canvas_with(move |size, _| {
                paint::fade_shape(
                    size[0],
                    size[1],
                    fade_in_px,
                    fade_out_px,
                    ramp_fill,
                    curve_line,
                )
            })
            .key(curve_key)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full(),
        );
    }
    if width >= 24.0 {
        let (in_x, out_x) = geometry::fade_pin_centers(width, fade_in_px, fade_out_px);
        block = block.child(fade_pin(
            &clip.id,
            Edge::Start,
            in_x,
            accent,
            selected || fade_in_s > 0.001,
        ));
        block = block.child(fade_pin(
            &clip.id,
            Edge::End,
            out_x,
            accent,
            selected || fade_out_s > 0.001,
        ));
    }
    if selected {
        block.shadow(6.0, 14.0, accent.alpha(0.45))
    } else {
        block
    }
}

/// A lane block (zoom, caption, keystroke, blur) with move and trim gestures.
pub(crate) fn segment_view(
    app: &App,
    target: &SegmentRef,
    start: f64,
    end: f64,
    title: String,
    colors: (Color, Color),
    height: f64,
) -> El {
    segment_view_at(
        app,
        target,
        start,
        end,
        title,
        colors,
        (3.0, (height - 6.0).max(10.0)),
    )
}

/// [`segment_view`] placed at an explicit sub-row offset inside its lane (the unified TEXT
/// lane packs captions and keystrokes into sub-rows with [`geometry::text_pill_rect`]).
pub(crate) fn segment_view_at(
    app: &App,
    target: &SegmentRef,
    start: f64,
    end: f64,
    title: String,
    colors: (Color, Color),
    rect: (f64, f64),
) -> El {
    let (y, pill_height) = rect;
    let (bed, tone) = colors;
    let p = palette();
    let (x, width) = block_span(app, start, end);
    let selected = app.timeline.segment_is_selected(target);
    let key = format!("timeline/segment/{}/{}", target.kind(), target.id());
    let target_for_body = target.clone();
    let target_for_start = target.clone();
    let target_for_end = target.clone();
    let mut block = el().key(key)
        .absolute(x, y as f32)
        .w(width)
        .h(pill_height.max(10.0) as f32)
        .radius(4.0)
        .clip_rounded(4.0)
        // The block sits on its own dark bed, so ink text stays crisp; selection lifts the
        // bed slightly toward the accent and takes the full-strength border plus a shadow.
        .fill(if selected { bed.mix(tone, 0.15) } else { bed })
        .border(1.0, if selected { tone } else { tone.alpha(0.65) })
        .role("button")
        .label(title.clone())
        .focusable(true)
        .on_drag(move |s: &mut App, d, _| segment_drag(s, d, &target_for_body, None))
        .child(el().absolute(0.0, 0.0).w(3.0).h_full().fill(tone))
        .child(
            row()
                .absolute(7.0, 0.0)
                .w((width - 13.0).max(0.0))
                .h_full()
                .gap(4.0)
                .items_center()
                .child(el().size(5.0, 5.0).radius(3.0).fill(tone))
                .child(
                    text(title)
                        .font(TextStyle::new(9.0, 520.0))
                        .color(p.ink)
                        .truncate(),
                ),
        )
        .child(
            el().absolute(0.0, 0.0)
                .w(5.0)
                .h_full()
                .hit()
                .cursor(rune::Cursor::ResizeEw)
                .fill(Color::default())
                .hover_fill(p.steel.alpha(0.6))
                .on_drag(move |s: &mut App, d, _| {
                    segment_drag(s, d, &target_for_start, Some(Edge::Start))
                }),
        )
        .child(
            el().absolute((width - 5.0).max(0.0), 0.0)
                .w(5.0)
                .h_full()
                .hit()
                .cursor(rune::Cursor::ResizeEw)
                .fill(Color::default())
                .hover_fill(p.steel.alpha(0.6))
                .on_drag(move |s: &mut App, d, _| {
                    segment_drag(s, d, &target_for_end, Some(Edge::End))
                }),
        );
    if selected {
        block = block.shadow(6.0, 14.0, tone.alpha(0.45));
    }
    block
}

/// A block's display title from a keystroke chip.
#[must_use]
pub fn keystroke_title(chip: &ezdit_model::KeystrokeChip) -> String {
    ezdit_editor::keys_lane::keystroke_badge(chip)
}

/// A zoom block's display title.
#[must_use]
pub fn zoom_title(zoom: &ezdit_model::ZoomSegment) -> String {
    format!("{:.2}× Zoom", zoom.scale)
}

/// A zoom id helper used by the lane builders.
#[must_use]
pub fn zoom_ref(zoom: &ezdit_model::ZoomSegment) -> SegmentRef {
    SegmentRef::Zoom(ZoomId::from(zoom.id.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app;
    use ezdit_model::ClipId;
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    use rune::{Env, Runtime};

    fn runtime(width: f32, height: f32) -> Runtime<App> {
        let mut rt = Runtime::new(App::new(), app::view, (width, height), Env::new(true, 1.0));
        rt.poll = Some(app::poll);
        rt.frame(0.0);
        rt
    }

    fn press(rt: &mut Runtime<App>, key: &str) {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("{key} is laid out"));
        let (x, y, w, h) = (rect[0], rect[1], rect[2], rect[3]);
        let (x, y) = (x + w * 0.5, y + h * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.05);
    }

    fn drag(rt: &mut Runtime<App>, key: &str, dx: f32, dy: f32) {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("{key} is laid out"));
        let (x, y, w, h) = (rect[0], rect[1], rect[2], rect[3]);
        let (start_x, start_y) = (x + w * 0.5, y + h * 0.5);
        rt.pointer_down(start_x, start_y);
        rt.frame(0.02);
        rt.pointer_move(start_x + dx, start_y + dy);
        rt.frame(0.05);
        rt.pointer_up(start_x + dx, start_y + dy);
        rt.frame(0.1);
    }

    fn set_mods(rt: &mut Runtime<App>, mods: rune::Mods) {
        rt.physical_input(rune::PhysicalInput::Modifiers(mods));
        rt.frame(0.02);
    }

    fn click(rt: &mut Runtime<App>, key: &str) {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("{key} is laid out"));
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.05);
    }

    fn tall_timeline(rt: &mut Runtime<App>) {
        rt.update(|s, _| {
            s.timeline_h_auto = false;
            s.timeline_h = crate::theme::metrics::TIMELINE_MAX;
        });
        rt.frame(0.05);
    }

    fn zoom_out_for_marquee(rt: &mut Runtime<App>) {
        tall_timeline(rt);
        rt.update(|s, _| {
            s.timeline.pixels_per_second = 30.0;
            s.timeline.target_pixels_per_second = 30.0;
            s.timeline.scroll_left = 0.0;
            s.timeline.target_scroll_left = 0.0;
        });
        rt.frame(0.05);
    }

    /// Rubber-band drag over the webcam, screen and microphone rows, starting on empty lane space.
    fn marquee_all_clips(rt: &mut Runtime<App>) {
        let mic = rt
            .presented("timeline/track/track-narration")
            .expect("mic row")
            .0;
        let webcam = rt
            .presented("timeline/track/track-webcam")
            .expect("webcam row")
            .0;
        let mic_clip = rt
            .presented("timeline/clip/clip-narration")
            .expect("mic clip")
            .0;
        let lanes = rt.presented("timeline/lanes").expect("lanes").0;
        let start_x = mic_clip[0] + mic_clip[2] + 30.0;
        let start_y = mic[1] + mic[3] * 0.5;
        let end_x = lanes[0] + 320.0;
        let end_y = webcam[1] + webcam[3] * 0.5;
        rt.pointer_down(start_x, start_y);
        rt.frame(0.02);
        rt.pointer_move(end_x, end_y);
        rt.frame(0.05);
        assert!(
            rt.find("timeline/marquee").is_some(),
            "the marquee box is painted while dragging"
        );
        rt.pointer_up(end_x, end_y);
        rt.frame(0.1);
    }

    #[test]
    fn ctrl_click_toggles_clips_in_and_out_of_the_selection() {
        let mut rt = runtime(1440.0, 900.0);
        click(&mut rt, "timeline/clip/clip-screen");
        assert_eq!(rt.state.timeline.selected_clips.len(), 1);

        set_mods(
            &mut rt,
            rune::Mods {
                ctrl: true,
                ..rune::Mods::default()
            },
        );
        click(&mut rt, "timeline/clip/clip-webcam");
        assert_eq!(
            rt.state.timeline.selected_clips.len(),
            2,
            "ctrl click adds the webcam clip"
        );
        assert!(
            rt.state
                .timeline
                .selected_clips
                .contains(&ClipId::from("clip-screen"))
        );

        click(&mut rt, "timeline/clip/clip-webcam");
        assert_eq!(
            rt.state.timeline.selected_clips.len(),
            1,
            "ctrl click again removes it"
        );
        assert!(
            !rt.state
                .timeline
                .selected_clips
                .contains(&ClipId::from("clip-webcam"))
        );
        set_mods(&mut rt, rune::Mods::default());
    }

    #[test]
    fn shift_click_selects_the_range_from_the_anchor() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        click(&mut rt, "timeline/clip/clip-webcam");
        set_mods(
            &mut rt,
            rune::Mods {
                shift: true,
                ..rune::Mods::default()
            },
        );
        click(&mut rt, "timeline/clip/clip-narration");
        assert_eq!(
            rt.state.timeline.selected_clips.len(),
            3,
            "shift click selects webcam through microphone"
        );
        for id in ["clip-webcam", "clip-screen", "clip-narration"] {
            assert!(
                rt.state.timeline.selected_clips.contains(&ClipId::from(id)),
                "{id} is in the range"
            );
        }
        set_mods(&mut rt, rune::Mods::default());
    }

    #[test]
    fn marquee_box_selects_clips_it_covers() {
        let mut rt = runtime(1440.0, 900.0);
        zoom_out_for_marquee(&mut rt);
        marquee_all_clips(&mut rt);
        assert_eq!(
            rt.state.timeline.selected_clips.len(),
            3,
            "the box catches all three rows"
        );
        assert!(
            rt.find("timeline/marquee").is_none(),
            "the box disappears on release"
        );
        assert_eq!(rt.state.store.history_len(), 0, "selection is not an edit");
    }

    /// Starts a rubber-band drag at absolute `(x, y)`, moves it over the screen
    /// track's clips and releases, returning whether the box painted mid-drag.
    fn marquee_drag_from(rt: &mut Runtime<App>, start_x: f32, start_y: f32) {
        let screen = rt
            .presented("timeline/track/track-screen")
            .expect("screen row")
            .0;
        let webcam = rt
            .presented("timeline/track/track-webcam")
            .expect("webcam row")
            .0;
        let narration = rt
            .presented("timeline/track/track-narration")
            .expect("narration row")
            .0;
        let lanes = rt.presented("timeline/lanes").expect("lanes").0;
        let end_x = lanes[0] + 320.0;
        // End on the far side of the track stack so the box always spans
        // every clip row, wherever it started.
        let screen_center = screen[1] + screen[3] * 0.5;
        let far = if start_y <= screen_center {
            narration
        } else {
            webcam
        };
        let end_y = far[1] + far[3] * 0.5;
        rt.pointer_down(start_x, start_y);
        rt.frame(0.02);
        assert!(
            rt.find("timeline/marquee").is_some(),
            "marquee starts at ({start_x}, {start_y})"
        );
        rt.pointer_move(end_x, end_y);
        rt.frame(0.05);
        assert!(
            rt.find("timeline/marquee").is_some(),
            "marquee keeps painting while dragging from ({start_x}, {start_y})"
        );
        rt.pointer_up(end_x, end_y);
        rt.frame(0.1);
    }

    #[test]
    fn marquee_starts_on_empty_space_in_every_lane() {
        let mut rt = runtime(1440.0, 900.0);
        zoom_out_for_marquee(&mut rt);
        rt.update(|s, _| {
            let mut project = edit::add_zoom_at(s.store.project(), 1.0);
            project = edit::add_blur_at(&project, 4.0);
            project = edit::add_caption_at(&project, 1.0);
            project = edit::add_keystroke_at(&project, 3.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        let lanes = rt.presented("timeline/lanes").expect("lanes").0;
        // Empty lane space far right of every clip: past the project duration
        // at this zoom, so the press also proves the box activates there.
        let start_x = lanes[0] + lanes[2] - 30.0;
        let start_time = rt.state.timeline.time_at(f64::from(start_x - lanes[0]));
        assert!(
            start_time > rt.state.store.project().duration(),
            "press starts past the project duration: t={start_time}"
        );

        for lane_key in [
            "timeline/lane/effects",
            "timeline/strip/video",
            "timeline/track/track-webcam",
            "timeline/track/track-screen",
            "timeline/strip/audio",
            "timeline/track/track-narration",
            "timeline/lane/text",
        ] {
            let lane = rt.presented(lane_key).expect("lane is laid out").0;
            marquee_drag_from(&mut rt, start_x, lane[1] + lane[3] * 0.5);
            assert!(
                rt.state
                    .timeline
                    .selected_clips
                    .contains(&ClipId::from("clip-screen")),
                "drag from {lane_key} selects the clips it covers"
            );
            // A box starting on the screen row itself and sweeping down
            // cannot also reach the webcam row above it; every other start
            // lane sweeps across both.
            if lane_key != "timeline/track/track-screen" {
                assert!(
                    rt.state
                        .timeline
                        .selected_clips
                        .contains(&ClipId::from("clip-webcam")),
                    "drag from {lane_key} selects every covered row"
                );
            }
        }

        // Empty space below the last lane (inside the lanes body) also starts
        // the box and still catches the clips it sweeps over.
        let text = rt.presented("timeline/lane/text").expect("TEXT lane").0;
        let below_y = text[1] + text[3] + 8.0;
        assert!(
            below_y < lanes[1] + lanes[3] - 2.0,
            "test viewport leaves empty space below the TEXT lane"
        );
        marquee_drag_from(&mut rt, start_x, below_y);
        assert!(
            rt.state
                .timeline
                .selected_clips
                .contains(&ClipId::from("clip-screen")),
            "drag from below the tracks selects the clips it covers"
        );
    }

    #[test]
    fn marquee_does_not_start_on_segment_blocks() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        rt.update(|s, _| {
            let mut project = edit::add_zoom_at(s.store.project(), 1.0);
            project = edit::add_caption_at(&project, 1.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        let zoom_id = rt.state.store.project().zooms.as_deref().expect("zooms")[0]
            .id
            .clone();
        let caption_id = rt.state.store.project().captions[0].id.clone();
        for element in [
            format!("timeline/segment/zoom/{zoom_id}"),
            format!("timeline/segment/caption/{caption_id}"),
        ] {
            let (rect, _) = rt.presented(&element).expect("segment is laid out");
            let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
            rt.pointer_down(x, y);
            rt.frame(0.02);
            assert!(
                rt.find("timeline/marquee").is_none(),
                "pressing {element} starts its own drag, not a marquee"
            );
            rt.pointer_up(x, y);
            rt.frame(0.05);
        }
    }

    #[test]
    fn dragging_a_multi_selection_moves_every_clip_in_one_entry() {
        let mut rt = runtime(1440.0, 900.0);
        zoom_out_for_marquee(&mut rt);
        marquee_all_clips(&mut rt);
        rt.update(|s, _| s.timeline.snapping = false);
        rt.frame(0.02);
        let before: Vec<f64> = ["clip-webcam", "clip-screen", "clip-narration"]
            .iter()
            .map(|id| {
                rt.state
                    .store
                    .project()
                    .find_clip(&ClipId::from(*id))
                    .expect("clip")
                    .start
            })
            .collect();
        let history = rt.state.store.history_len();
        drag(&mut rt, "timeline/clip/clip-screen", 60.0, 0.0);
        let after: Vec<f64> = ["clip-webcam", "clip-screen", "clip-narration"]
            .iter()
            .map(|id| {
                rt.state
                    .store
                    .project()
                    .find_clip(&ClipId::from(*id))
                    .expect("clip")
                    .start
            })
            .collect();
        let delta = after[1] - before[1];
        assert!(delta > 0.5, "the grabbed clip moved: {delta}");
        for (i, id) in ["clip-webcam", "clip-screen", "clip-narration"]
            .iter()
            .enumerate()
        {
            assert!(
                (after[i] - before[i] - delta).abs() < 1e-6,
                "{id} moved by the same delta"
            );
        }
        assert_eq!(
            rt.state.store.history_len(),
            history + 1,
            "one undo entry for the whole move"
        );
        rt.state.undo();
        rt.frame(0.2);
        for (i, id) in ["clip-webcam", "clip-screen", "clip-narration"]
            .iter()
            .enumerate()
        {
            let restored = rt
                .state
                .store
                .project()
                .find_clip(&ClipId::from(*id))
                .expect("clip")
                .start;
            assert!((restored - before[i]).abs() < 1e-9, "{id} undo restores it");
        }
    }

    #[test]
    fn deleting_a_multi_selection_is_one_undo_entry() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        click(&mut rt, "timeline/clip/clip-screen");
        set_mods(
            &mut rt,
            rune::Mods {
                ctrl: true,
                ..rune::Mods::default()
            },
        );
        click(&mut rt, "timeline/clip/clip-webcam");
        click(&mut rt, "timeline/clip/clip-narration");
        set_mods(&mut rt, rune::Mods::default());
        assert_eq!(rt.state.timeline.selected_clips.len(), 3);

        rt.key(rune::KeyEvent {
            key: rune::Key::Delete,
            mods: rune::Mods::default(),
        });
        rt.frame(0.1);
        for id in ["clip-webcam", "clip-screen", "clip-narration"] {
            assert!(
                rt.state
                    .store
                    .project()
                    .find_clip(&ClipId::from(id))
                    .is_none(),
                "{id} was deleted"
            );
        }
        assert_eq!(rt.state.store.history_len(), 1, "one undo entry");
        assert!(rt.state.timeline.selected_clips.is_empty());
        rt.state.undo();
        rt.frame(0.15);
        for id in ["clip-webcam", "clip-screen", "clip-narration"] {
            assert!(
                rt.state
                    .store
                    .project()
                    .find_clip(&ClipId::from(id))
                    .is_some(),
                "{id} comes back on undo"
            );
        }
    }

    #[test]
    fn marquee_spanning_every_lane_selects_all_items_and_delete_removes_them_in_one_undo_step() {
        let mut rt = runtime(1440.0, 900.0);
        zoom_out_for_marquee(&mut rt);
        rt.update(|s, _| {
            let mut project = edit::add_zoom_at(s.store.project(), 1.0);
            project = edit::add_blur_at(&project, 4.0);
            project = edit::add_camera_focus_at(&project, 2.0);
            project = edit::add_caption_at(&project, 1.0);
            project = edit::add_keystroke_at(&project, 3.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        let zoom_id = rt.state.store.project().zooms.as_deref().expect("zooms")[0]
            .id
            .clone();
        let blur_id = rt.state.store.project().blurs.as_deref().expect("blurs")[0]
            .id
            .clone();
        let focus_id = rt.state.store.project().camera_focus[0].id.clone();
        let caption_id = rt.state.store.project().captions[0].id.clone();
        let keystroke_id = rt
            .state
            .store
            .project()
            .keystrokes
            .as_deref()
            .expect("keystrokes")[0]
            .id
            .clone();
        let segments = [
            SegmentRef::Zoom(zoom_id),
            SegmentRef::Blur(blur_id),
            SegmentRef::CameraFocus(focus_id),
            SegmentRef::Caption(caption_id),
            SegmentRef::Keystroke(keystroke_id),
        ];

        // Start on empty effects-lane space far right of every block and sweep
        // down to the text lane, so the box spans Effects, Video, Audio and Text.
        let effects = rt
            .presented("timeline/lane/effects")
            .expect("effects lane")
            .0;
        let text = rt.presented("timeline/lane/text").expect("text lane").0;
        let lanes = rt.presented("timeline/lanes").expect("lanes").0;
        let start_x = lanes[0] + lanes[2] - 30.0;
        let start_y = effects[1] + effects[3] * 0.5;
        let end_x = lanes[0] + (state::LABEL_WIDTH + 14.0) as f32;
        let end_y = text[1] + text[3] * 0.5;
        rt.pointer_down(start_x, start_y);
        rt.frame(0.02);
        assert!(
            rt.find("timeline/marquee").is_some(),
            "marquee starts on empty effects-lane space"
        );
        rt.pointer_move(end_x, end_y);
        rt.frame(0.05);

        // Mid-drag, every intersecting item already highlights as selected.
        for id in ["clip-webcam", "clip-screen", "clip-narration"] {
            assert!(
                rt.state.timeline.clip_is_selected(&ClipId::from(id)),
                "{id} is selected mid-drag"
            );
        }
        for segment in &segments {
            assert!(
                rt.state.timeline.segment_is_selected(segment),
                "{segment:?} is selected mid-drag"
            );
            assert!(
                rt.state.timeline.selected_segments.contains(segment),
                "{segment:?} is in the marquee segment selection"
            );
        }
        assert!(can_delete(&rt.state), "Delete is enabled for the selection");

        rt.pointer_up(end_x, end_y);
        rt.frame(0.1);
        assert!(rt.find("timeline/marquee").is_none(), "box gone on release");
        assert_eq!(
            rt.state.timeline.selected_clips.len(),
            3,
            "all clips stay selected"
        );
        assert_eq!(
            rt.state.timeline.selected_segments.len(),
            5,
            "zoom, blur, camera focus, caption and keystroke stay selected"
        );
        let history = rt.state.store.history_len();
        assert_eq!(history, 0, "selection alone is not an edit");

        // One Delete removes clips and blocks of every lane in a single undo step.
        rt.key(rune::KeyEvent {
            key: rune::Key::Delete,
            mods: rune::Mods::default(),
        });
        rt.frame(0.1);
        for id in ["clip-webcam", "clip-screen", "clip-narration"] {
            assert!(
                rt.state
                    .store
                    .project()
                    .find_clip(&ClipId::from(id))
                    .is_none(),
                "{id} was deleted"
            );
        }
        let project = rt.state.store.project();
        assert!(
            project.zooms.as_deref().unwrap_or_default().is_empty(),
            "zoom deleted"
        );
        assert!(
            project.blurs.as_deref().unwrap_or_default().is_empty(),
            "blur deleted"
        );
        assert!(project.camera_focus.is_empty(), "camera focus deleted");
        assert!(project.captions.is_empty(), "caption deleted");
        assert!(
            project.keystrokes.as_deref().unwrap_or_default().is_empty(),
            "keystroke deleted"
        );
        assert_eq!(
            rt.state.store.history_len(),
            history + 1,
            "one undo entry for the whole marquee delete"
        );
        assert!(rt.state.timeline.selected_clips.is_empty());
        assert!(rt.state.timeline.selected_segments.is_empty());

        rt.state.undo();
        rt.frame(0.15);
        for id in ["clip-webcam", "clip-screen", "clip-narration"] {
            assert!(
                rt.state
                    .store
                    .project()
                    .find_clip(&ClipId::from(id))
                    .is_some(),
                "{id} comes back on undo"
            );
        }
        let project = rt.state.store.project();
        assert_eq!(project.zooms.as_deref().unwrap_or_default().len(), 1);
        assert_eq!(project.blurs.as_deref().unwrap_or_default().len(), 1);
        assert_eq!(project.camera_focus.len(), 1);
        assert_eq!(project.captions.len(), 1);
        assert_eq!(project.keystrokes.as_deref().unwrap_or_default().len(), 1);
    }

    #[test]
    fn plain_click_on_empty_lane_space_clears_the_selection() {
        let mut rt = runtime(1440.0, 900.0);
        zoom_out_for_marquee(&mut rt);
        click(&mut rt, "timeline/clip/clip-screen");
        assert_eq!(rt.state.timeline.selected_clips.len(), 1);
        let mic = rt
            .presented("timeline/track/track-narration")
            .expect("mic row")
            .0;
        let mic_clip = rt
            .presented("timeline/clip/clip-narration")
            .expect("mic clip")
            .0;
        let x = mic_clip[0] + mic_clip[2] + 40.0;
        let y = mic[1] + mic[3] * 0.5;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.05);
        assert!(
            rt.state.timeline.selected_clips.is_empty(),
            "empty lane press clears the selection"
        );
    }

    #[test]
    fn timeline_paints_its_regions() {
        let rt = runtime(1440.0, 900.0);
        for key in [
            "timeline",
            "timeline/toolbar",
            "timeline/ruler",
            "timeline/lanes",
            "timeline/clip/clip-screen",
            "timeline/track/track-screen",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        let (lanes, _) = rt.presented("timeline/lanes").expect("lanes");
        assert!(lanes[3] > 80.0, "lanes keep a usable height");
        assert!(
            rt.find("timeline/playhead").is_some(),
            "the playhead rides the lanes"
        );
    }

    #[test]
    fn dragging_a_clip_is_one_undo_entry() {
        let mut rt = runtime(1440.0, 900.0);
        let original = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip")
            .start;
        let history = rt.state.store.history_len();
        drag(&mut rt, "timeline/clip/clip-screen", 70.0, 0.0);
        let moved = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip")
            .start;
        assert!(moved > original + 0.5, "clip moved right: {moved}");
        assert_eq!(rt.state.store.history_len(), history + 1, "one undo entry");
        rt.state.undo();
        rt.frame(0.2);
        let restored = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip")
            .start;
        assert!(
            (restored - original).abs() < 1e-9,
            "undo restores the start"
        );
    }

    #[test]
    fn trimming_a_clip_edge_changes_its_duration() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.timeline.pixels_per_second = 40.0;
            s.timeline.target_pixels_per_second = 40.0;
        });
        rt.frame(0.02);
        let before = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip")
            .duration;
        let (rect, _) = rt
            .presented("timeline/clip/clip-screen")
            .expect("clip is laid out");
        let (sx, sy) = (rect[0] + rect[2] - 2.0, rect[1] + rect[3] * 0.5);
        rt.pointer_down(sx, sy);
        rt.frame(0.02);
        rt.pointer_move(sx - 140.0, sy);
        rt.frame(0.05);
        rt.pointer_up(sx - 140.0, sy);
        rt.frame(0.1);
        let after = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("screen clip")
            .duration;
        assert!(
            after < before,
            "trim shortened the clip: {before} -> {after}"
        );
        assert_eq!(rt.state.store.history_len(), 1, "trim is one undo entry");
    }

    #[test]
    fn dragging_down_moves_a_clip_across_tracks() {
        let mut rt = runtime(1440.0, 900.0);
        drag(&mut rt, "timeline/clip/clip-webcam", 0.0, 52.0);
        let project = rt.state.store.project();
        let track = project
            .find_track_of_clip(&ClipId::from("clip-webcam"))
            .expect("webcam clip");
        assert_eq!(track.id.as_str(), "track-screen", "clip crossed tracks");
        assert_eq!(rt.state.store.history_len(), 1, "one undo entry");
    }

    #[test]
    fn split_and_delete_are_single_undo_entries() {
        let mut rt = runtime(1440.0, 900.0);
        rt.state.transport.seek(12.0);
        rt.state
            .timeline
            .select_clip(&ClipId::from("clip-screen"), &mut rt.state.store);
        rt.frame(0.05);
        press(&mut rt, "timeline/toolbar/split");
        rt.frame(0.1);
        let clips = rt
            .state
            .store
            .project()
            .tracks
            .iter()
            .find(|track| track.id.as_str() == "track-screen")
            .map_or(0, |track| track.clips.len());
        assert!(clips >= 2, "split created a second clip: {clips}");
        assert_eq!(rt.state.store.history_len(), 1, "split is one undo entry");
        rt.state.undo();
        rt.frame(0.15);
        assert_eq!(rt.state.store.history_len(), 0);
    }

    #[test]
    fn zooming_bows_the_ruler_and_keeps_the_tree_stable() {
        let mut rt = runtime(1440.0, 900.0);
        press(&mut rt, "timeline/toolbar/zoom-in");
        for _ in 0..150 {
            rt.frame(1.0 / 60.0);
        }
        let settled = rt.state.timeline.pixels_per_second;
        assert!(
            settled > ezdit_editor::timeline_math::DEFAULT_PIXELS_PER_SECOND,
            "zoom springs toward the target"
        );
        assert!(
            (settled - rt.state.timeline.target_pixels_per_second).abs() < 0.5,
            "zoom settles on its target"
        );
    }

    #[test]
    fn timeline_png_is_not_blank() {
        let gpu = Gpu::headless();
        let (w, h) = (1440u32, 900u32);
        let mut rt = runtime(w as f32, h as f32);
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
        assert!(distinct.len() > 40, "the timeline paints real surfaces");
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("snapshot.png");
        write_png(&path, w, h, &rgba).expect("png");
        let size = std::fs::metadata(&path).expect("png exists").len();
        assert!(size > 8192, "snapshot is a real image ({size} bytes)");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn timeline_splitter_sits_at_top_and_resizes_panel() {
        let mut rt = runtime(1440.0, 900.0);
        let (splitter, _) = rt
            .presented("timeline-splitter")
            .expect("timeline-splitter is laid out");
        let (toolbar, _) = rt
            .presented("timeline/toolbar")
            .expect("timeline/toolbar is laid out");
        assert!(
            splitter[1] <= toolbar[1],
            "splitter ({}) must sit above toolbar ({})",
            splitter[1],
            toolbar[1]
        );

        let before = rt.state.timeline_h;
        drag(&mut rt, "timeline-splitter", 0.0, -80.0);
        let expanded = rt.state.timeline_h;
        assert!(
            expanded > before + 40.0,
            "dragging splitter up expands timeline: {before} -> {expanded}"
        );

        drag(&mut rt, "timeline-splitter", 0.0, 200.0);
        let shrunk = rt.state.timeline_h;
        assert!(
            shrunk < expanded - 80.0,
            "dragging splitter down shrinks timeline: {expanded} -> {shrunk}"
        );
        assert!(
            (crate::theme::metrics::TIMELINE_MIN..=crate::theme::metrics::TIMELINE_MAX)
                .contains(&shrunk),
            "timeline height stays within configured bounds: {shrunk}"
        );
    }

    #[test]
    fn vertical_scroll_stops_exactly_at_the_last_row() {
        let mut state = TimelineState::default();
        let content = 500.0;
        let viewport: f64 = 200.0;
        state.set_viewport(1200.0, viewport as f32, content, 60.0);
        state.scroll_by(0.0, 100_000.0, content, 60.0);
        assert!(
            (state.scroll_top - (content - viewport)).abs() < 1e-9,
            "scroll_top reaches exactly content_height - viewport_height: {}",
            state.scroll_top
        );

        state.scroll_by(0.0, -100_000.0, content, 60.0);
        assert_eq!(state.scroll_top, 0.0);

        // Content shorter than the viewport leaves no scroll range at all.
        state.set_viewport(1200.0, 800.0, content, 60.0);
        state.scroll_by(0.0, 100_000.0, content, 60.0);
        assert_eq!(state.scroll_top, 0.0);
    }

    #[test]
    fn zooming_out_clamps_horizontal_scroll_to_zero_when_content_fits() {
        let mut state = TimelineState::default();
        state.set_viewport(1400.0, 300.0, 500.0, 100.0);
        state.scroll_left = 5000.0;
        state.target_scroll_left = 5000.0;

        // 100 s at 5 px/s is 500 px, far inside the 1224 px visible lane width.
        state.zoom_to(5.0, None, 100.0);
        assert_eq!(state.scroll_left, 0.0);
        assert_eq!(state.target_scroll_left, 0.0);
        assert_eq!(TimelineState::max_scroll(100.0, 5.0, 1400.0), 0.0);

        // Overflowing content stops at its end plus a tiny 16 px margin.
        let max = TimelineState::max_scroll(100.0, 50.0, 1400.0);
        assert!((max - (5000.0 - 1224.0 + 16.0)).abs() < 1e-6, "{max}");
    }

    #[test]
    fn timeline_lanes_have_no_grid_or_media_art_clutter() {
        let rt = runtime(1440.0, 900.0);
        assert!(
            rt.find("timeline/grid").is_none(),
            "lane grid lines are gone; only the ruler keeps ticks"
        );
        assert!(
            rt.find("timeline/clip/clip-screen").is_some(),
            "clips remain as clean solid blocks"
        );
        assert!(
            rt.find("timeline/end-marker").is_some(),
            "the project end is marked on the right"
        );
    }

    fn add_sfx_tracks(rt: &mut Runtime<App>) {
        rt.update(|s, _| {
            let mut project = (*s.store.project_arc()).clone();
            let base = project
                .tracks
                .iter()
                .find(|track| track.kind == TrackKind::Audio)
                .and_then(|track| track.clips.first())
                .cloned()
                .expect("demo audio clip");
            let mut click = base.clone();
            click.id = ClipId::from("sfx-click-test");
            click.name = "Click".to_owned();
            click.start = 2.0;
            click.duration = 0.07;
            let mut typing = base;
            typing.id = ClipId::from("sfx-keys-test");
            typing.name = "Typing · 5 keys".to_owned();
            typing.start = 4.0;
            typing.duration = 1.0;
            project.tracks.push(ezdit_model::Track {
                id: ezdit_model::TrackId::from("track-sfx"),
                kind: TrackKind::Audio,
                name: "SFX".to_owned(),
                muted: false,
                locked: false,
                clips: vec![click],
                extra: Default::default(),
            });
            project.tracks.push(ezdit_model::Track {
                id: ezdit_model::TrackId::from("track-sfx-keys"),
                kind: TrackKind::Audio,
                name: "SFX · keys".to_owned(),
                muted: false,
                locked: false,
                clips: vec![typing],
                extra: Default::default(),
            });
            s.store = ezdit_model::Store::new(project);
        });
    }

    #[test]
    fn click_and_typing_sounds_share_one_sfx_lane() {
        let mut rt = runtime(1440.0, 900.0);
        add_sfx_tracks(&mut rt);
        rt.frame(0.05);

        assert!(
            rt.find("timeline/lane/sfx").is_some(),
            "the merged SFX lane is laid out"
        );
        assert!(
            rt.find("timeline/track/track-sfx-keys").is_none(),
            "the typing track no longer gets its own lane"
        );
        assert!(
            rt.find("timeline/clip/sfx-click-test").is_some(),
            "click SFX render in the shared lane"
        );
        assert!(
            rt.find("timeline/clip/sfx-keys-test").is_some(),
            "typing SFX render in the shared lane"
        );
    }

    #[test]
    fn bottom_add_track_buttons_are_removed() {
        let mut rt = runtime(1440.0, 900.0);
        assert!(
            rt.find("timeline/add-track").is_none(),
            "the bottom video/audio add buttons are gone"
        );
        add_sfx_tracks(&mut rt);
        rt.frame(0.05);
        assert!(
            rt.find("timeline/add-track").is_none(),
            "no phantom add row appears with extra tracks"
        );
    }

    #[test]
    fn content_height_ends_flush_at_the_last_lane() {
        let mut rt = runtime(1440.0, 900.0);
        add_sfx_tracks(&mut rt);
        rt.frame(0.05);
        let layout = lane_layout(
            rt.state.store.project(),
            rt.state.timeline.lanes,
            rt.state.timeline_h,
        );
        let content = content_height(&rt.state);
        let expected = layout.total_height - layout.captions_height
            + text_lane_height_for(rt.state.store.project(), &layout);
        assert!(
            (content - expected).abs() < 1e-9,
            "content height is exactly the stacked lanes with the unified TEXT lane"
        );
        let viewport = f64::from(rt.state.timeline.viewport_height);
        let duration = rt.state.store.project().duration();
        rt.state
            .timeline
            .scroll_by(0.0, 100_000.0, content, duration);
        assert!(
            (rt.state.timeline.scroll_top - (content - viewport).max(0.0)).abs() < 1e-9,
            "vertical scroll stops exactly at the end of the last lane"
        );
    }

    #[test]
    fn timeline_scroll_is_strictly_clamped_both_axes() {
        let mut rt = runtime(1440.0, 900.0);
        let duration = rt.state.store.project().duration();
        let content = content_height(&rt.state);
        let max_x = TimelineState::max_scroll(
            duration,
            rt.state.timeline.target_pixels_per_second,
            f64::from(rt.state.timeline.viewport_width),
        );
        let max_y = (content - f64::from(rt.state.timeline.viewport_height)).max(0.0);

        // Overshoot left and up -> clamped to 0.
        rt.state
            .timeline
            .scroll_by(50_000.0, -50_000.0, content, duration);
        assert_eq!(rt.state.timeline.scroll_left, 0.0);
        assert_eq!(rt.state.timeline.target_scroll_left, 0.0);
        assert_eq!(rt.state.timeline.scroll_top, 0.0);

        // Overshoot right and down -> clamped to max_x and max_y.
        rt.state
            .timeline
            .scroll_by(-50_000.0, 50_000.0, content, duration);
        assert!(
            (rt.state.timeline.scroll_left - max_x).abs() < 1e-6,
            "horizontal scroll clamped: {} vs {max_x}",
            rt.state.timeline.scroll_left
        );
        assert!(
            (rt.state.timeline.scroll_top - max_y).abs() < 1e-6,
            "vertical scroll clamped: {} vs {max_y}",
            rt.state.timeline.scroll_top
        );

        // Empty project has zero horizontal scroll range.
        assert_eq!(TimelineState::max_scroll(0.0, 70.0, 1200.0), 0.0);
    }

    #[test]
    fn blur_blocks_render_inside_effects_lane_with_no_separate_blur_lane() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        rt.update(|s, _| {
            let mut project = edit::add_zoom_at(s.store.project(), 1.0);
            project = edit::add_blur_at(&project, 4.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        assert!(
            rt.find("timeline/lane/blur").is_none(),
            "separate blur lane must not exist"
        );
        let (effects_rect, _) = rt
            .presented("timeline/lane/effects")
            .expect("effects lane is laid out");
        let blur_id = rt.state.store.project().blurs.as_deref().expect("blurs")[0]
            .id
            .clone();
        let blur_key = format!("timeline/segment/blur/{blur_id}");
        let (blur_rect, _) = rt.presented(&blur_key).expect("blur block is laid out");
        assert!(
            blur_rect[1] >= effects_rect[1]
                && blur_rect[1] + blur_rect[3] <= effects_rect[1] + effects_rect[3],
            "blur block ({blur_rect:?}) sits inside the effects lane ({effects_rect:?})"
        );
        let zoom_id = rt.state.store.project().zooms.as_deref().expect("zooms")[0]
            .id
            .clone();
        assert!(
            rt.presented(&format!("timeline/segment/zoom/{zoom_id}"))
                .is_some(),
            "zoom block also renders in the effects lane"
        );

        // Clicking the blur block selects it in both timeline and inspector UI.
        click(&mut rt, &blur_key);
        assert_eq!(rt.state.timeline.selected_blur.as_ref(), Some(&blur_id));
        assert_eq!(rt.state.inspector_ui.selected_blur.as_ref(), Some(&blur_id));

        // Dragging the blur block moves it in one undo entry.
        let before_start = rt.state.store.project().blurs.as_deref().expect("blurs")[0].start;
        drag(&mut rt, &blur_key, 40.0, 0.0);
        let after_start = rt.state.store.project().blurs.as_deref().expect("blurs")[0].start;
        assert!(
            after_start > before_start + 0.1,
            "blur block moved: {before_start} -> {after_start}"
        );
        assert_eq!(rt.state.store.history_len(), 1);
    }

    #[test]
    fn camera_focus_blocks_render_select_drag_and_delete_on_effects_lane() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        rt.update(|s, _| {
            let project = edit::add_camera_focus_at(s.store.project(), 2.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        let segment_id = rt.state.store.project().camera_focus[0].id.clone();
        let key = format!("timeline/segment/camera-focus/{segment_id}");
        let (effects_rect, _) = rt
            .presented("timeline/lane/effects")
            .expect("effects lane is laid out");
        let (rect, _) = rt.presented(&key).expect("camera focus block is laid out");
        assert!(
            rect[1] >= effects_rect[1] && rect[1] + rect[3] <= effects_rect[1] + effects_rect[3],
            "camera focus block ({rect:?}) sits inside the effects lane ({effects_rect:?})"
        );

        // The Effects '+' menu offers camera fullscreen too.
        press(&mut rt, "timeline/lane/effects/add");
        assert!(rt.presented("timeline/add-menu/camera-focus").is_some());
        rt.pointer_down(10.0, 10.0);
        rt.pointer_up(10.0, 10.0);
        rt.frame(0.05);
        assert!(rt.state.timeline.add_menu.is_none());

        // Clicking selects it in the timeline and the inspector, exclusively.
        click(&mut rt, &key);
        assert_eq!(
            rt.state.timeline.selection,
            Some(TimelineSelection::CameraFocus(segment_id.to_string()))
        );
        assert_eq!(
            rt.state.inspector_ui.selected_camera_focus.as_ref(),
            Some(&segment_id)
        );
        assert!(rt.state.inspector_ui.selected_zoom.is_none());
        assert!(rt.state.inspector_ui.selected_blur.is_none());
        assert!(rt.state.store.selected_clip().is_none());

        // Dragging the body moves the whole segment in one undo entry.
        let before = rt.state.store.project().camera_focus[0].start;
        drag(&mut rt, &key, 40.0, 0.0);
        let after = rt.state.store.project().camera_focus[0].start;
        assert!(after > before + 0.1, "segment moved: {before} -> {after}");
        assert_eq!(
            rt.state.store.project().camera_focus[0].end - after,
            4.0,
            "moving keeps the segment length"
        );
        assert_eq!(rt.state.store.history_len(), 1);

        // Delete removes it (the Delete-key path runs through `delete_selected`).
        delete_selected(&mut rt.state);
        assert!(rt.state.store.project().camera_focus.is_empty());
        assert_eq!(rt.state.store.history_len(), 2);
    }

    #[test]
    fn caption_and_keystroke_blocks_render_and_select_on_click() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        rt.update(|s, _| {
            let mut project = edit::add_caption_at(s.store.project(), 1.0);
            project = edit::add_keystroke_at(&project, 3.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        assert!(
            rt.presented("timeline/lane/text").is_some(),
            "the unified TEXT lane is visible"
        );
        assert!(
            rt.find("timeline/lane/captions").is_none(),
            "the old separate captions lane is gone"
        );
        assert!(
            rt.find("timeline/lane/keys").is_none(),
            "the old separate keys lane is gone"
        );

        let caption_id = rt.state.store.project().captions[0].id.clone();
        let caption_key = format!("timeline/segment/caption/{caption_id}");
        assert!(
            rt.presented(&caption_key).is_some(),
            "caption block renders on the timeline"
        );

        let keystroke_id = rt
            .state
            .store
            .project()
            .keystrokes
            .as_deref()
            .expect("keystrokes")[0]
            .id
            .clone();
        let keystroke_key = format!("timeline/segment/keystroke/{keystroke_id}");
        assert!(
            rt.presented(&keystroke_key).is_some(),
            "keystroke block renders on the timeline"
        );

        // Clicking the caption block selects it in timeline and inspector UI.
        click(&mut rt, &caption_key);
        assert_eq!(
            rt.state.timeline.selection,
            Some(TimelineSelection::Caption(caption_id.to_string()))
        );
        assert_eq!(
            rt.state.inspector_ui.selected_caption.as_ref(),
            Some(&caption_id)
        );
        assert!(rt.state.inspector_ui.selected_keystroke.is_none());

        // Clicking the keystroke block selects it in timeline and inspector UI.
        click(&mut rt, &keystroke_key);
        assert_eq!(
            rt.state.timeline.selection,
            Some(TimelineSelection::Keystroke(keystroke_id.to_string()))
        );
        assert_eq!(
            rt.state.inspector_ui.selected_keystroke.as_ref(),
            Some(&keystroke_id)
        );
        assert!(rt.state.inspector_ui.selected_caption.is_none());
    }

    #[test]
    fn effects_plus_menu_adds_gentle_zoom_and_blur_and_closes_outside() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);

        // Open the Effects '+' menu and click outside to close it.
        press(&mut rt, "timeline/lane/effects/add");
        assert!(rt.presented("timeline/add-menu/zoom").is_some());
        assert!(rt.presented("timeline/add-menu/blur").is_some());
        rt.pointer_down(10.0, 10.0);
        rt.pointer_up(10.0, 10.0);
        rt.frame(0.05);
        assert!(rt.state.timeline.add_menu.is_none());
        assert!(rt.find("timeline/add-menu/zoom").is_none());

        // Open again and pick "Add Zoom": 1.25x, 1s lead-in/tail, selected exclusively.
        press(&mut rt, "timeline/lane/effects/add");
        press(&mut rt, "timeline/add-menu/zoom");
        assert!(rt.state.timeline.add_menu.is_none());
        let zooms = rt
            .state
            .store
            .project()
            .zooms
            .as_deref()
            .expect("zoom added");
        assert_eq!(zooms.len(), 1);
        assert!((zooms[0].scale - 1.25).abs() < 1e-9);
        assert_eq!(zooms[0].ramp_in, Some(1.0));
        assert_eq!(zooms[0].ramp_out, Some(1.0));
        assert_eq!(
            rt.state.inspector_ui.selected_zoom.as_ref(),
            Some(&zooms[0].id)
        );
        assert!(rt.state.inspector_ui.selected_blur.is_none());
        assert!(rt.state.store.selected_clip().is_none());

        // Open again and pick "Add Blur": selected in inspector and preview.
        press(&mut rt, "timeline/lane/effects/add");
        press(&mut rt, "timeline/add-menu/blur");
        assert!(rt.state.timeline.add_menu.is_none());
        let blurs = rt
            .state
            .store
            .project()
            .blurs
            .as_deref()
            .expect("blur added");
        assert_eq!(blurs.len(), 1);
        assert_eq!(
            rt.state.inspector_ui.selected_blur.as_ref(),
            Some(&blurs[0].id)
        );
        assert_eq!(rt.state.preview.selected_blur.as_ref(), Some(&blurs[0].id));
        assert!(rt.state.inspector_ui.selected_zoom.is_none());
        assert!(rt.state.store.selected_clip().is_none());
    }

    #[test]
    fn text_plus_menu_adds_caption_keystroke_or_opens_whisper_dialog() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);

        // Open the TEXT '+' menu: Caption, Keystroke and Generate captions are offered.
        press(&mut rt, "timeline/lane/text/add");
        assert!(rt.presented("timeline/add-menu/caption").is_some());
        assert!(rt.presented("timeline/add-menu/keystroke").is_some());
        assert!(
            rt.presented("timeline/add-menu/generate-captions")
                .is_some()
        );
        press(&mut rt, "timeline/add-menu/caption");
        assert!(rt.state.timeline.add_menu.is_none());
        assert_eq!(rt.state.store.project().captions.len(), 1);
        let caption_id = rt.state.store.project().captions[0].id.clone();
        assert_eq!(
            rt.state.inspector_ui.selected_caption.as_ref(),
            Some(&caption_id)
        );
        assert!(rt.state.store.selected_clip().is_none());

        // Pick "Add keystroke": a chip appears, selected in the inspector.
        press(&mut rt, "timeline/lane/text/add");
        press(&mut rt, "timeline/add-menu/keystroke");
        assert!(rt.state.timeline.add_menu.is_none());
        let chips = rt
            .state
            .store
            .project()
            .keystrokes
            .as_deref()
            .expect("keystroke added");
        assert_eq!(chips.len(), 1);
        assert_eq!(
            rt.state.inspector_ui.selected_keystroke.as_ref(),
            Some(&chips[0].id)
        );
        assert!(rt.state.inspector_ui.selected_caption.is_none());

        // Pick "Generate captions" -> opens Whisper dialog.
        press(&mut rt, "timeline/lane/text/add");
        press(&mut rt, "timeline/add-menu/generate-captions");
        assert!(rt.state.timeline.add_menu.is_none());
        assert!(rt.state.captions_state.open);
    }

    #[test]
    fn empty_lanes_have_no_placeholder_hints() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            let mut project = s.store.project().clone();
            project.zooms = None;
            project.blurs = None;
            project.captions.clear();
            s.store = ezdit_model::Store::new(project);
        });
        tall_timeline(&mut rt);

        assert!(rt.presented("timeline/lane/effects").is_some());
        assert!(rt.presented("timeline/lane/text").is_some());
        assert!(rt.find("timeline/lane/effects/blocks").is_some());
        assert!(rt.find("timeline/lane/text/blocks").is_some());
    }

    #[test]
    fn clicking_timeline_elements_sets_exclusive_contextual_selection() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        rt.update(|s, _| {
            let mut project = edit::add_zoom_at(s.store.project(), 0.5);
            project = edit::add_blur_at(&project, 3.5);
            project = edit::add_caption_at(&project, 1.0);
            project = edit::add_keystroke_at(&project, 3.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        let zoom_id = rt.state.store.project().zooms.as_deref().unwrap()[0]
            .id
            .clone();
        let blur_id = rt.state.store.project().blurs.as_deref().unwrap()[0]
            .id
            .clone();
        let caption_id = rt.state.store.project().captions[0].id.clone();
        let keystroke_id = rt.state.store.project().keystrokes.as_deref().unwrap()[0]
            .id
            .clone();
        let clip_id = rt.state.store.project().clips().next().unwrap().id.clone();

        // Zoom selected exclusively.
        click(&mut rt, &format!("timeline/segment/zoom/{zoom_id}"));
        assert_eq!(rt.state.inspector_ui.selected_zoom.as_ref(), Some(&zoom_id));
        assert!(rt.state.inspector_ui.selected_blur.is_none());
        assert!(rt.state.inspector_ui.selected_caption.is_none());
        assert!(rt.state.inspector_ui.selected_keystroke.is_none());
        assert!(rt.state.store.selected_clip().is_none());

        // Blur selected exclusively.
        click(&mut rt, &format!("timeline/segment/blur/{blur_id}"));
        assert_eq!(rt.state.inspector_ui.selected_blur.as_ref(), Some(&blur_id));
        assert_eq!(rt.state.preview.selected_blur.as_ref(), Some(&blur_id));
        assert!(rt.state.inspector_ui.selected_zoom.is_none());
        assert!(rt.state.inspector_ui.selected_caption.is_none());
        assert!(rt.state.inspector_ui.selected_keystroke.is_none());
        assert!(rt.state.store.selected_clip().is_none());

        // Caption selected exclusively.
        click(&mut rt, &format!("timeline/segment/caption/{caption_id}"));
        assert_eq!(
            rt.state.inspector_ui.selected_caption.as_ref(),
            Some(&caption_id)
        );
        assert!(rt.state.inspector_ui.selected_zoom.is_none());
        assert!(rt.state.inspector_ui.selected_blur.is_none());
        assert!(rt.state.preview.selected_blur.is_none());
        assert!(rt.state.inspector_ui.selected_keystroke.is_none());
        assert!(rt.state.store.selected_clip().is_none());

        // Keystroke selected exclusively.
        click(
            &mut rt,
            &format!("timeline/segment/keystroke/{keystroke_id}"),
        );
        assert_eq!(
            rt.state.inspector_ui.selected_keystroke.as_ref(),
            Some(&keystroke_id)
        );
        assert!(rt.state.inspector_ui.selected_zoom.is_none());
        assert!(rt.state.inspector_ui.selected_blur.is_none());
        assert!(rt.state.inspector_ui.selected_caption.is_none());
        assert!(rt.state.store.selected_clip().is_none());

        // Clip selected exclusively.
        click(&mut rt, &format!("timeline/clip/{clip_id}"));
        assert_eq!(rt.state.store.selected_clip(), Some(&clip_id));
        assert!(rt.state.inspector_ui.selected_zoom.is_none());
        assert!(rt.state.inspector_ui.selected_blur.is_none());
        assert!(rt.state.preview.selected_blur.is_none());
        assert!(rt.state.inspector_ui.selected_caption.is_none());
        assert!(rt.state.inspector_ui.selected_keystroke.is_none());
    }

    #[test]
    fn overlapping_caption_and_keystroke_pack_into_separate_text_subrows() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        rt.update(|s, _| {
            // Caption 1s..3s and keystroke 2s..3s overlap in time.
            let mut project = edit::add_caption_at(s.store.project(), 1.0);
            project = edit::add_keystroke_at(&project, 2.0);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        let (text_rect, _) = rt.presented("timeline/lane/text").expect("TEXT lane");
        let caption_id = rt.state.store.project().captions[0].id.clone();
        let keystroke_id = rt
            .state
            .store
            .project()
            .keystrokes
            .as_deref()
            .expect("chips")[0]
            .id
            .clone();
        let (caption_rect, _) = rt
            .presented(&format!("timeline/segment/caption/{caption_id}"))
            .expect("caption pill");
        let (key_rect, _) = rt
            .presented(&format!("timeline/segment/keystroke/{keystroke_id}"))
            .expect("keystroke pill");
        for rect in [caption_rect, key_rect] {
            assert!(
                rect[1] >= text_rect[1] && rect[1] + rect[3] <= text_rect[1] + text_rect[3],
                "both pills render inside the one TEXT lane: {rect:?} in {text_rect:?}"
            );
        }
        assert!(
            (caption_rect[1] - key_rect[1]).abs() > 4.0,
            "overlapping pills land on different sub-rows: {caption_rect:?} vs {key_rect:?}"
        );
    }

    #[test]
    fn fade_in_pin_drag_sets_the_video_fade_as_one_undo_entry() {
        let mut rt = runtime(1440.0, 900.0);
        let id = ClipId::from("clip-screen");
        let before = edit::clip_fades(rt.state.store.project().find_clip(&id).expect("clip")).0;
        let history = rt.state.store.history_len();
        drag(&mut rt, "timeline/clip/clip-screen/fade-in", 70.0, 0.0);
        let after = edit::clip_fades(rt.state.store.project().find_clip(&id).expect("clip")).0;
        assert!(
            (after - before - 1.0).abs() < 0.2,
            "70px at 70px/s grows fade-in by ~1s: {before} -> {after}"
        );
        assert_eq!(
            rt.state.store.history_len(),
            history + 1,
            "one drag = one undo entry"
        );
        rt.state.undo();
        rt.frame(0.15);
        let restored = edit::clip_fades(rt.state.store.project().find_clip(&id).expect("clip")).0;
        assert!(
            (restored - before).abs() < 1e-9,
            "undo restores the fade-in"
        );
    }

    #[test]
    fn fade_out_pin_drag_sets_the_audio_fade_as_one_undo_entry() {
        let mut rt = runtime(1440.0, 900.0);
        // Zoom out so the 27 s clip's right edge (and its fade-out pin) is on screen.
        rt.update(|s, _| {
            s.timeline.pixels_per_second = 30.0;
            s.timeline.target_pixels_per_second = 30.0;
            s.timeline.scroll_left = 0.0;
            s.timeline.target_scroll_left = 0.0;
        });
        rt.frame(0.05);
        let id = ClipId::from("clip-narration");
        let before = edit::clip_fades(rt.state.store.project().find_clip(&id).expect("clip")).1;
        let history = rt.state.store.history_len();
        drag(&mut rt, "timeline/clip/clip-narration/fade-out", -30.0, 0.0);
        let clip = rt.state.store.project().find_clip(&id).expect("clip");
        let after = edit::clip_fades(clip).1;
        assert!(
            (after - before - 1.0).abs() < 0.2,
            "dragging the fade-out pin left 30px at 30px/s grows the audio fade-out by ~1s: {before} -> {after}"
        );
        assert_eq!(clip.fade_out, after, "audio fade-out uses the audio field");
        assert_eq!(
            rt.state.store.history_len(),
            history + 1,
            "one drag = one undo entry"
        );
    }

    #[test]
    fn fade_curve_and_pins_render_on_a_faded_clip() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        let id = ClipId::from("clip-screen");
        rt.update(|s, _| {
            let mut project = edit::set_clip_fade(s.store.project(), &id, Edge::Start, 0.5);
            project = edit::set_clip_fade(&project, &id, Edge::End, 0.5);
            s.store = ezdit_model::Store::new(project);
        });
        rt.frame(0.05);

        assert!(
            rt.find("timeline/clip/clip-screen/fade-curve").is_some(),
            "the shaded fade ramp is painted on the clip"
        );
        let (clip_rect, _) = rt.presented("timeline/clip/clip-screen").expect("clip");
        let (pin_rect, _) = rt
            .presented("timeline/clip/clip-screen/fade-in")
            .expect("fade-in pin");
        let pin_center_x = pin_rect[0] + pin_rect[2] * 0.5;
        let expected_x = clip_rect[0] + (0.5 * rt.state.timeline.pixels_per_second) as f32;
        assert!(
            (pin_center_x - expected_x).abs() < 6.0,
            "fade-in pin sits fade_in_px from the clip's left edge: {pin_center_x} vs {expected_x}"
        );
        assert!(
            pin_rect[1] < clip_rect[1] + clip_rect[3] * 0.5,
            "the pin lives in the clip's top band"
        );
        assert!(
            rt.presented("timeline/clip/clip-screen/fade-out").is_some(),
            "fade-out pin renders too"
        );
    }

    #[test]
    fn video_clip_with_embedded_audio_paints_waveform_in_bottom_strip() {
        use ezdit_model::{AssetId, AssetMetadata, MediaKind, ProjectAsset};

        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        rt.update(|s, _| {
            let mut project = s.store.project().clone();
            for track in &mut project.tracks {
                for clip in &mut track.clips {
                    if clip.id == ClipId::from("clip-screen") {
                        clip.media_id = Some(AssetId::from("rec-screen"));
                    }
                }
            }
            let mut metadata = AssetMetadata::image(1920, 1080, "video/mp4");
            metadata.kind = MediaKind::Video;
            metadata.has_audio = true;
            metadata.duration = 27.0;
            metadata.audio_codec = Some("aac".to_owned());
            project.assets = Some(vec![ProjectAsset {
                id: AssetId::from("rec-screen"),
                name: "rec-screen.mp4".to_owned(),
                rel_path: None,
                abs_path: None,
                fingerprint: String::new(),
                metadata,
                extra: Default::default(),
            }]);
            s.store = ezdit_model::Store::new(project);
            s.insert_waveform_peaks_for_test(
                AssetId::from("rec-screen"),
                (0..270).map(|i| ((i % 27) as f64) / 27.0).collect(),
            );
        });
        rt.frame(0.05);

        let key = "timeline/clip/clip-screen/waveform";
        assert!(
            rt.find(key).is_some(),
            "embedded waveform paints on the screen clip"
        );
        let (clip_rect, _) = rt.presented("timeline/clip/clip-screen").expect("clip");
        let (wave_rect, _) = rt.presented(key).expect("waveform strip");
        assert!(
            wave_rect[1] >= clip_rect[1] + clip_rect[3] * 0.5,
            "waveform sits in the bottom band: {wave_rect:?} in {clip_rect:?}"
        );
        assert!(
            (wave_rect[1] + wave_rect[3] - (clip_rect[1] + clip_rect[3])).abs() < 2.0,
            "waveform strip ends at the clip's bottom edge: {wave_rect:?} vs {clip_rect:?}"
        );
        assert!(
            rt.find("timeline/clip/clip-webcam/waveform").is_none(),
            "a clip without an audio-carrying asset gets no waveform"
        );
    }

    #[test]
    fn timeline_auto_fits_all_lanes_until_the_splitter_is_dragged() {
        let mut rt = runtime(1280.0, 800.0);
        assert!(
            rt.state.timeline_h_auto,
            "height auto-fits until a manual resize"
        );
        let content = content_height(&rt.state);
        let viewport = f64::from(rt.state.timeline_h) - TIMELINE_TOOLBAR_HEIGHT - RULER_HEIGHT;
        assert!(
            content <= viewport + 1.0,
            "every lane fits without vertical scrolling: content {content} > viewport {viewport} (h={})",
            rt.state.timeline_h
        );
        assert!(
            f64::from(rt.state.timeline_h)
                <= (800.0_f64 - geometry::TIMELINE_PREVIEW_RESERVE).min(800.0 * 0.62) + 1.0,
            "auto height leaves the preview its reserve: {}",
            rt.state.timeline_h
        );

        let before = rt.state.timeline_h;
        drag(&mut rt, "timeline-splitter", 0.0, -60.0);
        assert!(
            !rt.state.timeline_h_auto,
            "the splitter takes manual control"
        );
        let manual = rt.state.timeline_h;
        assert!(manual > before + 20.0, "splitter drag grew the timeline");
        rt.frame(0.1);
        assert!(
            (rt.state.timeline_h - manual).abs() < 0.5,
            "the manual height is preserved across frames"
        );
    }

    #[test]
    fn audio_strip_renders_above_the_audio_track() {
        let mut rt = runtime(1440.0, 900.0);
        tall_timeline(&mut rt);
        let strip = rt.presented("timeline/strip/audio").expect("AUDIO strip").0;
        let track = rt
            .presented("timeline/track/track-narration")
            .expect("narration track")
            .0;
        assert!(
            strip[1] < track[1],
            "AUDIO strip (y={}) sits above Audio rows (y={})",
            strip[1],
            track[1]
        );
        let video_strip = rt.presented("timeline/strip/video").expect("VIDEO strip").0;
        let screen = rt
            .presented("timeline/track/track-screen")
            .expect("screen track")
            .0;
        assert!(
            video_strip[1] < screen[1],
            "VIDEO strip heads the video group"
        );
    }

    #[test]
    fn empty_project_hides_the_end_marker() {
        let mut rt = runtime(1280.0, 800.0);
        assert!(
            rt.find("timeline/end-marker").is_some(),
            "the demo project draws its end marker"
        );
        rt.update(|state, _| {
            state.store = ezdit_model::Store::new(Project::blank(
                ezdit_model::ProjectId::from("empty"),
                "Untitled",
            ));
        });
        rt.frame(0.05);
        assert!(
            rt.find("timeline/end-marker").is_none(),
            "no phantom t=1.0s marker on an empty project"
        );
    }

    #[test]
    fn track_colors_follow_track_order_and_role() {
        fn track(id: &str, kind: TrackKind, name: &str) -> Track {
            Track {
                id: ezdit_model::TrackId::from(id),
                kind,
                name: name.to_owned(),
                muted: false,
                locked: false,
                clips: Vec::new(),
                extra: Default::default(),
            }
        }
        let mut project = Project::blank(ezdit_model::ProjectId::from("colors"), "Colors");
        project.tracks = vec![
            track("v1", TrackKind::Video, "Video 1"),
            track("v2", TrackKind::Video, "Video 2"),
            track("v3", TrackKind::Video, "Video 3"),
            track("v4", TrackKind::Video, "Video 4"),
            track("a1", TrackKind::Audio, "Audio 1"),
            track("a2", TrackKind::Audio, "Audio 2"),
            track("a3", TrackKind::Audio, "Audio 3"),
            track("a4", TrackKind::Audio, "Audio 4"),
            track("sfx", TrackKind::Audio, "SFX"),
        ];
        let colors: Vec<(Color, Color)> = project
            .tracks
            .iter()
            .map(|track| track_colors(&project, track))
            .collect();
        // Adjacent video and adjacent audio tracks never share an accent or a bed.
        for pair in colors[..8].windows(2) {
            assert_ne!(pair[0].1, pair[1].1, "adjacent accents differ");
            assert_ne!(pair[0].0, pair[1].0, "adjacent beds differ");
        }
        // The documented first-cycle hues, in order.
        assert_eq!(colors[0], crate::theme::video_track_color(0));
        assert_eq!(colors[1], crate::theme::video_track_color(1));
        assert_eq!(colors[2], crate::theme::video_track_color(2));
        assert_eq!(colors[3], crate::theme::video_track_color(3));
        assert_eq!(colors[4], crate::theme::audio_track_color(0));
        assert_eq!(colors[5], crate::theme::audio_track_color(1));
        assert_eq!(colors[6], crate::theme::audio_track_color(2));
        assert_eq!(colors[7], crate::theme::audio_track_color(3));
        // SFX ignores the audio rotation and takes the fuchsia pair.
        assert_eq!(colors[8], crate::theme::sfx_color());
        // A track outside the project falls back to its kind's first colour.
        let orphan = track("v-orphan", TrackKind::Video, "Video 9");
        assert_eq!(track_colors(&project, &orphan), colors[0]);
    }

    #[test]
    fn split_and_delete_enablement_follow_the_playhead_and_selection() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|state, _| state.transport.seek(5.0));
        assert!(can_split(&rt.state), "playhead inside a clip can split");
        assert!(
            !can_delete(&rt.state),
            "nothing selected, nothing to delete"
        );
        click(&mut rt, "timeline/clip/clip-screen");
        assert!(can_delete(&rt.state), "a selected clip can be deleted");
        rt.update(|state, _| state.transport.seek(100.0));
        assert!(
            !can_split(&rt.state),
            "playhead past every clip cannot split"
        );
    }
}
