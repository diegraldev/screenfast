//! Recorder setup: the automatic share-screen panel and recording options card.
//!
//! There is no in-app screen-vs-window picker: screen capture is automatic, and where the OS
//! offers a picker dialog (the Linux portal) it decides at record time. All capture
//! devices, frame rate, countdown, telemetry and HUD options live directly inside the setup card.

use std::rc::Rc;

use rune::tok::TextStyle;
use rune::{Align, Color, El, Side, col, el, icon, row, text};

use crate::recorder::state::PhoneCameraUi;

use crate::icons;
use crate::recorder::onboarding::{self, Onboarding, Permission};
use crate::recorder::state::{COUNTDOWNS, FRAME_RATES, Msg, Platform, Recorder};
use crate::theme::{motion, palette};
use crate::ui::{self, Size, Variant};

type Handler<S> = Rc<dyn Fn(&mut S, Msg) + 'static>;

fn handler<S: 'static>(on: impl Fn(&mut S, Msg) + 'static) -> Handler<S> {
    Rc::new(on)
}

/// A soft explanatory note.
pub fn note(message: impl Into<String>) -> El {
    let p = palette();
    text(message.into())
        .font(TextStyle::new(10.0, 430.0))
        .color(p.faint)
        .wrap()
}

/// A section heading.
pub fn heading(label: impl Into<String>) -> El {
    ui::section_label(label)
}

/// A switch row with a one-line description.
pub fn toggle_row<S: 'static>(
    label: impl Into<String>,
    description: impl Into<String>,
    checked: bool,
    on_change: impl Fn(&mut S, bool) + 'static,
) -> El {
    let p = palette();
    col()
        .w_full()
        .gap(2.0)
        .child(ui::toggle(label, checked, on_change))
        .child(
            text(description.into())
                .font(TextStyle::new(10.0, 420.0))
                .color(p.faint)
                .wrap(),
        )
}

/// A label above a full-width control.
pub fn field(label: impl Into<String>, control: El) -> El {
    let p = palette();
    col()
        .w_full()
        .gap(4.0)
        .child(
            text(label.into())
                .font(TextStyle::new(10.5, 520.0))
                .color(p.muted),
        )
        .child(control)
}

