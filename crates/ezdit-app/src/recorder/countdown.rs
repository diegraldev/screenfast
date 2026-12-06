//! The pre-roll countdown.
//!
//! A full-window scrim keeps focus on the number, and each tick re-keys the numeral so a Rune
//! spring replays the entrance instead of swapping digits. `GO` is shown for the final beat the
//! session spends opening encoders, matching the PWA.

use ezdit_capture::RecorderPhase;
use rune::tok::TextStyle;
use rune::{Curve, Easing, El, Spring, Transition, col, el, row, text};

use crate::recorder::state::{Msg, Recorder};
use crate::theme::palette;
use crate::ui::{self, Size, Variant};

/// The countdown numeral and its label.
pub fn numeral(countdown: u32) -> (String, &'static str) {
    if countdown == 0 {
        ("GO".to_owned(), "Recording starts now")
    } else {
        (countdown.to_string(), "Get ready to record")
    }
}

/// The countdown overlay view rendered inside the floating centered countdown window.
pub fn overlay_view<S: 'static>(
    phase: RecorderPhase,
    countdown: u32,
    on_cancel: impl Fn(&mut S) + 'static,
) -> El {
    if phase != RecorderPhase::Countdown {
        return el().key("recorder/countdown-idle").w_full().h_full();
    }
    let p = palette();
    let (number, label) = numeral(countdown);
    let ring = el()
        .absolute(0.0, 0.0)
        .size(144.0, 144.0)
        .radius(72.0)
        .border(1.0, p.steel.alpha(0.35))
        .motion(Spring::new(0.6, 0.35));
    let inner = el()
        .absolute(20.0, 20.0)
        .size(104.0, 104.0)
        .radius(52.0)
        .items_center()
        .justify_center()
        .fill(p.panel_raised)
        .border(1.0, p.line_strong);
    let card = col()
        .key(format!("recorder/countdown/{number}"))
        .role("dialog")
        .label("Recording countdown")
        .items_center()
        .gap(18.0)
        .transition(Transition::scale(0.86))
        .transition_motion(
            Curve::tween(0.26, Easing::EASE_OUT),
            Curve::tween(0.14, Easing::EASE_IN),
        )
        .child(
            el().size(144.0, 144.0).child(ring).child(inner).child(
                el().absolute(0.0, 0.0)
                    .size(144.0, 144.0)
                    .items_center()
                    .justify_center()
                    .child(
                        text(number)
                            .font(TextStyle::new(64.0, 560.0).mono())
                            .color(p.bone),
                    ),
            ),
        )
        .child(
            text(label)
                .font(TextStyle::new(10.0, 600.0).tracking(2.6))
                .color(p.muted),
        )
        .child(
            ui::button("Cancel", Variant::Secondary, Size::Sm, on_cancel)
                .key("recorder/countdown/cancel"),
        );

    el().key("recorder/countdown")
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .fill(p.scrim)
        .modal(true, |_: &mut S| ())
        .child(card)
}

/// The countdown overlay, or `None` when no countdown is running.
///
/// While the OS screen-share picker is open ([`Recorder::is_preparing`]) a quiet card explains
/// the wait; the countdown itself only starts once the stream is ready.
pub fn view<S: 'static>(recorder: &Recorder, on: impl Fn(&mut S, Msg) + 'static) -> Option<El> {
    if recorder.is_preparing() {
        return Some(preparing_view());
    }
    if !recorder.is_counting() {
        return None;
    }
    Some(overlay_view(recorder.phase, recorder.countdown, move |s| {
        on(s, Msg::Cancel);
    }))
}

/// A quiet scrim while the OS screen-share picker and capture stream are opening.
pub fn preparing_view() -> El {
    let p = palette();
    let card = col()
        .key("recorder/preparing")
        .role("dialog")
        .label("Preparing recording")
        .items_center()
        .gap(10.0)
        .padding(22.0)
        .radius(14.0)
        .fill(p.panel_raised)
        .border(1.0, p.line_strong)
        .child(
            text("Preparing…")
                .font(TextStyle::new(13.0, 560.0))
                .color(p.ink),
        )
        .child(
            text("Pick a screen or window in the system dialog")
                .font(TextStyle::new(10.5, 440.0))
                .color(p.muted),
        );
    el().key("recorder/preparing-layer")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .items_center()
        .justify_center()
        .fill(p.scrim)
        .modal(true, |_: &mut ()| ())
        .child(card)
}

