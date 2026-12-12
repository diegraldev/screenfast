//! The editor shell: header, media panel, stage, inspector and timeline.
//!
//! Layout follows the PWA (48 pt header, 40 pt collapsed rails) but panels collapse on Rune
//! springs rather than CSS transitions. The media bin, preview stage, inspector and timeline are
//! the real modules mounted here; this file owns the frame around them (header controls, rails,
//! splitters and transport bar). There is deliberately no bottom status bar.

use rune::tok::TextStyle;
use rune::{El, Phase, col, el, icon, row, text};

use crate::app::App;
use crate::icons;
use crate::inspector::LeftTab;
use crate::theme::{metrics, motion, palette};
use crate::ui::{self, Size, Variant};

const PANEL_HEADER_H: f32 = 34.0;

/// Hit thickness of every panel splitter in the shell (points).
///
/// The visible rule stays a crisp 1 pt line centred inside this target, so grabbing
/// a panel edge never needs pixel-hunting. The timeline's auto-fit counts this
/// height (see `timeline::geometry::TIMELINE_SPLITTER_HEIGHT`).
pub const PANEL_SPLITTER_HIT: f32 = 10.0;

/// A panel splitter with a [`PANEL_SPLITTER_HIT`] hit target and a 1 pt visible rule.
///
/// `vertical` is a vertical divider that drags horizontally.
pub fn wide_splitter(
    id: &'static str,
    vertical: bool,
    on_drag: impl Fn(&mut App, Phase, f32) + 'static,
) -> El {
    let p = palette();
    let line = if vertical {
        el().w(1.0).h_full().fill(p.line_strong)
    } else {
        el().h(1.0).w_full().fill(p.line_strong)
    };
    let mut e = el()
        .key(id)
        .role("separator")
        .label("Resize panel")
        .cursor(if vertical {
            rune::Cursor::ResizeEw
        } else {
            rune::Cursor::ResizeNs
        })
        .hit()
        .items_center()
        .justify_center()
        .hover_fill(p.line.alpha(0.35))
        .press_fill(p.steel_soft)
        .on_drag(move |s, d, _| {
            let travel = if vertical { d.dx } else { d.dy };
            on_drag(s, d.phase, travel);
        })
        .child(line);
    e = if vertical {
        e.w(PANEL_SPLITTER_HIT).h_full()
    } else {
        e.w_full().h(PANEL_SPLITTER_HIT)
    };
    e
}