/// An owned-option dropdown for device lists, where labels come from the platform.
///
/// The popup mirrors [`crate::ui::select`] but accepts owned strings and reports the option
/// index, since two entries (`Off` and the platform default) share an empty device id.
pub fn dropdown<S: 'static>(
    id: &'static str,
    value: impl Into<String>,
    rows: &[(String, String)],
    open: bool,
    on_toggle: impl Fn(&mut S) + 'static,
    on_pick: impl Fn(&mut S, usize) + 'static,
    on_close: impl Fn(&mut S) + 'static,
) -> El {
    let p = palette();
    let value = value.into();
    let trigger = row()
        .key(id)
        .role("button")
        .label(format!("{value}, change"))
        .has_popup(rune::HasPopup::Listbox)
        .expanded(open)
        .focusable(true)
        .h(26.0)
        .px(8.0)
        .w_full()
        .radius(6.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .fill(p.field)
        .border(1.0, if open { p.line_control } else { p.line })
        .hover_border(p.line_control)
        .motion(motion::CONTROL)
        .on_press(move |s| on_toggle(s))
        .child(
            text(value.clone())
                .font(TextStyle::new(11.0, 460.0))
                .color(p.ink)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(icon(&icons::ChevronDown, 12.0).color(p.faint));

    let mut field = col().w_full().child(trigger);
    if open {
        let on_pick = Rc::new(on_pick);
        let on_close = Rc::new(on_close);
        let mut menu = col()
            .key(format!("{id}/menu"))
            .role("listbox")
            .label(format!("{id} options"))
            .anchored_fit(id, Side::Bottom, Align::Start, 4.0)
            .min_w(180.0)
            .max_w(280.0)
            .max_h(240.0)
            .scroll(rune::ScrollSpec::default())
            .padding(4.0)
            .gap(1.0)
            .radius(8.0)
            .fill(p.overlay)
            .border(1.0, p.line_strong)
            .shadow(8.0, 24.0, p.scrim)
            .modal(true, {
                let on_close = Rc::clone(&on_close);
                move |s: &mut S| on_close(s)
            });
        for (index, (_, label)) in rows.iter().enumerate() {
            let pick = Rc::clone(&on_pick);
            let close = Rc::clone(&on_close);
            let active = label == &value;
            menu = menu.child(
                row()
                    .key(format!("{id}/option/{index}"))
                    .role("option")
                    .label(label.clone())
                    .checked(active)
                    .focusable(true)
                    .h(26.0)
                    .px(7.0)
                    .radius(5.0)
                    .items_center()
                    .gap(6.0)
                    .hover_fill(p.hover)
                    .on_press(move |s| {
                        pick(s, index);
                        close(s);
                    })
                    .child(if active {
                        icon(&icons::Check, 12.0).color(p.steel)
                    } else {
                        el().w(12.0)
                    })
                    .child(
                        text(label.clone())
                            .font(TextStyle::new(11.0, 460.0))
                            .color(if active { p.ink } else { p.muted })
                            .truncate(),
                    ),
            );
        }
        // Mount above the window when the shell has a popup layer: Rune paints in tree
        // order, so a menu left beside its trigger is covered by every later control.
        if let Some(menu) = ui::popup(menu) {
            field = field.child(menu);
        }
    }
    field
}

fn apply_choice(rows: &[(String, String)], index: usize) -> crate::recorder::state::SourceChoice {
    use crate::recorder::state::SourceChoice;
    match rows.get(index) {
        Some((id, label)) if index >= 2 => SourceChoice::from_device(id, label),
        Some(_) if index == 0 => SourceChoice::Off,
        _ => SourceChoice::Default,
    }
}

/// The single automatic screen-share entry: no in-app screen-vs-window choice.
///
/// Capture is automatic. On Linux and Windows, starting the take opens the system's
/// screen-sharing dialog, which lets the user pick a window or a whole display; on other
/// platforms the backend captures its automatic primary display. Camera, microphone and
/// system-audio choices stay in the setup card below.
pub fn share_screen_panel<S: 'static>(
    recorder: &Recorder,
    on: impl Fn(&mut S, Msg) + 'static,
) -> El {
    let p = palette();
    let on = handler(on);
    let detail = if matches!(
        recorder.platform,
        Platform::LinuxX11 | Platform::LinuxWayland | Platform::Windows
    ) {
        "When you start recording, your desktop's screen-sharing dialog lets you choose a window or a whole screen."
    } else {
        "Your primary display is captured automatically when you start recording."
    };
    let refresh = ui::icon_button(&icons::Loader, "Refresh sources", Size::Sm, {
        let on = Rc::clone(&on);
        move |state| on(state, Msg::RefreshSources)
    });
    row()
        .key("recorder/share-screen")
        .w_full()
        .padding(10.0)
        .gap(10.0)
        .radius(8.0)
        .fill(p.surface)
        .border(1.0, p.line)
        .items_center()
        .child(
            el().w(36.0)
                .h(36.0)
                .radius(8.0)
                .fill(p.sunken)
                .items_center()
                .justify_center()
                .child(icon(&icons::Monitor, 18.0).color(p.muted)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text("Share screen")
                        .font(TextStyle::new(11.5, 560.0))
                        .color(p.ink),
                )
                .child(
                    text(detail)
                        .font(TextStyle::new(10.0, 420.0))
                        .color(p.faint)
                        .wrap(),
                ),
        )
        .child(refresh)
}

/// A segmented control with explicit key prefix so multiple segmented groups never collide.
fn segmented_keyed<S: 'static>(
    key_prefix: &'static str,
    items: &[&'static str],
    selected: usize,
    on_select: impl Fn(&mut S, usize) + 'static,
) -> El {
    let p = palette();
    let on_select = Rc::new(on_select);
    let mut group = row()
        .role("radiogroup")
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .padding(2.0)
        .radius(8.0)
        .fill(p.sunken)
        .border(1.0, p.line);
    for (index, label) in items.iter().enumerate() {
        let active = index == selected;
        let select = Rc::clone(&on_select);
        group = group.child(
            el().key(format!("{key_prefix}/{index}"))
                .role("radio")
                .label(*label)
                .checked(active)
                .focusable(true)
                .grow(1.0)
                .min_w(0.0)
                .h(24.0)
                .px(9.0)
                .radius(6.0)
                .items_center()
                .justify_center()
                .fill(if active { p.panel_raised } else { p.sunken })
                .border(1.0, if active { p.line_strong } else { p.sunken })
                .on_press(move |state| select(state, index))
                .child(
                    text(*label)
                        .font(TextStyle::new(11.0, if active { 540.0 } else { 440.0 }))
                        .color(if active { p.ink } else { p.muted })
                        .truncate(),
                ),
        );
    }
    group
}

/// The QR pairing code drawn as native squares on a white quiet-zone box.
///
/// Modules are emitted as horizontal runs (one element per same-colour stretch) rather than one
/// element per module, so a ~45×45 code costs a few hundred elements, not thousands. The cell
/// size is fractional and sized to a fixed total, keeping every module square at any density.
fn phone_qr(ui: &PhoneCameraUi) -> El {
    let p = palette();
    let n = ui.qr.len();
    if n == 0 {
        return el()
            .key("recorder/phone-qr")
            .w(150.0)
            .h(150.0)
            .radius(8.0)
            .fill(Color::WHITE)
            .items_center()
            .justify_center()
            .child(text("…").font(TextStyle::new(20.0, 520.0)).color(p.faint));
    }
    const QUIET: usize = 4;
    let total = (n + QUIET * 2) as f32;
    let cell = 150.0 / total;
    let width = cell * total;
    let quiet_w = cell * QUIET as f32;
    let run = |dark: bool, count: usize, h: f32| {
        el().w(cell * count as f32)
            .h(h)
            .fill(if dark { Color::BLACK } else { Color::WHITE })
    };
    let mut grid = col().key("recorder/phone-qr").gap(0.0);
    grid = grid.child(el().w(width).h(quiet_w).fill(Color::WHITE));
    for row_modules in &ui.qr {
        let mut strip = row().h(cell).gap(0.0).child(run(false, QUIET, cell));
        let mut idx = 0;
        while idx < row_modules.len() {
            let dark = row_modules[idx];
            let mut count = 1;
            while idx + count < row_modules.len() && row_modules[idx + count] == dark {
                count += 1;
            }
            strip = strip.child(run(dark, count, cell));
            idx += count;
        }
        strip = strip.child(run(false, QUIET, cell));
        grid = grid.child(strip);
    }
    grid = grid.child(el().w(width).h(quiet_w).fill(Color::WHITE));
    el().radius(8.0).fill(Color::WHITE).padding(8.0).child(grid)
}

/// Phone pairing panel shown while "Phone (Wi-Fi / QR)" is the picked camera: QR code, pairing
/// URL, the one-line certificate note, and the live connection status.
pub fn phone_camera_panel(recorder: &Recorder) -> El {
    let p = palette();
    let (url, connected) = match &recorder.phone_camera {
        Some(ui) => (ui.url.clone(), ui.status.connected),
        None => (String::new(), false),
    };
    let qr = match &recorder.phone_camera {
        Some(ui) => phone_qr(ui),
        None => phone_qr(&PhoneCameraUi {
            url: String::new(),
            status: ezdit_capture::PhoneCameraStatus::default(),
            qr: Vec::new(),
        }),
    };
    col()
        .key("recorder/phone-panel")
        .w_full()
        .gap(8.0)
        .child(
            text("Phone camera")
                .font(TextStyle::new(11.0, 560.0))
                .color(p.ink),
        )
        .child(
            row().w_full().gap(12.0).child(qr).child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(6.0)
                    .child(
                        text(if url.is_empty() {
                            "Starting phone camera…".to_owned()
                        } else {
                            url
                        })
                        .font(TextStyle::new(10.5, 480.0))
                        .color(p.muted)
                        .wrap(),
                    )
                    .child(
                        text("Same Wi-Fi · First time: tap Advanced → Proceed")
                            .font(TextStyle::new(10.0, 430.0))
                            .color(p.faint)
                            .wrap(),
                    )
                    .child(
                        text(recorder.phone_status_label())
                            .font(TextStyle::new(11.0, 540.0))
                            .color(if connected { p.success } else { p.muted }),
                    ),
            ),
        )
}

