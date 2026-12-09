//! The editor shell: header, media panel, stage, inspector and timeline.
//!
//! Layout follows the PWA (48 pt header, 40 pt collapsed rails) but panels collapse on Rune
//! springs rather than CSS transitions. The media bin, preview stage, inspector and timeline are
//! the real modules mounted here; this file owns the frame around them (header controls, rails,
//! splitters and transport bar). There is deliberately no bottom status bar.

use rune::tok::TextStyle;
use rune::{El, col, el, icon, row, text};

use crate::app::App;
use crate::icons;
use crate::inspector::LeftTab;
use crate::theme::{metrics, motion, palette};
use crate::ui::{self, Size, Variant};

const PANEL_HEADER_H: f32 = 34.0;

/// The 48 pt header: project breadcrumb, save state, history, record and Export.
pub fn header(app: &App) -> El {
    let p = palette();
    let project = app.store.project();
    let can_undo = app.store.can_undo();
    let can_redo = app.store.can_redo();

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
                        .color(p.faint),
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
        .child(ui::button_with_icon(
            &icons::Download,
            "Export",
            Variant::Primary,
            Size::Sm,
            |s: &mut App| s.open_export(),
        ));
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
        band = band.child(left_panel(app)).child(ui::splitter(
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
                .color(if active { p.ink } else { p.faint }),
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

/// Aspect presets offered in the preview header.
const ASPECTS: &[(&str, u32, u32)] = &[
    ("16:9", 1920, 1080),
    ("9:16", 1080, 1920),
    ("1:1", 1080, 1080),
    ("4:3", 1440, 1080),
];

fn aspect_index(app: &App) -> usize {
    let canvas = app.store.project().canvas;
    let ratio = f64::from(canvas.width) / f64::from(canvas.height.max(1));
    let wanted = [16.0 / 9.0, 9.0 / 16.0, 1.0, 4.0 / 3.0];
    wanted
        .iter()
        .position(|value| (value - ratio).abs() < 0.02)
        .unwrap_or(0)
}

fn header_chip(label: impl Into<String>, key: &'static str) -> El {
    let p = palette();
    row()
        .key(key)
        .h(20.0)
        .px(7.0)
        .radius(5.0)
        .items_center()
        .fill(p.sunken)
        .border(1.0, p.line)
        .child(
            text(label.into())
                .font(TextStyle::new(9.5, 500.0).mono())
                .color(p.faint),
        )
}

fn aspect_switcher(app: &App) -> El {
    let p = palette();
    let active = aspect_index(app);
    let mut group = row()
        .key("preview/aspect")
        .role("radiogroup")
        .gap(2.0)
        .padding(2.0)
        .radius(7.0)
        .fill(p.sunken)
        .border(1.0, p.line);
    for (index, (label, width, height)) in ASPECTS.iter().enumerate() {
        let (label, width, height) = (*label, *width, *height);
        let on = index == active;
        group = group.child(
            el().key(format!("preview/aspect/{index}"))
                .role("radio")
                .label(label)
                .checked(on)
                .focusable(true)
                .h(20.0)
                .px(7.0)
                .radius(5.0)
                .items_center()
                .justify_center()
                .fill(if on { p.raised } else { rune::Color::default() })
                .hover_fill(if on { p.raised } else { p.hover })
                .motion(motion::CONTROL)
                .on_press(move |s: &mut App| s.set_canvas_aspect(width, height))
                .child(text(label).font(TextStyle::new(9.5, 520.0)).color(if on {
                    p.ink
                } else {
                    p.faint
                })),
        );
    }
    group
}

fn view_pill(
    label: &'static str,
    key: &'static str,
    active: bool,
    on_press: impl Fn(&mut App) + 'static,
) -> El {
    let p = palette();
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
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
                .color(if active { p.steel_bright } else { p.faint }),
        )
}

fn preview_header(app: &App) -> El {
    let p = palette();
    let canvas = app.store.project().canvas;
    let manual = app.preview.view.effective().scale;
    let actual = app.preview.view.is_manual() && (manual - 1.0).abs() < 1e-3;
    let fit = !app.preview.view.is_manual();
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
        .child(aspect_switcher(app))
        .child(header_chip(
            format!("{}p · {:.0}fps", canvas.height, canvas.fps),
            "preview/format",
        ))
        .child(el().w(1.0).h(16.0).mx(2.0).fill(p.line))
        .child(
            row()
                .key("preview/zoom")
                .gap(2.0)
                .child(view_pill("Fit", "preview/zoom/fit", fit, |s: &mut App| {
                    s.preview_fit();
                }))
                .child(view_pill(
                    "100%",
                    "preview/zoom/actual",
                    actual,
                    |s: &mut App| s.preview_actual_size(),
                ))
                .child(view_pill(
                    "Center",
                    "preview/zoom/center",
                    false,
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