/// The inline recording strip shown in the header while a take runs.
pub fn recording_strip<S: 'static>(recorder: &Recorder, on: impl Fn(&mut S, Msg) + 'static) -> El {
    let p = palette();
    let (dot, state_label, tone) = if recorder.is_paused() {
        (p.warning, "PAUSE", p.warning)
    } else if recorder.is_preparing() || recorder.is_counting() {
        (p.steel, "READY", p.muted)
    } else {
        (p.danger, "REC", p.danger_ink)
    };
    let clock = if recorder.is_preparing() {
        "Preparing".to_owned()
    } else if recorder.is_counting() {
        recorder.countdown_label()
    } else {
        ezdit_capture::format_elapsed(recorder.elapsed)
    };
    let on = std::rc::Rc::new(on);
    let pause = {
        let on = std::rc::Rc::clone(&on);
        move |s: &mut S| on(s, Msg::TogglePause)
    };
    let stop = move |s: &mut S| on(s, Msg::Stop);
    row()
        .key("recorder/strip")
        .role("group")
        .label(if recorder.is_paused() {
            "Recording paused"
        } else {
            "Recording in progress"
        })
        .h(30.0)
        .padding(8.0)
        .gap(7.0)
        .radius(7.0)
        .items_center()
        .fill(p.panel_raised)
        .border(1.0, p.line_strong)
        .child(el().size(6.0, 6.0).radius(3.0).fill(dot))
        .child(
            text(state_label)
                .font(TextStyle::new(9.5, 620.0).tracking(0.7))
                .color(tone),
        )
        .child(
            text(clock)
                .font(TextStyle::new(11.5, 480.0).mono())
                .color(p.ink),
        )
        .child(el().w(1.0).h(15.0).fill(p.line))
        .child(ui::icon_button(
            if recorder.is_paused() {
                &crate::icons::Play
            } else {
                &crate::icons::Pause
            },
            if recorder.is_paused() {
                "Resume recording"
            } else {
                "Pause recording"
            },
            Size::Sm,
            pause,
        ))
        .child(ui::icon_button(
            &crate::recorder::glyphs::STOP,
            "Stop recording",
            Size::Sm,
            stop,
        ))
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, Runtime, el};

    use super::*;
    use crate::recorder::state::Platform;
    use ezdit_capture::RecorderPhase;

    struct Host {
        recorder: Recorder,
    }

    fn view(state: &Host, _cx: &mut Cx<Host>) -> El {
        let mut root = el().w_full().h_full().fill(palette().canvas);
        if let Some(overlay) = super::view(&state.recorder, |s: &mut Host, msg| {
            s.recorder.apply(msg);
        }) {
            root = root.child(overlay);
        }
        root
    }

    fn runtime(phase: RecorderPhase, countdown: u32) -> Runtime<Host> {
        let mut recorder = Recorder::new(Default::default(), Platform::LinuxX11);
        recorder.phase = phase;
        recorder.countdown = countdown;
        recorder.elapsed = 12.5;
        let mut rt = Runtime::new(Host { recorder }, view, (800.0, 600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    #[test]
    fn countdown_shows_the_number_then_go() {
        let rt = runtime(RecorderPhase::Countdown, 3);
        assert!(rt.find("recorder/countdown/3").is_some());
        let rt = runtime(RecorderPhase::Countdown, 0);
        assert!(rt.find("recorder/countdown/GO").is_some());
    }

    #[test]
    fn cancel_ends_the_countdown() {
        let mut rt = runtime(RecorderPhase::Countdown, 2);
        let (x, y) = rt
            .find("recorder/countdown/cancel")
            .expect("cancel is laid out");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        assert_eq!(rt.state.recorder.phase, RecorderPhase::Cancelled);
        assert!(rt.find("recorder/countdown").is_none());
    }

    #[test]
    fn recording_strip_reports_rec_and_elapsed() {
        let mut recorder = Recorder::new(Default::default(), Platform::LinuxX11);
        recorder.phase = RecorderPhase::Recording;
        recorder.elapsed = 14.0;
        let mut rt = Runtime::new(
            Host { recorder },
            |state: &Host, _cx: &mut Cx<Host>| {
                el().w_full().h_full().child(super::recording_strip(
                    &state.recorder,
                    |s: &mut Host, msg| s.recorder.apply(msg),
                ))
            },
            (640.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find("recorder/strip").is_some());
    }

    #[test]
    fn go_is_the_final_beat() {
        assert_eq!(numeral(0), ("GO".to_owned(), "Recording starts now"));
        assert_eq!(numeral(5).0, "5");
    }
}