/// The full setup card: source grid, devices, recording options, onboarding and start button.
pub fn setup<S: 'static>(
    recorder: &Recorder,
    onboarding: &Onboarding,
    on: impl Fn(&mut S, Msg) + 'static,
    on_permission: impl Fn(&mut S, Permission) + 'static,
    dismiss_onboarding: fn(&mut S),
) -> El {
    let p = palette();
    let on = handler(on);
    let mut body = col()
        .w_full()
        .gap(10.0)
        .child(share_screen_panel(recorder, {
            let on = Rc::clone(&on);
            move |state, msg| on(state, msg)
        }));
    if let Some(cards) = onboarding::view(
        onboarding,
        recorder.platform,
        on_permission,
        dismiss_onboarding,
    ) {
        body = body.child(cards);
    }

    // Zero-config by default: only the automatic share-screen panel, Camera and
    // Microphone show here; everything else lives in the Advanced disclosure below.
    let basic_col = col()
        .w_full()
        .min_w(0.0)
        .gap(7.0)
        .child(heading("Capture"))
        .child(field(
            "Camera",
            dropdown(
                "recorder/camera",
                recorder.preferences.camera.label("Default camera"),
                &recorder.camera_rows(),
                recorder.open_select == Some("recorder/camera"),
                {
                    let on = Rc::clone(&on);
                    move |state| on(state, Msg::OpenSelect(Some("recorder/camera")))
                },
                {
                    let on = Rc::clone(&on);
                    let rows = recorder.camera_rows();
                    move |state, index| on(state, Msg::SetCamera(apply_choice(&rows, index)))
                },
                {
                    let on = Rc::clone(&on);
                    move |state| on(state, Msg::OpenSelect(None))
                },
            ),
        ))
        .child(field(
            "Microphone",
            dropdown(
                "recorder/microphone",
                recorder.preferences.microphone.label("Default microphone"),
                &recorder.microphone_rows(),
                recorder.open_select == Some("recorder/microphone"),
                {
                    let on = Rc::clone(&on);
                    move |state| on(state, Msg::OpenSelect(Some("recorder/microphone")))
                },
                {
                    let on = Rc::clone(&on);
                    let rows = recorder.microphone_rows();
                    move |state, index| on(state, Msg::SetMicrophone(apply_choice(&rows, index)))
                },
                {
                    let on = Rc::clone(&on);
                    move |state| on(state, Msg::OpenSelect(None))
                },
            ),
        ));

    let mut advanced_col = col().w_full().min_w(0.0).gap(7.0).child(toggle_row(
        "System audio",
        "Include the sound playing on this device.",
        recorder.preferences.system_audio,
        {
            let on = Rc::clone(&on);
            move |state, checked| on(state, Msg::ToggleSystemAudio(checked))
        },
    ));
    if recorder.preferences.system_audio && !recorder.system_audio_rows().is_empty() {
        let rows = recorder.system_audio_rows();
        let current = recorder
            .preferences
            .system_audio_device
            .as_deref()
            .and_then(|id| rows.iter().find(|(row_id, _)| row_id == id))
            .map_or("From shared device", |(_, label)| label.as_str());
        advanced_col = advanced_col.child(field(
            "System audio source",
            dropdown(
                "recorder/system-audio",
                current,
                &rows,
                recorder.open_select == Some("recorder/system-audio"),
                {
                    let on = Rc::clone(&on);
                    move |state| on(state, Msg::OpenSelect(Some("recorder/system-audio")))
                },
                {
                    let on = Rc::clone(&on);
                    let rows = rows.clone();
                    move |state, index| {
                        on(
                            state,
                            Msg::SetSystemAudioDevice(rows.get(index).map(|(id, _)| id.clone())),
                        )
                    }
                },
                {
                    let on = Rc::clone(&on);
                    move |state| on(state, Msg::OpenSelect(None))
                },
            ),
        ));
    }
    advanced_col = advanced_col
        .child(field(
            "Frame rate",
            segmented_keyed(
                "recorder/fps",
                &["30 fps", "60 fps"],
                FRAME_RATES
                    .iter()
                    .position(|value| *value == recorder.preferences.frame_rate)
                    .unwrap_or(1),
                {
                    let on = Rc::clone(&on);
                    move |state, index| {
                        if let Some(fps) = FRAME_RATES.get(index) {
                            on(state, Msg::SetFrameRate(*fps));
                        }
                    }
                },
            ),
        ))
        .child(field(
            "Countdown",
            segmented_keyed(
                "recorder/countdown",
                &["Off", "3s", "5s"],
                COUNTDOWNS
                    .iter()
                    .position(|value| *value == recorder.preferences.countdown)
                    .unwrap_or(1),
                {
                    let on = Rc::clone(&on);
                    move |state, index| {
                        if let Some(seconds) = COUNTDOWNS.get(index) {
                            on(state, Msg::SetCountdown(*seconds));
                        }
                    }
                },
            ),
        ));

    advanced_col = advanced_col
        .child(ui::hairline())
        .child(heading("Telemetry & Controls"))
        .child(toggle_row(
            "Cursor & clicks",
            "Capture pointer telemetry for zooms.",
            recorder.preferences.telemetry,
            {
                let on = Rc::clone(&on);
                move |state, checked| on(state, Msg::ToggleTelemetry(checked))
            },
        ))
        .child(toggle_row(
            "Auto-zoom",
            "Add zoom blocks from recorded clicks.",
            recorder.preferences.auto_zoom,
            {
                let on = Rc::clone(&on);
                move |state, checked| on(state, Msg::ToggleAutoZoom(checked))
            },
        ))
        .child(toggle_row(
            "Keystroke overlay",
            "Show shortcuts pressed during the take.",
            recorder.preferences.keys.overlay,
            {
                let on = Rc::clone(&on);
                move |state, checked| on(state, Msg::ToggleKeysOverlay(checked))
            },
        ))
        .child(toggle_row(
            "Click sounds",
            "Add click and typing SFX from telemetry.",
            recorder.preferences.keys.sfx,
            {
                let on = Rc::clone(&on);
                move |state, checked| on(state, Msg::ToggleKeysSfx(checked))
            },
        ))
        .child(toggle_row(
            "Global hotkeys",
            "Start, pause and stop from any window.",
            recorder.preferences.hotkeys,
            {
                let on = Rc::clone(&on);
                move |state, checked| on(state, Msg::ToggleHotkeys(checked))
            },
        ));
    if recorder.preferences.hotkeys {
        let labels = crate::recorder::hotkeys::HotkeyAction::ALL
            .iter()
            .map(|action| recorder.hotkeys.label(*action, recorder.platform))
            .collect::<Vec<_>>();
        advanced_col = advanced_col.child(note(format!(
            "{} pause · {} stop · {} start",
            labels[1], labels[2], labels[0]
        )));
    }
    advanced_col = advanced_col
        .child(toggle_row(
            "Floating HUD",
            "Keep recording controls above other windows.",
            recorder.preferences.floating_hud,
            {
                let on = Rc::clone(&on);
                move |state, checked| on(state, Msg::ToggleFloatingHud(checked))
            },
        ))
        .child(note(recorder.hud_mode.explanation()));

    body = body.child(basic_col);
    body = body.child(ui::section_header(
        "recorder/advanced",
        "Advanced",
        recorder.advanced_open,
        {
            let on = Rc::clone(&on);
            move |state| on(state, Msg::ToggleAdvanced)
        },
    ));
    if recorder.advanced_open {
        body = body.child(advanced_col);
    }
    if recorder.phone_camera_selected() {
        body = body
            .child(ui::hairline())
            .child(phone_camera_panel(recorder));
    }

    let can_start = recorder.can_start();
    let start = ui::button_with_icon(
        &icons::Play,
        "Start recording",
        Variant::Primary,
        Size::Lg,
        {
            let on = Rc::clone(&on);
            move |state| on(state, Msg::Start)
        },
    );
    let start = if can_start {
        start.key("recorder/start")
    } else {
        start.key("recorder/start").opacity(0.45)
    };
    body = body.child(ui::hairline()).child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .child(if let Some(saved) = &recorder.saved {
                ui::badge(saved.summary(), p.success)
            } else {
                el()
            })
            .child(start),
    );
    let body = body.max_h(560.0).scroll(rune::ScrollSpec::default());
    col()
        .key("recorder/setup")
        .role("dialog")
        .label("New recording")
        .w(540.0)
        .max_w(640.0)
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(p.overlay)
        .border(1.0, p.line_strong)
        .shadow(18.0, 48.0, p.scrim)
        .child(
            text("New recording")
                .font(TextStyle::new(13.0, 580.0))
                .color(p.ink)
                .truncate(),
        )
        .child(body)
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, Runtime, el};

    use super::*;
    use crate::recorder::state::{
        Devices, Platform, RecorderPreferences, SourceChoice, SurfaceItem,
    };

    struct Host {
        recorder: Recorder,
        onboarding: Onboarding,
    }

    fn view(state: &Host, _cx: &mut Cx<Host>) -> El {
        // Mirror the shell: dropdowns are anchored popups mounted above the body.
        let (mut root, popups) = crate::ui::with_popup_layer(|| {
            el().w_full()
                .h_full()
                .fill(palette().canvas)
                .child(super::setup(
                    &state.recorder,
                    &state.onboarding,
                    |s: &mut Host, msg| s.recorder.apply(msg),
                    |_, _| (),
                    |_| (),
                ))
        });
        for popup in popups {
            root = root.child(popup);
        }
        root
    }

    fn runtime() -> Runtime<Host> {
        let mut recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxX11);
        recorder.apply(Msg::SetSurfaces(vec![
            SurfaceItem::screen("screen:1", "Display 1", 1920, 1080),
            SurfaceItem::screen("screen:2", "Display 2", 2560, 1440),
            SurfaceItem::window("win:1", "ezdit", "ezdit", 1440, 900),
        ]));
        recorder.apply(Msg::SetDevices(Devices {
            cameras: vec![("cam-1".to_owned(), "Studio Camera".to_owned())],
            microphones: vec![("mic-1".to_owned(), "USB Mic".to_owned())],
            system_audio: vec![("mon-1".to_owned(), "Monitor of Speakers".to_owned())],
        }));
        let state = Host {
            recorder,
            onboarding: Onboarding::for_platform(Platform::LinuxX11),
        };
        let mut rt = Runtime::new(state, view, (1000.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn tap<S: 'static>(rt: &mut Runtime<S>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is laid out"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
    }

    #[test]
    fn setup_lists_sources_devices_and_all_options() {
        let mut rt = runtime();
        assert!(rt.find("recorder/setup").is_some());
        assert!(rt.find("recorder/share-screen").is_some());
        assert!(
            rt.find("segment/0").is_none() && rt.find("segment/1").is_none(),
            "no in-app Screens/Windows picker tabs"
        );
        assert!(rt.find("recorder/camera").is_some());
        assert!(rt.find("recorder/microphone").is_some());
        assert!(rt.find("recorder/start").is_some());
        // Zero-config by default: the rest sits in the collapsed Advanced disclosure.
        assert!(rt.find("recorder/advanced").is_some());
        assert!(rt.find("recorder/system-audio").is_none());
        assert!(rt.find("recorder/fps/0").is_none());
        assert!(rt.find("toggle/System audio").is_none());
        assert!(rt.find("toggle/Auto-zoom").is_none());
        tap(&mut rt, "recorder/advanced");
        assert!(rt.state.recorder.advanced_open);
        assert!(rt.find("recorder/system-audio").is_some());
        assert!(rt.find("recorder/fps/0").is_some());
        assert!(rt.find("recorder/fps/1").is_some());
        assert!(rt.find("recorder/countdown/0").is_some());
        assert!(rt.find("recorder/countdown/1").is_some());
        assert!(rt.find("recorder/countdown/2").is_some());
        assert!(rt.find("toggle/System audio").is_some());
        assert!(rt.find("toggle/Cursor & clicks").is_some());
        assert!(rt.find("toggle/Auto-zoom").is_some());
        assert!(rt.find("toggle/Keystroke overlay").is_some());
        assert!(rt.find("toggle/Click sounds").is_some());
        assert!(rt.find("toggle/Global hotkeys").is_some());
        assert!(rt.find("toggle/Floating HUD").is_some());
    }

    #[test]
    fn choosing_a_camera_updates_state() {
        let mut rt = runtime();
        tap(&mut rt, "recorder/camera");
        assert_eq!(rt.state.recorder.open_select, Some("recorder/camera"));
        tap(&mut rt, "recorder/camera/option/2");
        assert_eq!(
            rt.state.recorder.preferences.camera,
            SourceChoice::Device {
                id: "cam-1".to_owned(),
                label: "Studio Camera".to_owned(),
            }
        );
        assert_eq!(rt.state.recorder.open_select, None);
    }

    #[test]
    fn an_open_dropdown_paints_above_later_controls() {
        let mut rt = runtime();
        tap(&mut rt, "recorder/camera");
        // The option sits where the microphone field below the trigger also draws.
        let (x, y) = rt
            .find("recorder/camera/option/1")
            .expect("the camera menu option is laid out");
        let stack: Vec<String> = rt
            .elements_at(x, y)
            .iter()
            .filter_map(|picked| picked.key().map(str::to_owned))
            .collect();
        let menu = stack
            .iter()
            .position(|key| key == "recorder/camera/option/1");
        let microphone = stack
            .iter()
            .position(|key| key.starts_with("recorder/microphone"));
        assert!(menu.is_some(), "the option draws at its centre: {stack:?}");
        assert!(
            microphone.is_some(),
            "the microphone field overlaps the option: {stack:?}"
        );
        assert!(
            menu < microphone,
            "the open camera menu must paint above the microphone field: {stack:?}"
        );
    }

    #[test]
    fn toggles_fps_and_countdown_apply_in_state() {
        let mut rt = runtime();
        tap(&mut rt, "recorder/advanced");
        tap(&mut rt, "toggle/Auto-zoom");
        assert!(!rt.state.recorder.preferences.auto_zoom);
        // Deeper toggles sit below the fold of the card's scroll viewport in
        // this harness; the first telemetry toggle exercises the same path.
        tap(&mut rt, "toggle/Cursor & clicks");
        assert!(!rt.state.recorder.preferences.telemetry);
        tap(&mut rt, "recorder/fps/0");
        assert_eq!(rt.state.recorder.preferences.frame_rate, 30);
        tap(&mut rt, "recorder/countdown/2");
        assert_eq!(rt.state.recorder.preferences.countdown, 5);
    }

    #[test]
    fn selecting_phone_shows_the_qr_pairing_panel() {
        let mut rt = runtime();
        assert!(rt.find("recorder/phone-panel").is_none());
        tap(&mut rt, "recorder/camera");
        // Rows: Off, Default, Studio Camera, Phone (Wi-Fi / QR).
        tap(&mut rt, "recorder/camera/option/3");
        assert!(rt.state.recorder.phone_camera_selected());
        assert!(rt.find("recorder/phone-panel").is_some());
        // The shell pushes live panel data once the server is up.
        rt.state.recorder.apply(Msg::SetPhoneCamera(Some(
            crate::recorder::state::PhoneCameraUi::new(
                "https://192.168.1.2:47471/camera?t=tok".to_owned(),
                ezdit_capture::PhoneCameraStatus {
                    running: true,
                    connected: true,
                    width: 1280,
                    height: 720,
                    fps: 30.0,
                    frames_received: 12,
                    url: Some("https://192.168.1.2:47471/camera?t=tok".to_owned()),
                    error: None,
                },
            ),
        )));
        rt.frame(0.4);
        assert!(rt.find("recorder/phone-qr").is_some());
        assert_eq!(
            rt.state.recorder.phone_status_label(),
            "Phone connected · 1280×720 · 30 fps"
        );
    }

    #[test]
    fn start_press_is_reported() {
        let mut rt = runtime();
        tap(&mut rt, "recorder/start");
        assert!(rt.state.recorder.starting);
    }

    #[test]
    fn setup_card_shows_one_automatic_share_screen_panel() {
        let mut recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxX11);
        recorder.apply(Msg::SetSurfaces(vec![SurfaceItem::screen(
            "portal:any",
            "Share a screen or window (system picker)",
            0,
            0,
        )]));
        let onboarding = Onboarding::for_platform(Platform::Windows);
        struct SetupHost {
            recorder: Recorder,
            onboarding: Onboarding,
        }
        fn setup_view(state: &SetupHost, _cx: &mut Cx<SetupHost>) -> El {
            super::setup(
                &state.recorder,
                &state.onboarding,
                |s: &mut SetupHost, msg| s.recorder.apply(msg),
                |_, _| (),
                |_| (),
            )
        }
        let mut rt = Runtime::new(
            SetupHost {
                recorder,
                onboarding,
            },
            setup_view,
            (900.0, 760.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find("recorder/share-screen").is_some());
        assert!(
            rt.find("recorder/surface/portal:any").is_none(),
            "surfaces are not picked in-app"
        );
        assert!(rt.find("segment/0").is_none() && rt.find("segment/1").is_none());
        assert!(rt.find("recorder/start").is_some());
        assert!(rt.find("recorder/camera").is_some());
        // Starting needs no surface pick: the system dialog decides when the take begins.
        tap(&mut rt, "recorder/start");
        assert!(rt.state.recorder.starting);
    }

    #[test]
    fn setup_card_selects_the_reported_surface_automatically() {
        let mut recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxX11);
        recorder.apply(Msg::SetSurfaces(vec![SurfaceItem::screen(
            "screen:1",
            "Display 1",
            1920,
            1080,
        )]));
        assert_eq!(recorder.selected_surface.as_deref(), Some("screen:1"));
    }
}
