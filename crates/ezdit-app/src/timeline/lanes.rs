//! Toolbar, ruler and the stacked lanes of the timeline.

use ezdit_editor::timeline_math::{
    LABEL_WIDTH as LANE_LABEL_WIDTH, RULER_HEIGHT, TIMELINE_TOOLBAR_HEIGHT,
};
use ezdit_editor::{
    TrackLayout, TrackLayoutRow, build_ticks, clip_intersects_range, timeline_density,
};
use ezdit_model::TrackKind;
use rune::tok::TextStyle;
use rune::{El, col, el, row, text};

use crate::app::App;
use crate::icons;
use crate::theme::{Palette, palette};
use crate::ui::{self, Size};

use super::state::LaneAddMenu;
use super::{
    SegmentRef, add_keystroke, add_track, clip_view, crossfade_marks, keystroke_title, lane,
    lane_action, paint, segment_view, tile_label, toggle_lock, toggle_mute, zoom_ref, zoom_title,
};

/// The timeline toolbar.
///
/// Transport (Play/Pause, timecode, Fit/Fill) lives in the preview's single transport bar;
/// this row only carries editing and zoom tools so the two bars never repeat each other.
pub(super) fn toolbar(app: &App) -> El {
    let p = palette();
    let can_split = super::can_split(app);
    let can_delete = super::can_delete(app);
    row()
        .key("timeline/toolbar")
        .w_full()
        .h(TIMELINE_TOOLBAR_HEIGHT as f32)
        .px(8.0)
        .gap(5.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(
            ui::icon_button(
                &icons::Scissors,
                "Split at playhead",
                Size::Sm,
                |s: &mut App| super::split_at_playhead(s),
            )
            .key("timeline/toolbar/split")
            .disabled(!can_split)
            .opacity(if can_split { 1.0 } else { 0.35 }),
        )
        .child(
            ui::icon_button(
                &icons::Trash,
                "Delete selection",
                Size::Sm,
                |s: &mut App| super::delete_selected(s),
            )
            .key("timeline/toolbar/delete")
            .disabled(!can_delete)
            .opacity(if can_delete { 1.0 } else { 0.35 }),
        )
        .child(snap_toggle(app))
        .child(el().grow(1.0))
        .child(
            ui::icon_button(&icons::ZoomOut, "Zoom out", Size::Sm, |s: &mut App| {
                let duration = s.store.project().duration();
                s.timeline.zoom_by(0.7, None, duration)
            })
            .key("timeline/toolbar/zoom-out"),
        )
        .child(
            ui::slider(
                "timeline/zoom-slider",
                app.timeline.zoom_fraction() as f32,
                0.0,
                1.0,
                |s: &mut App, value| {
                    let duration = s.store.project().duration();
                    s.timeline
                        .zoom_fraction_to(f64::from(value), None, duration)
                },
            )
            .w(92.0),
        )
        .child(
            ui::icon_button(&icons::ZoomIn, "Zoom in", Size::Sm, |s: &mut App| {
                let duration = s.store.project().duration();
                s.timeline.zoom_by(1.4, None, duration)
            })
            .key("timeline/toolbar/zoom-in"),
        )
        .child(
            ui::icon_button(&icons::Maximize, "Fit timeline", Size::Sm, |s: &mut App| {
                let duration = s.store.project().duration();
                s.timeline.fit(duration)
            })
            .key("timeline/toolbar/fit"),
        )
        .child(divider(p))
        .child(
            ui::icon_button(
                &icons::PanelBottom,
                "Collapse timeline",
                Size::Sm,
                |s: &mut App| s.toggle_timeline(),
            )
            .key("timeline/toolbar/collapse"),
        )
}

fn snap_toggle(app: &App) -> El {
    let p = palette();
    let on = app.timeline.snapping;
    el().key("timeline/toolbar/snap")
        .role("switch")
        .label("Magnetic snapping")
        .help("Snap clips and blocks to edges, the playhead and the grid")
        .checked(on)
        .focusable(true)
        .size(24.0, 24.0)
        .radius(6.0)
        .items_center()
        .justify_center()
        .fill(if on {
            p.steel_soft
        } else {
            rune::Color::default()
        })
        .hover_fill(p.raised)
        .on_press(|s: &mut App| s.timeline.snapping = !s.timeline.snapping)
        .child(rune::icon(&icons::Crosshair, 13.0).color(if on { p.steel } else { p.faint }))
}

fn divider(p: &Palette) -> El {
    el().w(1.0).h(16.0).fill(p.line).mx(2.0)
}

/// The ruler: custom tick painting, labels and the live playhead flag.
pub(super) fn ruler(app: &App) -> El {
    let p = palette();
    let project = app.store.project();
    let duration = project.duration().max(1.0);
    let scroll = app.timeline.scroll_left;
    let pps = app.timeline.pixels_per_second;
    let ticks = build_ticks(duration, pps, Some(app.timeline.visible_range()));
    let ticks_for_paint = ticks.clone();
    let major = p.line_strong;
    let minor = p.line;
    let canvas = rune::canvas_with(move |size, _| {
        paint::ruler_shape(size, &ticks_for_paint, scroll, pps, 0.0, major, minor)
    })
    .key("timeline/ruler-ticks")
    .absolute(0.0, 0.0)
    .w_full()
    .h_full();

    let mut labels = Vec::new();
    let right = if app.timeline.viewport_width > 0.0 {
        f64::from(app.timeline.viewport_width) - LANE_LABEL_WIDTH - 20.0
    } else {
        4000.0
    };
    for tick in ticks.iter().filter(|tick| tick.major) {
        let x = ezdit_editor::time_to_x(tick.time, pps) - scroll;
        if x < -40.0 || x > right {
            continue;
        }
        if let Some(label) = &tick.label {
            labels.push(
                text(label.clone())
                    .font(TextStyle::new(8.5, 460.0).mono())
                    .color(p.faint)
                    .absolute(x as f32 + 3.0, 3.0),
            );
        }
    }

    row()
        .key("timeline/ruler")
        .w_full()
        .h(RULER_HEIGHT as f32)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(
            row()
                .w(LANE_LABEL_WIDTH as f32)
                .h_full()
                .px(8.0)
                .items_center()
                .fill(p.surface)
                .border_sides([0.0, 1.0, 0.0, 0.0], p.line),
        )
        .child(
            el().key("timeline/ruler-content")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .clip_rounded(0.0)
                .cursor(rune::Cursor::ResizeEw)
                .on_drag(|s: &mut App, d, _| super::scrub(s, d))
                .children(labels)
                .child(canvas)
                .child(
                    el().key("timeline/playhead-flag")
                        .absolute(0.0, 0.0)
                        .w(1.0)
                        .h_full()
                        .fill(p.steel)
                        .live_offset(app.timeline.playhead_ruler()),
                )
                .child(
                    el().absolute(0.0, 0.0)
                        .w(7.0)
                        .h(5.0)
                        .radius(1.0)
                        .fill(p.steel)
                        .live_offset(app.timeline.playhead_ruler()),
                ),
        )
}

/// The effects lane with zoom and blur blocks.
pub(super) fn effects_lane(app: &App, layout: &TrackLayout, scroll_top: f64) -> El {
    let p = palette();
    let height = layout.effects_height;
    let top = layout.effects_top - scroll_top;
    let label = row()
        .grow(1.0)
        .items_center()
        .gap(6.0)
        .child(rune::icon(&icons::Sparkles, 12.0).color(p.accent_blur))
        .child(tile_label("EFFECTS"))
        .child(el().size(6.0, 6.0).radius(3.0).fill(p.accent_zoom))
        .child(el().size(6.0, 6.0).radius(3.0).fill(p.accent_blur))
        .child(el().grow(1.0))
        .child(
            lane_action(
                "Add effect at playhead",
                &icons::Plus,
                "Add a zoom or blur at the playhead",
                |s: &mut App| s.timeline.toggle_add_menu(LaneAddMenu::Effects),
            )
            .key("timeline/lane/effects/add"),
        );
    let mut blocks = Vec::new();
    if !layout.effects_collapsed {
        let range = app.timeline.visible_range();
        if let Some(zooms) = app.store.project().zooms.as_deref() {
            for zoom in zooms {
                if !clip_intersects_range(zoom.start, zoom.end - zoom.start, range) {
                    continue;
                }
                blocks.push(segment_view(
                    app,
                    &zoom_ref(zoom),
                    zoom.start,
                    zoom.end,
                    zoom_title(zoom),
                    crate::theme::zoom_color(),
                    height,
                ));
            }
        }
        if let Some(blurs) = app.store.project().blurs.as_deref() {
            for block in blurs {
                if !clip_intersects_range(block.start, block.duration, range) {
                    continue;
                }
                blocks.push(segment_view(
                    app,
                    &SegmentRef::Blur(block.id.clone()),
                    block.start,
                    block.start + block.duration,
                    "Blur".to_owned(),
                    crate::theme::blur_color(),
                    height,
                ));
            }
        }
        for segment in &app.store.project().camera_focus {
            if !clip_intersects_range(segment.start, segment.end - segment.start, range) {
                continue;
            }
            blocks.push(segment_view(
                app,
                &SegmentRef::CameraFocus(segment.id.clone()),
                segment.start,
                segment.end,
                "Camera Fullscreen".to_owned(),
                crate::theme::camera_focus_color(),
                height,
            ));
        }
    }
    lane(
        app,
        "timeline/lane/effects".to_owned(),
        top,
        height,
        label,
        blocks,
    )
}

/// A strip between track groups (VIDEO / AUDIO) with an add-track action.
pub(super) fn strip_lane(
    app: &App,
    key: &'static str,
    title: &'static str,
    top: f64,
    height: f64,
    kind: TrackKind,
) -> El {
    let strip_tone = match kind {
        TrackKind::Video => crate::theme::video_track_color(0).1,
        TrackKind::Audio => crate::theme::audio_track_color(0).1,
    };
    let label = row()
        .grow(1.0)
        .items_center()
        .gap(6.0)
        .child(el().size(4.0, 12.0).radius(2.0).fill(strip_tone))
        .child(tile_label(title))
        .child(el().grow(1.0))
        .child(lane_action(
            match kind {
                TrackKind::Video => "Add video track",
                TrackKind::Audio => "Add audio track",
            },
            &icons::Plus,
            "Add a track",
            move |s: &mut App| add_track(s, kind),
        ));
    lane(app, key.to_owned(), top, height, label, Vec::new())
}

/// The label column for a track: glyph, name and the mute/lock switches.
fn track_header(
    track_id: ezdit_model::TrackId,
    (glyph, tone): (&'static rune::text::Icon, rune::Color),
    name: &str,
    muted: bool,
    locked: bool,
    on_mute: impl Fn(&mut App) + 'static,
    on_lock: impl Fn(&mut App) + 'static,
) -> El {
    let p = palette();
    row()
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .child(el().size(4.0, 16.0).radius(2.0).fill(tone))
        .child(rune::icon(glyph, 12.0).color(tone))
        .child(
            text(name.to_owned())
                .font(TextStyle::new(10.5, 500.0))
                .color(if locked { p.ghost } else { p.muted })
                .truncate(),
        )
        .child(el().grow(1.0))
        .child(
            el().key(format!("timeline/track/{}/mute", track_id))
                .role("switch")
                .label(format!("Mute {name}"))
                .checked(muted)
                .focusable(true)
                .size(17.0, 15.0)
                .radius(3.0)
                .items_center()
                .justify_center()
                .fill(if muted {
                    p.warning_soft
                } else {
                    rune::Color::default()
                })
                .hover_fill(p.raised)
                .on_press(move |s: &mut App| on_mute(s))
                .child(
                    text("M")
                        .font(TextStyle::new(8.5, 600.0).mono())
                        .color(if muted { p.warning } else { p.ghost }),
                ),
        )
        .child(
            el().key(format!("timeline/track/{}/lock", track_id))
                .role("switch")
                .label(format!("Lock {name}"))
                .checked(locked)
                .focusable(true)
                .size(17.0, 15.0)
                .radius(3.0)
                .items_center()
                .justify_center()
                .hover_fill(p.raised)
                .on_press(move |s: &mut App| on_lock(s))
                .child(rune::icon(&icons::Lock, 10.0).color(if locked {
                    p.steel
                } else {
                    p.ghost
                })),
        )
}

/// One track: header with mute/lock, clip lane and crossfade seams.
pub(super) fn track_lane(app: &App, row_layout: &TrackLayoutRow, scroll_top: f64) -> El {
    let p = palette();
    let Some(track) = app
        .store
        .project()
        .tracks
        .iter()
        .find(|track| track.id == row_layout.track_id)
    else {
        return el();
    };
    if super::geometry::is_sfx_track(track) {
        return sfx_lane(app, row_layout, scroll_top);
    }
    let top = row_layout.top - scroll_top;
    let height = row_layout.height;
    let glyph = match track.kind {
        TrackKind::Audio => &icons::Mic,
        TrackKind::Video if track.name.eq_ignore_ascii_case("webcam") => &icons::Video,
        TrackKind::Video => &icons::Monitor,
    };
    let tone = super::track_colors(app.store.project(), track).1;
    let label = track_header(
        track.id.clone(),
        (glyph, tone),
        &track.name,
        track.muted,
        track.locked,
        {
            let id = track.id.clone();
            move |s: &mut App| toggle_mute(s, &id)
        },
        {
            let id = track.id.clone();
            move |s: &mut App| toggle_lock(s, &id)
        },
    );

    let range = app.timeline.visible_range();
    let mut blocks = Vec::new();
    for clip in &track.clips {
        if !clip_intersects_range(clip.start, clip.duration, range) {
            continue;
        }
        blocks.push(clip_view(app, track, clip, height));
    }
    blocks.extend(crossfade_marks(app, track, height));
    if app.timeline.pending_drop_track() == Some(&track.id) {
        blocks.push(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(p.steel_soft)
                .border(1.0, p.steel),
        );
    }

    lane(
        app,
        format!("timeline/track/{}", track.id),
        top,
        height,
        label,
        blocks,
    )
}

/// The unified SFX lane: clicks and typing sounds share one clean row of solid blocks.
pub(super) fn sfx_lane(app: &App, row_layout: &TrackLayoutRow, scroll_top: f64) -> El {
    let Some(primary) = app
        .store
        .project()
        .tracks
        .iter()
        .find(|track| track.id == row_layout.track_id)
    else {
        return el();
    };
    let top = row_layout.top - scroll_top;
    let height = row_layout.height;
    let muted = app
        .store
        .project()
        .tracks
        .iter()
        .filter(|track| super::geometry::is_sfx_track(track))
        .all(|track| track.muted);
    let locked = app
        .store
        .project()
        .tracks
        .iter()
        .filter(|track| super::geometry::is_sfx_track(track))
        .all(|track| track.locked);
    let label = track_header(
        primary.id.clone(),
        (&icons::Volume, palette().accent_sfx),
        "SFX",
        muted,
        locked,
        super::toggle_sfx_mute,
        super::toggle_sfx_lock,
    );
    let range = app.timeline.visible_range();
    let mut blocks = Vec::new();
    for track in app
        .store
        .project()
        .tracks
        .iter()
        .filter(|track| super::geometry::is_sfx_track(track))
    {
        for clip in &track.clips {
            if !clip_intersects_range(clip.start, clip.duration, range) {
                continue;
            }
            blocks.push(clip_view(app, track, clip, height));
        }
    }
    lane(
        app,
        "timeline/lane/sfx".to_owned(),
        top,
        height,
        label,
        blocks,
    )
}

/// The thin divider between the video and audio groups.
pub(super) fn divider_lane(app: &App, layout: &TrackLayout, scroll_top: f64) -> El {
    let p = palette();
    let top = layout.divider_top - scroll_top;
    let height = ezdit_editor::density_metrics(density(app.timeline_h)).divider;
    let label = row().grow(1.0).child(el().h(1.0).w_full().fill(p.line));
    lane(
        app,
        "timeline/divider".to_owned(),
        top,
        height,
        label,
        vec![el().absolute(0.0, 0.0).w_full().h_full().fill(p.panel)],
    )
}

/// The unified TEXT lane: captions (sky-cyan) and keystrokes (gold) share one lane,
/// packed into sub-rows so overlapping blocks never obscure each other.
pub(super) fn text_lane(app: &App, layout: &TrackLayout, scroll_top: f64) -> El {
    let p = palette();
    let project = app.store.project();
    let height = super::text_lane_height_for(project, layout);
    let top = layout.captions_top - scroll_top;
    let label = row()
        .grow(1.0)
        .items_center()
        .gap(6.0)
        .child(rune::icon(&icons::Captions, 12.0).color(p.accent_caption))
        .child(tile_label("TEXT"))
        .child(el().size(6.0, 6.0).radius(3.0).fill(p.accent_caption))
        .child(el().size(6.0, 6.0).radius(3.0).fill(p.accent_keys))
        .child(el().grow(1.0))
        .child(
            lane_action(
                "Add text at playhead",
                &icons::Plus,
                "Add a caption or keystroke at the playhead",
                |s: &mut App| s.timeline.toggle_add_menu(LaneAddMenu::Text),
            )
            .key("timeline/lane/text/add"),
        );
    let mut blocks = Vec::new();
    if !layout.captions_collapsed {
        let spans = super::text_spans(project);
        let (rows, row_count) = super::geometry::pack_text_rows(&spans);
        let range = app.timeline.visible_range();
        for (index, caption) in project.captions.iter().enumerate() {
            if !clip_intersects_range(caption.start, caption.end - caption.start, range) {
                continue;
            }
            let rect = super::geometry::text_pill_rect(rows[index], row_count, height);
            blocks.push(super::segment_view_at(
                app,
                &SegmentRef::Caption(caption.id.clone()),
                caption.start,
                caption.end,
                caption.text.clone(),
                crate::theme::caption_color(),
                rect,
            ));
        }
        let keystroke_offset = project.captions.len();
        for (index, chip) in project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            if !clip_intersects_range(chip.start, chip.end - chip.start, range) {
                continue;
            }
            let rect =
                super::geometry::text_pill_rect(rows[keystroke_offset + index], row_count, height);
            blocks.push(super::segment_view_at(
                app,
                &SegmentRef::Keystroke(chip.id.clone()),
                chip.start,
                chip.end,
                keystroke_title(chip),
                crate::theme::keys_color(),
                rect,
            ));
        }
    }
    lane(
        app,
        "timeline/lane/text".to_owned(),
        top,
        height,
        label,
        blocks,
    )
}

/// Anchored picker popover for the Effects and Captions `+` buttons.
pub(super) fn add_menu_popover(app: &App) -> Option<El> {
    let menu = app.timeline.add_menu?;
    let (anchor, content) = match menu {
        LaneAddMenu::Effects => (
            "timeline/lane/effects/add",
            col()
                .gap(2.0)
                .child(ui::menu_row(
                    "timeline/add-menu/zoom".to_owned(),
                    &icons::ZoomIn,
                    "Add Zoom",
                    "1.25×",
                    "",
                    false,
                    |s: &mut App| {
                        s.timeline.add_menu = None;
                        super::add_zoom(s);
                    },
                ))
                .child(ui::menu_row(
                    "timeline/add-menu/blur".to_owned(),
                    &icons::Eye,
                    "Add Blur",
                    "",
                    "",
                    false,
                    |s: &mut App| {
                        s.timeline.add_menu = None;
                        super::add_blur(s);
                    },
                ))
                .child(ui::menu_row(
                    "timeline/add-menu/camera-focus".to_owned(),
                    &icons::Maximize,
                    "Add Camera Fullscreen",
                    "3.0s",
                    "",
                    false,
                    |s: &mut App| {
                        s.timeline.add_menu = None;
                        super::add_camera_focus(s);
                    },
                )),
        ),
        LaneAddMenu::Text => (
            "timeline/lane/text/add",
            col()
                .gap(2.0)
                .child(ui::menu_row(
                    "timeline/add-menu/caption".to_owned(),
                    &icons::Captions,
                    "Add caption",
                    "",
                    "",
                    false,
                    |s: &mut App| {
                        s.timeline.add_menu = None;
                        super::add_caption(s);
                    },
                ))
                .child(ui::menu_row(
                    "timeline/add-menu/keystroke".to_owned(),
                    &icons::Keyboard,
                    "Add keystroke",
                    "",
                    "",
                    false,
                    |s: &mut App| {
                        s.timeline.add_menu = None;
                        add_keystroke(s);
                    },
                ))
                .child(ui::menu_row(
                    "timeline/add-menu/generate-captions".to_owned(),
                    &icons::Sparkles,
                    "Generate captions",
                    "Whisper",
                    "",
                    false,
                    |s: &mut App| {
                        s.timeline.add_menu = None;
                        s.open_captions_dialog();
                    },
                )),
        ),
    };
    ui::popover(
        anchor,
        true,
        |s: &mut App| s.timeline.add_menu = None,
        content,
    )
}

/// The density used by the lane stack for a panel height.
#[must_use]
pub fn density(panel_height: f32) -> ezdit_editor::TimelineDensityName {
    timeline_density(f64::from(panel_height) - TIMELINE_TOOLBAR_HEIGHT - RULER_HEIGHT)
}
