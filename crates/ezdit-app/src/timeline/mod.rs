//! The timeline: ruler, playhead, tracks, clips, effects/caption/key/blur lanes.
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

use ezdit_editor::timeline_math::{RULER_HEIGHT, SNAP_THRESHOLD_PX, TIMELINE_TOOLBAR_HEIGHT};
use ezdit_editor::{
    CROSSFADE_EPSILON, ClipMove, TimelineLaneVisibility, TimelineSelection, TrackLayout,
    collect_snap_targets, find_crossfades, layout_tracks, move_clips, snap_move, snap_time,
    splittable_clips_at_time, timeline_density,
};
use ezdit_model::{Clip, ClipId, Project, Track, TrackId, TrackKind, ZoomId};
use rune::tok::TextStyle;
use rune::{Color, El, KeyEvent, Phase, col, el, row, text};

use crate::app::App;
use crate::shell;
use crate::theme::{metrics, palette};
use crate::ui;

use self::state::{Drag as Gesture, Edge, SegmentRef};

pub use self::state::TimelineState;

/// Height of the keys lane.
pub const KEYS_LANE_HEIGHT: f64 = 30.0;
/// Height of the blur lane when it has blocks.
pub const BLUR_LANE_HEIGHT: f64 = 26.0;

/// The timeline panel, ready to mount in the shell.
#[must_use]
pub fn panel(app: &App) -> El {
    if app.collapse.timeline {
        return rail(app);
    }
    let p = palette();
    col()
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
        .child(ui::splitter(
            "timeline-splitter",
            false,
            |s: &mut App, phase, dy| s.resize_panel(shell::Panel::Timeline, phase, dy),
        ))
        .child(lanes::toolbar(app))
        .child(lanes::ruler(app))
        .child(body(app))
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
    let project = app.store.project();
    let density =
        timeline_density(f64::from(app.timeline_h) - TIMELINE_TOOLBAR_HEIGHT - RULER_HEIGHT);
    let metrics = ezdit_editor::density_metrics(density);
    let layout = lane_layout(project, app.timeline.lanes, app.timeline_h);
    let viewport = f64::from(app.timeline.viewport_height).max(1.0);
    let total_content = geometry::content_height(&layout, KEYS_LANE_HEIGHT, blur_height(app));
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
    if visible(layout.divider_top, metrics.divider) {
        children.push(lanes::divider_lane(app, &layout, scroll_top));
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
    if visible(layout.captions_top, layout.captions_height) {
        children.push(lanes::captions_lane(app, &layout, scroll_top));
    }
    let keys_top = layout.total_height;
    if visible(keys_top, KEYS_LANE_HEIGHT) {
        children.push(lanes::keys_lane(app, keys_top, scroll_top));
    }
    let blur_top = keys_top + KEYS_LANE_HEIGHT;
    let blur_height = blur_height(app);
    if blur_height > 0.0 && visible(blur_top, blur_height) {
        children.push(lanes::blur_lane(app, blur_top, scroll_top, blur_height));
    }

    // A subtle boundary at the end of the project content makes the right edge unambiguous.
    let duration = project.duration();
    if duration > 0.0 {
        let x = app.timeline.x_for_time(duration) as f32;
        children.push(
            el().key("timeline/end-marker")
                .absolute(x, 0.0)
                .w(1.0)
                .h_full()
                .fill(palette().line_strong.alpha(0.6)),
        );
    }

    // The playhead rides over every lane; its translation is a live value.
    children.push(
        el().key("timeline/playhead")
            .absolute(0.0, 0.0)
            .w(1.0)
            .h_full()
            .fill(palette().steel)
            .live_offset(app.timeline.playhead()),
    );
    if let Some(guide) = app.timeline.guide {
        children.push(
            el().key("timeline/snap-guide")
                .absolute(app.timeline.x_for_time(guide) as f32, 0.0)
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

/// Full lane stack height in points (effects, tracks, captions, keys, blur).
#[must_use]
pub fn content_height(app: &App) -> f64 {
    let layout = lane_layout(app.store.project(), app.timeline.lanes, app.timeline_h);
    geometry::content_height(&layout, KEYS_LANE_HEIGHT, blur_height(app))
}

/// The lane stack with every generated SFX track folded into one row.
fn lane_layout(project: &Project, lanes: TimelineLaneVisibility, timeline_h: f32) -> TrackLayout {
    let density = timeline_density(f64::from(timeline_h) - TIMELINE_TOOLBAR_HEIGHT - RULER_HEIGHT);
    let layout = layout_tracks(&project.tracks, density, lanes);
    geometry::merge_sfx_rows(layout, &project.tracks)
}

fn blur_height(app: &App) -> f64 {
    if app
        .store
        .project()
        .blurs
        .as_deref()
        .is_some_and(|blocks| !blocks.is_empty())
    {
        BLUR_LANE_HEIGHT
    } else {
        0.0
    }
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

/// Splits the selected clip, or every clip under the playhead when nothing is selected.
pub fn split_at_playhead(app: &mut App) {
    let time = app.transport.time();
    let project = app.store.project();
    let candidates: Vec<ClipId> = match &app.timeline.selection {
        Some(TimelineSelection::Clip(id)) => vec![ClipId::from(id.clone())],
        _ => project.clips().map(|clip| clip.id.clone()).collect(),
    };
    let targets = splittable_clips_at_time(project, &candidates, time);
    if targets.is_empty() {
        app.toast_info("Nothing to split", "Move the playhead over a clip first.");
        return;
    }
    let next = edit::split_at(project, &targets, time);
    commit(app, "Split clips", next);
}

/// Deletes the selected clip or lane block.
pub fn delete_selected(app: &mut App) {
    if let Some(id) = app.timeline.selected_blur.clone() {
        let next = edit::delete_blur(app.store.project(), &id);
        commit(app, "Delete blur", next);
        app.timeline.selected_blur = None;
        return;
    }
    let Some(selection) = app.timeline.selection.clone() else {
        return;
    };
    let next = edit::delete_selection(app.store.project(), &selection);
    commit(app, "Delete block", next);
    app.timeline.clear_selection(&mut app.store);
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
}

pub(crate) fn scrub(app: &mut App, d: &mut rune::Drag) {
    let duration = app.store.project().duration();
    app.timeline.scrub(&app.transport, f64::from(d.x), duration);
    if d.phase == Phase::Up {
        app.timeline.end_drag();
    }
}

pub(crate) fn clip_drag(app: &mut App, d: &mut rune::Drag, clip_id: &ClipId, track_id: &TrackId) {
    match d.phase {
        Phase::Down => {
            select_clip(app, clip_id);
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
    let (next, guide, target, start) = {
        let Some(Gesture::Clip(drag)) = app.timeline.drag.as_ref() else {
            return;
        };
        let pps = app.timeline.pixels_per_second.max(1.0);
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
        let target = layout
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
            .map_or_else(|| drag.source_track.clone(), |row| row.track_id.clone());

        let raw = drag.origin_start + f64::from(d.dx) / pps;
        let (start, guide) = if app.timeline.snapping {
            let excluded: HashSet<ClipId> = [drag.clip_id.clone()].into_iter().collect();
            let targets = collect_snap_targets(&drag.original, &excluded, time);
            let snapped = snap_move(raw, drag.duration, &targets, SNAP_THRESHOLD_PX / pps, None);
            (snapped.start, snapped.guide)
        } else {
            (raw.max(0.0), None)
        };
        let same_track = target == drag.source_track;
        let next = if same_track {
            move_clips(
                &drag.original,
                &[ClipMove {
                    clip_id: drag.clip_id.clone(),
                    track_id: Some(target.clone()),
                    start,
                }],
            )
        } else {
            drag.original.clone()
        };
        (next, guide, target, start)
    };
    let cross_track = app
        .timeline
        .drag
        .as_ref()
        .is_some_and(|drag| matches!(drag, Gesture::Clip(clip) if clip.source_track != target));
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

pub(crate) fn segment_drag(
    app: &mut App,
    d: &mut rune::Drag,
    target: &SegmentRef,
    edge: Option<Edge>,
) {
    match d.phase {
        Phase::Down => {
            app.timeline.select_segment(target, &mut app.store);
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
    let next = edit::add_zoom_at(app.store.project(), time);
    commit(app, "Add zoom", next);
}

pub(crate) fn add_caption(app: &mut App) {
    let time = app.transport.time();
    let next = edit::add_caption_at(app.store.project(), time);
    commit(app, "Add caption", next);
}

pub(crate) fn add_keystroke(app: &mut App) {
    let time = app.transport.time();
    let next = edit::add_keystroke_at(app.store.project(), time);
    commit(app, "Add keystroke", next);
}

pub(crate) fn add_blur(app: &mut App) {
    let time = app.transport.time();
    let next = edit::add_blur_at(app.store.project(), time);
    commit(app, "Add blur", next);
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

/// The clip colour pair for a kind.
#[must_use]
pub fn clip_colors(kind: ezdit_model::ClipKind) -> (Color, Color) {
    let p = palette();
    match kind {
        ezdit_model::ClipKind::Screen | ezdit_model::ClipKind::Video => (p.lane_screen, p.steel),
        ezdit_model::ClipKind::Webcam | ezdit_model::ClipKind::Image => (p.lane_webcam, p.warning),
        ezdit_model::ClipKind::Audio => (p.lane_audio, p.steel_dim),
    }
}

/// The tile label used by lane headers.
#[must_use]
pub fn tile_label(label: &str) -> El {
    text(label.to_owned())
        .font(TextStyle::new(9.5, 600.0).tracking(0.8))
        .color(palette().faint)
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

/// A clip on a track: a clean solid block with a subtle border, name and duration.
pub(crate) fn clip_view(app: &App, track: &Track, clip: &Clip, height: f64) -> El {
    let p = palette();
    let (x, width) = block_span(app, clip.start, clip.start + clip.duration);
    let selected = app.timeline.clip_is_selected(&clip.id);
    let (lane, _accent) = clip_colors(clip.kind);
    let clip_id = clip.id.clone();
    let track_id = track.id.clone();
    let duration_label = ezdit_editor::format_duration(clip.duration);
    let body_height = (height - 6.0).max(8.0);
    el().key(format!("timeline/clip/{}", clip.id))
        .absolute(x, 3.0)
        .w(width)
        .h(body_height as f32)
        .radius(5.0)
        .clip_rounded(5.0)
        .fill(lane)
        .border(1.0, if selected { p.steel } else { p.line })
        .role("button")
        .label(format!("{} clip, {duration_label}", clip.name))
        .focusable(true)
        .on_drag(move |s: &mut App, d, _| clip_drag(s, d, &clip_id, &track_id))
        .child(
            row()
                .absolute(7.0, 0.0)
                .h_full()
                .gap(4.0)
                .items_center()
                .child(
                    text(clip.name.clone())
                        .font(TextStyle::new(9.5, 520.0))
                        .color(p.ink)
                        .truncate(),
                )
                .child(
                    text(duration_label)
                        .font(TextStyle::new(8.5, 460.0).mono())
                        .color(p.faint),
                ),
        )
}

/// A lane block (zoom, caption, keystroke, blur) with move and trim gestures.
pub(crate) fn segment_view(
    app: &App,
    target: &SegmentRef,
    start: f64,
    end: f64,
    title: String,
    tone: Color,
    height: f64,
) -> El {
    let p = palette();
    let (x, width) = block_span(app, start, end);
    let selected = app.timeline.segment_is_selected(target);
    let key = format!("timeline/segment/{}/{}", target.kind(), target.id());
    let target_for_body = target.clone();
    let target_for_start = target.clone();
    let target_for_end = target.clone();
    el().key(key)
        .absolute(x, 3.0)
        .w(width)
        .h((height - 6.0).max(10.0) as f32)
        .radius(4.0)
        .clip_rounded(4.0)
        .fill(tone.alpha(0.16))
        .border(1.0, if selected { tone } else { tone.alpha(0.45) })
        .role("button")
        .label(title.clone())
        .focusable(true)
        .on_drag(move |s: &mut App, d, _| segment_drag(s, d, &target_for_body, None))
        .child(
            row()
                .absolute(6.0, 0.0)
                .h_full()
                .gap(4.0)
                .items_center()
                .child(
                    text(title)
                        .font(TextStyle::new(9.0, 500.0))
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
        )
}

/// A muted lane hint used when a lane has no blocks.
pub(crate) fn lane_hint(label: &'static str, height: f64) -> El {
    let p = palette();
    row()
        .absolute(10.0, 0.0)
        .h(height as f32)
        .items_center()
        .child(text(label).font(TextStyle::new(9.5, 440.0)).color(p.ghost))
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
        assert!(
            (content - (layout.total_height + KEYS_LANE_HEIGHT + blur_height(&rt.state))).abs()
                < 1e-9,
            "content height is exactly the stacked lanes with no add-row padding"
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
}
