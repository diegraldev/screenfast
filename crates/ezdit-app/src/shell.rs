//! The editor shell: header, media panel, stage, inspector, timeline and status bar.
//!
//! Layout follows the PWA (48 pt header, 40 pt collapsed rails, 24 pt status bar) but panels
//! collapse on Rune springs rather than CSS transitions. The media bin, preview stage,
//! inspector and timeline are the real modules mounted here; this file owns the frame
//! around them (header controls, rails, splitters, transport bar and status).

use rune::tok::TextStyle;
use rune::{El, Side, col, el, icon, row, text};

use crate::app::App;
use crate::icons;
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
            ui::icon_button(&icons::PanelLeft, "Media panel", Size::Sm, |s: &mut App| {
                s.toggle_media()
            })
            .opacity(if s_is_collapsed(app, Panel::Media) {
                1.0
            } else {
                0.6
            }),
        )
        .child(
            ui::icon_button(&icons::PanelRight, "Inspector", Size::Sm, |s: &mut App| {
                s.toggle_inspector()
            })
            .opacity(if s_is_collapsed(app, Panel::Inspector) {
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

/// The middle band: media panel, stage and inspector.
pub fn body(app: &App) -> El {
    let p = palette();
    let mut band = row()
        .key("body")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(p.canvas)
        .child(media_panel(app));
    if !app.collapse.media {
        band = band.child(ui::splitter(
            "media-splitter",
            true,
            |s: &mut App, phase, dx| s.resize_panel(Panel::Media, phase, dx),
        ));
    }
    band = band.child(stage(app));
    if !app.collapse.inspector {
        band = band.child(ui::splitter(
            "inspector-splitter",
            true,
            |s: &mut App, phase, dx| s.resize_panel(Panel::Inspector, phase, dx),
        ));
    }
    band.child(inspector_panel(app))
}

fn media_panel(app: &App) -> El {
    if app.collapse.media {
        return rail(
            "media",
            Panel::Media,
            "Media",
            &icons::FolderOpen,
            Side::Left,
        );
    }
    crate::media::panel::view(app).w(app.media_w)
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
        .child(
            row()
                .h(PANEL_HEADER_H)
                .px(12.0)
                .items_center()
                .gap(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
                .child(
                    text("Preview")
                        .font(TextStyle::new(11.0, 560.0))
                        .color(p.muted),
                ),
        )
        .child(
            el().grow(1.0)
                .min_h(0.0)
                .w_full()
                .padding(18.0)
                .items_stretch()
                .child(preview),
        )
        .child(transport_bar(app))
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
        .child(ui::segmented(
            &["Fit", "Fill"],
            app.settings.fit,
            |s: &mut App, index| s.set_fit(index),
        ))
}

fn inspector_panel(app: &App) -> El {
    if app.collapse.inspector {
        return rail(
            "inspector",
            Panel::Inspector,
            "Inspector",
            &icons::PanelRight,
            Side::Right,
        );
    }
    el().key("inspector-slot")
        .w(app.inspector_w)
        .h_full()
        .min_w(0.0)
        .child(crate::inspector::view(app))
}

fn rail(
    key: &'static str,
    panel: Panel,
    label: &'static str,
    glyph: &'static rune::Icon,
    side: Side,
) -> El {
    let p = palette();
    let chevron = match side {
        Side::Left => &icons::ChevronRight,
        Side::Right => &icons::ChevronLeft,
        _ => &icons::ChevronUp,
    };
    col()
        .key(format!("{key}-rail"))
        .role("button")
        .label(format!("Expand {label} panel"))
        .expanded(false)
        .focusable(true)
        .w(metrics::RAIL_W)
        .h_full()
        .py(10.0)
        .gap(10.0)
        .items_center()
        .fill(p.panel)
        .border_sides(
            [
                0.0,
                if matches!(side, Side::Left) { 1.0 } else { 0.0 },
                0.0,
                if matches!(side, Side::Right) {
                    1.0
                } else {
                    0.0
                },
            ],
            p.line,
        )
        .hover_fill(p.panel_raised)
        .motion(motion::PANEL)
        .on_press(move |s: &mut App| match panel {
            Panel::Media => s.toggle_media(),
            Panel::Inspector => s.toggle_inspector(),
            Panel::Timeline => s.toggle_timeline(),
        })
        .child(icon(glyph, 15.0).color(p.faint))
        .child(el().grow(1.0))
        .child(icon(chevron, 11.0).color(p.ghost))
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

/// The 24 pt status bar.
pub fn status(app: &App) -> El {
    let p = palette();
    let project = app.store.project();
    let clips = project.clips().count();
    let duration = project.duration();
    row()
        .key("statusbar")
        .h(metrics::STATUS_H)
        .px(12.0)
        .gap(12.0)
        .items_center()
        .fill(p.panel)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.line)
        .child(
            text(format!(
                "Local · {clips} clip{}",
                if clips == 1 { "" } else { "s" }
            ))
            .font(TextStyle::new(10.0, 440.0))
            .color(p.faint),
        )
        .child(
            row()
                .key("save-status")
                .gap(4.0)
                .items_center()
                .child(icon(&icons::Check, 11.0).color(p.success))
                .child(
                    text(app.save_label.clone())
                        .font(TextStyle::new(10.0, 440.0))
                        .color(p.faint),
                ),
        )
        .child(el().grow(1.0))
        .child(
            text(timecode(duration, project.canvas.fps))
                .font(TextStyle::new(10.0, 460.0).mono())
                .color(p.muted),
        )
        .child(
            row()
                .key("shortcuts-hint")
                .role("button")
                .label("Keyboard shortcuts")
                .focusable(true)
                .h(18.0)
                .px(4.0)
                .gap(4.0)
                .radius(4.0)
                .items_center()
                .hover_fill(p.raised)
                .on_press(|s: &mut App| s.open_cheatsheet())
                .child(ui::kbd("?"))
                .child(
                    text("Shortcuts")
                        .font(TextStyle::new(10.0, 440.0))
                        .color(p.faint),
                ),
        )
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