/// The 48 pt header: project breadcrumb, save state, history, record and Export.
pub fn header(app: &App) -> El {
    let p = palette();
    let project = app.store.project();
    let can_undo = app.store.can_undo();
    let can_redo = app.store.can_redo();
    // Exporting an empty project would render a second of black video; the empty
    // stage already offers Record/Import, so Export stays disabled until a clip lands.
    let can_export = project.clips().next().is_some();

    let mut bar = row()
        .key("header")
        .h(metrics::HEADER_H)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .fill(p.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(icon(&icons::LOGO, 24.0).color(p.ink))
        .child(
            text("ScreenFast")
                .font(TextStyle::new(13.0, 580.0).tracking(-0.2))
                .color(p.ink),
        )
        .child(icon(&icons::ChevronRight, 12.0).color(p.ghost))
        .child(
            row()
                .key("project-menu")
                .role("button")
                .label("Project menu")
                .has_popup(rune::HasPopup::Menu)
                .focusable(true)
                .min_w(0.0)
                .h(26.0)
                .px(6.0)
                .gap(5.0)
                .radius(5.0)
                .items_center()
                .hover_fill(p.raised)
                .motion(motion::CONTROL)
                .on_press(|s: &mut App| s.toggle_project_menu())
                .child(
                    text(project.name.clone())
                        .font(TextStyle::new(12.5, 480.0))
                        .color(p.muted)
                        .max_w(240.0)
                        .truncate(),
                )
                .child(icon(&icons::ChevronDown, 12.0).color(p.faint)),
        )
        .child(el().grow(1.0));

    bar = bar
        .child(
            row()
                .gap(5.0)
                .items_center()
                .px(4.0)
                .child(icon(&icons::Check, 11.0).color(p.success))
                .child(
                    text(app.save_label.clone())
                        .font(TextStyle::new(10.5, 460.0))
                        .color(p.faint)
                        .max_w(180.0)
                        .truncate(),
                ),
        )
        .child(divider())
        .child(
            ui::icon_button(
                &icons::PanelLeft,
                "Options panel",
                Size::Sm,
                |s: &mut App| s.toggle_media(),
            )
            .opacity(if s_is_collapsed(app, Panel::Media) {
                1.0
            } else {
                0.6
            }),
        )
        .child(divider())
        .child(
            ui::icon_button(&icons::Undo, "Undo", Size::Sm, |s: &mut App| s.undo())
                .disabled(!can_undo)
                .opacity(if can_undo { 1.0 } else { 0.35 }),
        )
        .child(
            ui::icon_button(&icons::Redo, "Redo", Size::Sm, |s: &mut App| s.redo())
                .disabled(!can_redo)
                .opacity(if can_redo { 1.0 } else { 0.35 }),
        )
        .child(divider())
        .child(ui::icon_button(
            &icons::Help,
            "Keyboard shortcuts",
            Size::Sm,
            |s: &mut App| s.open_cheatsheet(),
        ))
        .child(divider())
        .child(record_button(app))
        .child(
            ui::button_with_icon(
                &icons::Download,
                "Export",
                Variant::Primary,
                Size::Sm,
                |s: &mut App| s.open_export(),
            )
            .key("header/export")
            .disabled(!can_export)
            .opacity(if can_export { 1.0 } else { 0.4 })
            .help(if can_export {
                "Export the project"
            } else {
                "Add a clip before exporting"
            }),
        );
    bar
}

fn divider() -> El {
    el().w(1.0).h(16.0).mx(3.0).fill(palette().line)
}

fn record_button(app: &App) -> El {
    if app.recorder.is_active() {
        return crate::recorder::countdown::recording_strip(&app.recorder, |s: &mut App, msg| {
            s.handle_recorder_msg(msg)
        });
    }
    let p = palette();
    ui::button_with_icon(
        &icons::Dashed,
        "REC",
        Variant::Secondary,
        Size::Sm,
        |s: &mut App| s.open_recorder_setup(),
    )
    .key("recorder/settings")
    .help("Record screen")
    .child(el().size(6.0, 6.0).radius(3.0).fill(p.danger.alpha(0.45)))
}

/// Which panel a toggle refers to.
#[derive(Clone, Copy)]
pub enum Panel {
    /// Left media panel.
    Media,
    /// Right inspector.
    Inspector,
    /// Bottom timeline.
    Timeline,
}

fn s_is_collapsed(app: &App, panel: Panel) -> bool {
    match panel {
        Panel::Media => app.collapse.media,
        Panel::Inspector => app.collapse.inspector,
        Panel::Timeline => app.collapse.timeline,
    }
}

/// The middle band: icon rail, one consolidated options panel and the stage.
///
/// The old right-hand inspector column is gone: every control lives in the single left panel,
/// and the preview canvas takes the whole remaining width.
pub fn body(app: &App) -> El {
    let p = palette();
    let mut band = row()
        .key("body")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(p.canvas)
        .on_layout(|s: &mut App, rect: [f32; 4]| s.responsive_panel_width(rect[2]))
        .child(options_rail(app));
    if !app.collapse.media {
        band = band.child(left_panel(app)).child(wide_splitter(
            "media-splitter",
            true,
            |s: &mut App, phase, dx| s.resize_panel(Panel::Media, phase, dx),
        ));
    }
    band.child(stage(app))
}

/// The narrow vertical icon rail that switches the consolidated options panel.
fn options_rail(app: &App) -> El {
    let p = palette();
    let active = app.inspector_ui.left_tab;
    let mut rail = col()
        .key("options-rail")
        .w(metrics::ICON_RAIL_W)
        .h_full()
        .py(8.0)
        .gap(4.0)
        .items_center()
        .fill(p.panel)
        .border_sides([0.0, 1.0, 0.0, 0.0], p.line);
    for tab in LeftTab::ALL {
        rail = rail.child(rail_item(tab, tab == active && !app.collapse.media));
    }
    rail.child(el().grow(1.0))
}

fn rail_item(tab: LeftTab, active: bool) -> El {
    let p = palette();
    col()
        .key(format!("options-rail/{}", tab.key()))
        .role("tab")
        .label(tab.label())
        .checked(active)
        .focusable(true)
        .w(56.0)
        .py(7.0)
        .gap(3.0)
        .items_center()
        .radius(8.0)
        .fill(if active {
            p.steel_soft
        } else {
            rune::Color::default()
        })
        .border(
            1.0,
            if active {
                p.steel.alpha(0.35)
            } else {
                rune::Color::default()
            },
        )
        .hover_fill(if active { p.steel_soft } else { p.raised })
        .motion(motion::CONTROL)
        .on_press(move |s: &mut App| s.activate_left_tab(tab))
        .child(icon(tab.glyph(), 17.0).color(if active { p.steel_bright } else { p.muted }))
        .child(
            text(tab.label())
                .font(TextStyle::new(9.5, 560.0))
                .color(if active { p.ink } else { p.faint })
                .truncate(),
        )
}

/// The one left options panel: the media bin or the cards for the active rail category.
fn left_panel(app: &App) -> El {
    let p = palette();
    let tab = app.inspector_ui.left_tab;
    let mut panel = col()
        .key("left-panel")
        .w(app.media_w)
        .h_full()
        .min_w(0.0)
        .fill(p.panel)
        .clip_rounded(0.0);
    let context_open = app
        .inspector_ui
        .context
        .as_ref()
        .is_some_and(|context| crate::inspector::context_is_live(app, context));
    if tab == LeftTab::Media && !context_open {
        panel = panel.child(crate::media::panel::view(app));
    } else {
        if !context_open {
            panel = panel.child(options_header(tab));
        }
        panel = panel.child(crate::inspector::options(app, tab));
    }
    panel
}

fn options_header(tab: LeftTab) -> El {
    let p = palette();
    row()
        .key("options-header")
        .h(34.0)
        .px(10.0)
        .gap(7.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(icon(tab.glyph(), 13.0).color(p.steel))
        .child(ui::section_label(tab.title()))
        .child(el().grow(1.0))
        .child(ui::icon_button(
            &icons::ChevronLeft,
            "Collapse options panel",
            Size::Sm,
            |s: &mut App| s.toggle_media(),
        ))
}

fn stage(app: &App) -> El {
    let p = palette();
    let has_clips = app.store.project().clips().next().is_some();

    let mut preview = crate::preview::stage(app);
    if !has_clips {
        preview = preview.child(welcome_state());
    }

    col()
        .key("stage")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(p.canvas)
        .child(preview_header(app))
        .child(
            el().grow(1.0)
                .min_h(0.0)
                .w_full()
                .padding(8.0)
                .items_stretch()
                .child(preview),
        )
        .child(transport_bar(app))
}

fn view_pill(
    label: &'static str,
    key: &'static str,
    active: bool,
    enabled: bool,
    on_press: impl Fn(&mut App) + 'static,
) -> El {
    let p = palette();
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .disabled(!enabled)
        .opacity(if enabled { 1.0 } else { 0.4 })
        .h(20.0)
        .px(7.0)
        .radius(5.0)
        .items_center()
        .justify_center()
        .fill(if active {
            p.steel_soft
        } else {
            rune::Color::default()
        })
        .border(
            1.0,
            if active {
                p.steel.alpha(0.35)
            } else {
                rune::Color::default()
            },
        )
        .hover_fill(if active { p.steel_soft } else { p.raised })
        .motion(motion::CONTROL)
        .on_press(on_press)
        .child(
            text(label)
                .font(TextStyle::new(9.5, 520.0))
                .color(if active { p.steel_bright } else { p.faint })
                .truncate(),
        )
}

/// Whether a visual clip is live at `time` — the only moment Fill/Center have a
/// canvas element to act on.
fn has_visual_clip_at(app: &App, time: f64) -> bool {
    app.store.project().clips().any(|clip| {
        clip.kind != ezdit_model::ClipKind::Audio
            && time >= clip.start
            && time < clip.start + clip.duration
    })
}

fn preview_header(app: &App) -> El {
    let p = palette();
    let canvas_enabled = has_visual_clip_at(app, app.transport.time());
    row()
        .key("preview/header")
        .h(PANEL_HEADER_H)
        .px(10.0)
        .items_center()
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(icon(&icons::Monitor, 13.0).color(p.steel))
        .child(
            text("Preview")
                .font(TextStyle::new(11.0, 560.0))
                .color(p.muted),
        )
        .child(el().grow(1.0))
        // The header carries exactly two actions: Fill the canvas with the primary
        // video element, or centre it where it is. Zoom/aspect/format clutter lives
        // in the Canvas tab now.
        .child(
            row()
                .key("preview/zoom")
                .gap(2.0)
                .child(view_pill(
                    "Fill",
                    "preview/fill",
                    false,
                    canvas_enabled,
                    |s: &mut App| s.preview_fill(),
                ))
                .child(view_pill(
                    "Center",
                    "preview/center",
                    false,
                    canvas_enabled,
                    |s: &mut App| s.preview_center(),
                )),
        )
}

fn welcome_state() -> El {
    crate::preview::welcome()
}

fn transport_bar(app: &App) -> El {
    let p = palette();
    let project = app.store.project();
    let duration = project.duration();
    let time = app.transport.time();
    let progress = if duration > 0.0 {
        (time / duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    row()
        .key("transport")
        .h(34.0)
        .px(10.0)
        // Extra right breathing room so the duration timecode never kisses the
        // window edge at narrow widths.
        .pr(18.0)
        .gap(8.0)
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], p.line)
        // One unified transport: the only Play/Pause control in the shell.
        .child(
            ui::icon_button(
                if app.transport.is_playing() {
                    &icons::Pause
                } else {
                    &icons::Play
                },
                if app.transport.is_playing() {
                    "Pause"
                } else {
                    "Play"
                },
                Size::Sm,
                |s: &mut App| s.toggle_play(),
            )
            .key("transport/play"),
        )
        .child(
            text(timecode(time, project.canvas.fps))
                .font(TextStyle::new(10.5, 500.0).mono())
                .color(p.muted),
        )
        .child(
            row()
                .grow(1.0)
                .h(4.0)
                .radius(2.0)
                .items_center()
                .fill(p.raised)
                .child(el().w_frac(progress).h(4.0).radius(2.0).fill(p.steel))
                .child(el().grow(1.0)),
        )
        .child(
            text(timecode(duration, project.canvas.fps))
                .font(TextStyle::new(10.5, 460.0).mono())
                .color(p.faint),
        )
}

/// The bottom timeline band.
pub fn timeline(app: &App) -> El {
    crate::timeline::panel(app)
}

/// Formats a time as `HH:MM:SS:FF` at a frame rate.
pub fn timecode(time: f64, fps: f64) -> String {
    let fps = if fps.is_finite() && fps > 0.0 {
        fps
    } else {
        60.0
    };
    let total = time.max(0.0);
    let whole = total.floor() as u64;
    let frames = ((total - total.floor()) * fps).round() as u64;
    let frames = frames.min(fps.ceil() as u64 - 1);
    format!(
        "{:02}:{:02}:{:02}:{:02}",
        whole / 3600,
        (whole % 3600) / 60,
        whole % 60,
        frames
    )
}

/// Formats a duration compactly: `0:27`, `1:05`, `1:02:03`.
pub fn duration_label(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The dev performance overlay (F12).
pub fn perf_overlay(app: &App) -> El {
    let p = palette();
    let rows: [(&str, String); 4] = [
        ("fps", format!("{:.0}", app.perf.fps)),
        ("frame", format!("{:.2} ms", app.perf.frame_ms)),
        (
            "mode",
            if app.transport.is_playing() {
                "playing".into()
            } else {
                "idle".into()
            },
        ),
        ("toasts", format!("{}", app.toasts.len())),
    ];
    let mut card = col()
        .key("perf-overlay")
        .pin(None, Some(metrics::HEADER_H + 10.0), Some(10.0), None)
        .w(184.0)
        .padding(9.0)
        .gap(4.0)
        .radius(8.0)
        .fill(p.overlay.alpha(0.94))
        .border(1.0, p.line_strong)
        .shadow(8.0, 22.0, p.scrim)
        .child(
            row()
                .items_center()
                .gap(5.0)
                .child(icon(&icons::Gauge, 12.0).color(p.steel))
                .child(
                    text("PERFORMANCE")
                        .font(TextStyle::new(9.0, 620.0).tracking(0.8))
                        .color(p.steel),
                ),
        );
    for (label, value) in rows {
        card = card.child(
            row()
                .justify_between()
                .items_center()
                .child(
                    text(label.to_string())
                        .font(TextStyle::new(10.0, 440.0))
                        .color(p.faint),
                )
                .child(
                    text(value)
                        .font(TextStyle::new(10.0, 500.0).mono())
                        .color(p.ink),
                ),
        );
    }
    card
}

/// The project dropdown under the breadcrumb.
pub fn project_menu(app: &App) -> Option<El> {
    crate::projects::menu::view(app)
}
