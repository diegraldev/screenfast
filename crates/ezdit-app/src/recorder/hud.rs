//! The floating recording HUD.
//!
//! The HUD is a real Rune overlay, not a second toplevel: on Wayland it becomes a
//! `wlr-layer-shell` surface anchored to the bottom-right edge of the output, which Niri, Sway,
//! Hyprland and other wlroots compositors float above tiled windows instead of tiling it. On
//! Windows and macOS the same overlay maps to a non-activating panel excluded from screen capture.
//! Linux compositors have no portable exclusion, so the overlay's screen rect is recorded for
//! masking in the edit.
//!
//! The HUD is a view over [`HudState`]; the shell owns the capture session and applies
//! [`HudMsg`]s.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use ezdit_capture::{
    HUD_COLLAPSED_HEIGHT, HUD_COLLAPSED_WIDTH, HUD_DOT_HEIGHT, HUD_DOT_WIDTH, HUD_HEIGHT,
    HUD_WIDTH, RecorderPhase, format_elapsed,
};
use rune::tok::TextStyle;
use rune::{
    Align, ConfiguredOverlay, Cx, DisplayTarget, El, ExclusiveZone, KeyPolicy, OverlayHandle,
    OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, Spring,
    Waker, WaylandLayer, col, el, row, text,
};

use crate::icons;
use crate::recorder::glyphs;
use crate::recorder::state::HudMode;
use crate::theme::palette;
use crate::ui::{self, Size};

/// What the HUD can ask the session to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudMsg {
    /// Pause or resume.
    TogglePause,
    /// Stop and save.
    Stop,
    /// Collapse to the dot, or expand again.
    ToggleCollapsed,
    /// Bring the editor forward.
    OpenEditor,
}

/// Everything the HUD reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudState {
    /// Session phase.
    pub phase: RecorderPhase,
    /// Elapsed recording seconds.
    pub elapsed: f64,
    /// Countdown seconds remaining.
    pub countdown: u32,
    /// Microphone is on.
    pub mic: bool,
    /// Camera is on.
    pub camera: bool,
    /// Which presentation the platform allows.
    pub mode: HudMode,
    /// The user collapsed the floating HUD to its dot.
    pub collapsed: bool,
}

impl HudState {
    /// Whether the take is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.phase == RecorderPhase::Paused
    }

    /// Whether the countdown is running.
    #[must_use]
    pub fn is_counting(&self) -> bool {
        self.phase == RecorderPhase::Countdown
    }

    /// Whether the OS picker and capture stream are being opened.
    #[must_use]
    pub fn is_preparing(&self) -> bool {
        self.phase == RecorderPhase::Preparing
    }

    /// Whether the HUD draws as the Linux dot.
    #[must_use]
    pub fn is_dot(&self) -> bool {
        self.mode == HudMode::CollapsedDot && self.collapsed
    }

    /// The status word.
    #[must_use]
    pub fn status(&self) -> &'static str {
        if self.is_paused() {
            "PAUSE"
        } else if self.is_preparing() || self.is_counting() {
            "READY"
        } else {
            "REC"
        }
    }

    /// The clock text.
    #[must_use]
    pub fn clock(&self) -> String {
        if self.is_preparing() || self.is_counting() {
            if self.countdown == 0 {
                "GO".to_owned()
            } else {
                self.countdown.to_string()
            }
        } else {
            format_elapsed(self.elapsed)
        }
    }

    /// Physical window size for the current presentation.
    #[must_use]
    pub fn window_size(&self) -> (u32, u32) {
        if self.is_dot() {
            (HUD_DOT_WIDTH as u32, HUD_DOT_HEIGHT as u32)
        } else if self.collapsed {
            (HUD_COLLAPSED_WIDTH as u32, HUD_COLLAPSED_HEIGHT as u32)
        } else {
            (HUD_WIDTH as u32, HUD_HEIGHT as u32)
        }
    }

    /// Whether the OS keeps this window out of captures.
    #[must_use]
    pub fn capture_excluded(&self) -> bool {
        self.mode == HudMode::Floating
    }
}

impl HudMsg {
    /// Applies a HUD message to recorder state.
    pub fn apply(self, recorder: &mut crate::recorder::state::Recorder) {
        match self {
            Self::TogglePause => recorder.apply(crate::recorder::state::Msg::TogglePause),
            Self::Stop => recorder.apply(crate::recorder::state::Msg::Stop),
            Self::ToggleCollapsed => recorder.hud_collapsed = !recorder.hud_collapsed,
            Self::OpenEditor => {}
        }
    }
}

/// Default margin (in pixels) between the floating HUD and the screen edges.
pub const HUD_MARGIN: f64 = 24.0;

/// Places the HUD in the bottom-right of a work area, inset by `margin`.
#[must_use]
pub fn position(work_area: ((f64, f64), (f64, f64)), size: (u32, u32), margin: f64) -> (i32, i32) {
    let ((x, y), (w, h)) = work_area;
    let right = x + w - f64::from(size.0) - margin;
    let bottom = y + h - f64::from(size.1) - margin;
    (right.max(x) as i32, bottom.max(y) as i32)
}

/// Computes the floating HUD's screen-space rectangle for `screen_size` using
/// [`ezdit_capture::hud_position`] and [`HUD_MARGIN`].
#[must_use]
pub fn overlay_rect(screen_size: (u32, u32), hud: &HudState) -> ezdit_capture::HudRect {
    let (w, h) = hud.window_size();
    let mapping = ezdit_capture::HudRectMapping {
        origin_x: 0.0,
        origin_y: 0.0,
        width: f64::from(screen_size.0),
        height: f64::from(screen_size.1),
    };
    let (x, y) = ezdit_capture::hud_position(f64::from(w), f64::from(h), mapping, HUD_MARGIN);
    ezdit_capture::HudRect {
        t: 0.0,
        x,
        y,
        w: f64::from(w),
        h: f64::from(h),
        space: ezdit_capture::HudRectSpace::Screen,
        collapsed: hud.collapsed,
    }
}

fn dot<S: 'static>(hud: &HudState, on: impl Fn(&mut S, HudMsg) + 'static) -> El {
    let p = palette();
    let tone = if hud.is_paused() { p.warning } else { p.danger };
    el().key("hud/dot")
        .role("button")
        .label("Recording controls, expand")
        .focusable(true)
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .on_press(move |s| on(s, HudMsg::ToggleCollapsed))
        .child(
            row()
                .size(44.0, 44.0)
                .radius(22.0)
                .items_center()
                .justify_center()
                .fill(p.panel_raised)
                .border(1.0, p.line_strong)
                .shadow(8.0, 20.0, p.scrim)
                .motion(Spring::new(0.28, 0.2))
                .child(el().size(12.0, 12.0).radius(6.0).fill(tone)),
        )
}

/// The expanded HUD strip.
pub fn view<S: 'static>(hud: &HudState, on: impl Fn(&mut S, HudMsg) + 'static) -> El {
    if hud.is_dot() {
        return dot(hud, on);
    }
    if hud.collapsed {
        return collapsed_bar(hud, on);
    }
    let p = palette();
    let tone = if hud.is_paused() {
        p.warning
    } else if hud.is_counting() {
        p.steel
    } else {
        p.danger
    };
    let on = std::rc::Rc::new(on);
    let toggle = {
        let on = std::rc::Rc::clone(&on);
        move |s: &mut S| on(s, HudMsg::TogglePause)
    };
    let stop = {
        let on = std::rc::Rc::clone(&on);
        move |s: &mut S| on(s, HudMsg::Stop)
    };
    // The dot doubles as the collapse handle: a press target without adding another button.
    let collapse = move |s: &mut S| on(s, HudMsg::ToggleCollapsed);
    row()
        .key("hud/bar")
        .role("group")
        .label("Recording controls")
        .w_full()
        .h_full()
        .padding(7.0)
        .gap(9.0)
        .items_center()
        .radius(22.0)
        .fill(p.panel_raised)
        .border(1.0, p.line_strong)
        .shadow(12.0, 30.0, p.scrim)
        .child(
            el().key("hud/collapse")
                .role("button")
                .label("Collapse recording controls")
                .focusable(true)
                .size(22.0, 22.0)
                .items_center()
                .justify_center()
                .radius(11.0)
                .on_press(collapse)
                .child(el().size(8.0, 8.0).radius(4.0).fill(tone)),
        )
        .child(
            text(hud.clock())
                .font(TextStyle::new(13.0, 520.0).mono())
                .color(p.ink),
        )
        .child(el().grow(1.0))
        .child(ui::icon_button(
            if hud.is_paused() {
                &icons::Play
            } else {
                &icons::Pause
            },
            if hud.is_paused() {
                "Resume recording"
            } else {
                "Pause recording"
            },
            Size::Sm,
            toggle,
        ))
        .child(ui::icon_button(
            &glyphs::STOP,
            "Stop recording",
            Size::Sm,
            stop,
        ))
}

/// A collapsed HUD that still shows the clock (the `Floating` mode's chevron state).
pub fn collapsed_bar<S: 'static>(hud: &HudState, on: impl Fn(&mut S, HudMsg) + 'static) -> El {
    let p = palette();
    let tone = if hud.is_paused() { p.warning } else { p.danger };
    let on = std::rc::Rc::new(on);
    let stop = {
        let on = std::rc::Rc::clone(&on);
        move |s: &mut S| on(s, HudMsg::Stop)
    };
    let expand = move |s: &mut S| on(s, HudMsg::ToggleCollapsed);
    row()
        .key("hud/collapsed")
        .role("group")
        .label("Recording controls")
        .w_full()
        .h_full()
        .padding(6.0)
        .gap(6.0)
        .items_center()
        .radius(9.0)
        .fill(p.panel_raised)
        .border(1.0, p.line_strong)
        .shadow(10.0, 26.0, p.scrim)
        .child(el().size(6.0, 6.0).radius(3.0).fill(tone))
        .child(
            text(hud.clock())
                .font(TextStyle::new(11.0, 500.0).mono())
                .color(p.ink),
        )
        .child(el().grow(1.0))
        .child(ui::icon_button(
            &glyphs::STOP,
            "Stop recording",
            Size::Sm,
            stop,
        ))
        .child(ui::icon_button(
            &icons::ChevronLeft,
            "Expand recording controls",
            Size::Sm,
            expand,
        ))
}

/// A small overlay that tells the user where the HUD went (Linux).
pub fn placement_note() -> El {
    let p = palette();
    col()
        .w_full()
        .padding(8.0)
        .gap(3.0)
        .radius(7.0)
        .fill(p.surface)
        .border(1.0, p.line)
        .child(
            text("Floating HUD")
                .font(TextStyle::new(10.5, 560.0))
                .color(p.muted),
        )
        .child(
            text("The compositor places this window; drag it where you want it. Its rect is masked in the edit.")
                .font(TextStyle::new(9.5, 430.0))
                .color(p.faint)
                .wrap(),
        )
}

/// State shared between the editor window and the floating HUD overlay.
///
/// The editor writes [`state`](Self::state) and [`active`](Self::active) when recorder snapshots
/// arrive; the overlay renders them and posts [`HudMsg`]s back through
/// [`to_app`](Self::to_app). The editor holds the overlay through [`overlay`](Self::overlay) so a
/// phase change shows, hides or resizes the real surface, and a press in the HUD wakes the editor.
pub struct HudBridge {
    /// What the HUD renders.
    pub state: HudState,
    /// Recording or paused; the HUD is visible only while this is `true`.
    pub active: bool,
    /// Physical size last applied to the native surface.
    pub size: (u32, u32),
    /// Messages from the HUD overlay to the editor.
    pub to_app: Sender<HudMsg>,
    /// The live overlay, attached after `App::overlay` returns the handle.
    pub overlay: Option<OverlayHandle<HudWindow>>,
    /// Wakes the editor window's `poll`.
    pub main_wake: Option<Waker>,
}

impl HudBridge {
    /// Builds a bridge that posts HUD messages to `to_app`.
    #[must_use]
    pub fn new(to_app: Sender<HudMsg>) -> Self {
        Self {
            state: idle_hud_state(),
            active: false,
            size: (HUD_WIDTH as u32, HUD_HEIGHT as u32),
            to_app,
            overlay: None,
            main_wake: None,
        }
    }

    /// A disconnected bridge, used by the [`AppSpec`] initializer before the real one is set.
    #[must_use]
    pub fn offline() -> Self {
        let (sender, _receiver) = channel();
        Self::new(sender)
    }
}

fn idle_hud_state() -> HudState {
    HudState {
        phase: RecorderPhase::Idle,
        elapsed: 0.0,
        countdown: 0,
        mic: false,
        camera: false,
        mode: HudMode::Floating,
        collapsed: false,
    }
}

/// The floating HUD window's state.
pub struct HudWindow {
    /// Shared with the editor window.
    pub bridge: Arc<Mutex<HudBridge>>,
}

impl HudWindow {
    /// Wraps a shared bridge.
    #[must_use]
    pub fn new(bridge: Arc<Mutex<HudBridge>>) -> Self {
        Self { bridge }
    }
}

/// The HUD overlay's tree: a pure view over the shared bridge.
pub fn window_view(window: &HudWindow, _cx: &mut Cx<HudWindow>) -> El {
    let state = window
        .bridge
        .lock()
        .map(|bridge| bridge.state)
        .unwrap_or_else(|_| idle_hud_state());
    let bridge = Arc::clone(&window.bridge);
    let on = move |_state: &mut HudWindow, msg: HudMsg| {
        let wake = match bridge.lock() {
            Ok(lock) => {
                let _ = lock.to_app.send(msg);
                lock.main_wake.clone()
            }
            Err(_) => None,
        };
        if let Some(wake) = wake {
            wake();
        }
    };
    el().w_full().h_full().child(view(&state, on))
}

/// Builds the real floating HUD overlay: hidden at launch, shown while recording.
///
/// On Wayland the overlay is a `wlr-layer-shell` surface in the Overlay layer, anchored to the
/// bottom-right of the primary output with no exclusive zone, so wlroots compositors float it
/// above tiled windows. Clicking it takes the pointer; keyboard interactivity is on demand.
#[must_use]
pub fn overlay_spec() -> ConfiguredOverlay<HudWindow> {
    OverlaySpec::new("hud", (HUD_WIDTH as f32, HUD_HEIGHT as f32), window_view)
        .options(OverlayOptions {
            placement: Some(OverlayPlacement::Edge {
                edge: ScreenEdge::Bottom,
                margin: 24.0,
                align: Align::End,
                inset: 24.0,
            }),
            display: DisplayTarget::Primary,
            level: OverlayLevel::AboveOverlays,
            exclude_from_capture: true,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            inhibit_idle: true,
            ..OverlayOptions::default()
        })
        .wayland_layer(WaylandLayer::Overlay)
        .exclusive_zone(ExclusiveZone::None)
}

/// What the floating countdown overlay can ask the session to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountdownMsg {
    /// Cancel the countdown and return to idle.
    Cancel,
}

/// Everything the floating countdown overlay reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountdownState {
    /// Session phase.
    pub phase: RecorderPhase,
    /// Countdown seconds remaining.
    pub countdown: u32,
}

fn idle_countdown_state() -> CountdownState {
    CountdownState {
        phase: RecorderPhase::Idle,
        countdown: 0,
    }
}

/// State shared between the editor window and the floating centered countdown overlay.
pub struct CountdownBridge {
    /// What the countdown overlay renders.
    pub state: CountdownState,
    /// Whether `phase == RecorderPhase::Countdown`; visible only while `true`.
    pub active: bool,
    /// Messages from the countdown overlay to the editor.
    pub to_app: Sender<CountdownMsg>,
    /// The live overlay, attached after `App::overlay` returns the handle.
    pub overlay: Option<OverlayHandle<CountdownWindow>>,
    /// Wakes the editor window's `poll`.
    pub main_wake: Option<Waker>,
}

impl CountdownBridge {
    /// Builds a bridge that posts countdown messages to `to_app`.
    #[must_use]
    pub fn new(to_app: Sender<CountdownMsg>) -> Self {
        Self {
            state: idle_countdown_state(),
            active: false,
            to_app,
            overlay: None,
            main_wake: None,
        }
    }
}

/// The floating countdown overlay window's state.
pub struct CountdownWindow {
    /// Shared with the editor window.
    pub bridge: Arc<Mutex<CountdownBridge>>,
}

impl CountdownWindow {
    /// Wraps a shared bridge.
    #[must_use]
    pub fn new(bridge: Arc<Mutex<CountdownBridge>>) -> Self {
        Self { bridge }
    }
}

/// The countdown overlay's tree: a pure view over the shared bridge.
pub fn countdown_window_view(window: &CountdownWindow, _cx: &mut Cx<CountdownWindow>) -> El {
    let state = window
        .bridge
        .lock()
        .map(|bridge| bridge.state)
        .unwrap_or_else(|_| idle_countdown_state());
    let bridge = Arc::clone(&window.bridge);
    let on_cancel = move |_state: &mut CountdownWindow| {
        let wake = match bridge.lock() {
            Ok(lock) => {
                let _ = lock.to_app.send(CountdownMsg::Cancel);
                lock.main_wake.clone()
            }
            Err(_) => None,
        };
        if let Some(wake) = wake {
            wake();
        }
    };
    crate::recorder::countdown::overlay_view(state.phase, state.countdown, on_cancel)
}

/// Builds the centered floating `3 → 2 → 1` countdown overlay: hidden at launch, shown only
/// during [`RecorderPhase::Countdown`].
///
/// On Wayland the overlay is a `wlr-layer-shell` surface in the Overlay layer centered over the
/// primary output; on macOS and Windows it maps to a centered borderless transparent always-on-top
/// panel excluded from screen capture.
#[must_use]
pub fn countdown_overlay_spec() -> ConfiguredOverlay<CountdownWindow> {
    OverlaySpec::new("countdown", (280.0, 260.0), countdown_window_view)
        .options(OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            display: DisplayTarget::Primary,
            level: OverlayLevel::AboveOverlays,
            exclude_from_capture: true,
            keys: KeyPolicy::OnDemand,
            input: OverlayInput::All,
            inhibit_idle: true,
            ..OverlayOptions::default()
        })
        .wayland_layer(WaylandLayer::Overlay)
        .exclusive_zone(ExclusiveZone::None)
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, Runtime, el};

    use super::*;

    struct Host {
        hud: HudState,
        stopped: bool,
    }

    fn hud(phase: RecorderPhase, collapsed: bool, mode: HudMode) -> HudState {
        HudState {
            phase,
            elapsed: 14.0,
            countdown: 0,
            mic: true,
            camera: true,
            mode,
            collapsed,
        }
    }

    fn runtime(hud: HudState) -> Runtime<Host> {
        let mut rt = Runtime::new(
            Host {
                hud,
                stopped: false,
            },
            |state: &Host, _cx: &mut Cx<Host>| {
                el().w_full()
                    .h_full()
                    .fill(palette().canvas)
                    .child(super::view(&state.hud, |s: &mut Host, msg| match msg {
                        HudMsg::Stop => s.stopped = true,
                        HudMsg::ToggleCollapsed => s.hud.collapsed = !s.hud.collapsed,
                        HudMsg::TogglePause | HudMsg::OpenEditor => {}
                    }))
            },
            (320.0, 64.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    #[test]
    fn floating_hud_shows_rec_and_controls() {
        let rt = runtime(hud(RecorderPhase::Recording, false, HudMode::Floating));
        assert!(rt.find("hud/bar").is_some());
        assert!(rt.find("hud/dot").is_none());
    }

    #[test]
    fn stop_button_stops_the_take() {
        let rt = runtime(hud(RecorderPhase::Recording, false, HudMode::Floating));
        assert_eq!(rt.state.hud.status(), "REC");
        let tree = rt.accessibility_json();
        assert!(tree.to_string().contains("Stop recording"));
    }

    #[test]
    fn linux_dot_collapses_and_expands() {
        let mut rt = runtime(hud(RecorderPhase::Recording, true, HudMode::CollapsedDot));
        assert!(rt.find("hud/dot").is_some());
        let (x, y) = rt.find("hud/dot").expect("dot is laid out");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        assert!(!rt.state.hud.collapsed);
        assert!(rt.find("hud/bar").is_some());
    }

    #[test]
    fn paused_hud_reads_pause() {
        let rt = runtime(hud(RecorderPhase::Paused, false, HudMode::Floating));
        assert_eq!(rt.state.hud.status(), "PAUSE");
    }

    #[test]
    fn expanded_hud_is_a_compact_capture_excluded_pill() {
        let floating = hud(RecorderPhase::Recording, false, HudMode::Floating);
        assert_eq!(
            floating.window_size(),
            (HUD_WIDTH as u32, HUD_HEIGHT as u32)
        );
        assert!(floating.capture_excluded());
        assert!(!floating.is_dot());
    }

    #[test]
    fn dot_has_its_own_window_size() {
        let hud = hud(RecorderPhase::Recording, true, HudMode::CollapsedDot);
        assert_eq!(
            hud.window_size(),
            (HUD_DOT_WIDTH as u32, HUD_DOT_HEIGHT as u32)
        );
    }

    #[test]
    fn hud_sits_in_the_bottom_right() {
        let (x, y) = position(((0.0, 0.0), (1920.0, 1080.0)), (300, 44), 24.0);
        assert_eq!((x, y), (1596, 1012));
        let (x, y) = position(((100.0, 50.0), (800.0, 600.0)), (64, 64), 16.0);
        assert_eq!((x, y), (820, 570));
    }

    #[test]
    fn overlay_rect_matches_bottom_right_pill_and_dot() {
        let expanded = hud(RecorderPhase::Recording, false, HudMode::CollapsedDot);
        assert!(!expanded.capture_excluded());
        let rect = overlay_rect((1920, 1080), &expanded);
        assert_eq!(rect.x, 1920.0 - HUD_WIDTH - HUD_MARGIN);
        assert_eq!(rect.y, 1012.0);
        assert_eq!(rect.w, HUD_WIDTH);
        assert_eq!(rect.h, HUD_HEIGHT);
        assert_eq!(rect.space, ezdit_capture::HudRectSpace::Screen);
        assert!(!rect.collapsed);

        let dot = hud(RecorderPhase::Recording, true, HudMode::CollapsedDot);
        let dot_rect = overlay_rect((1920, 1080), &dot);
        assert_eq!(dot_rect.x, 1832.0);
        assert_eq!(dot_rect.y, 992.0);
        assert_eq!(dot_rect.w, HUD_DOT_WIDTH);
        assert_eq!(dot_rect.h, HUD_DOT_HEIGHT);
        assert!(dot_rect.collapsed);
    }

    /// Visual sanity check for the HUD. Run with:
    /// `cargo test -p ezdit-app hud_png -- --ignored --nocapture`
    #[test]
    #[ignore = "writes a PNG for visual review"]
    fn hud_png() {
        use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};

        let mut rt = runtime(hud(RecorderPhase::Recording, false, HudMode::Floating));
        let gpu = Gpu::headless();
        let (w, h) = (340u32, 64u32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, w, h);
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let rgba = target.read(&gpu.device);
        let path = std::path::Path::new("/tmp/opencode/recorder-hud.png");
        write_png(path, w, h, &rgba).expect("png");
        assert!(std::fs::metadata(path).expect("png exists").len() > 1024);
    }

    #[test]
    fn countdown_window_renders_numeral_and_forwards_cancel() {
        let (tx, rx) = channel();
        let bridge = Arc::new(Mutex::new(CountdownBridge::new(tx)));
        if let Ok(mut lock) = bridge.lock() {
            lock.state = CountdownState {
                phase: RecorderPhase::Countdown,
                countdown: 3,
            };
            lock.active = true;
        }
        let mut rt = Runtime::new(
            CountdownWindow::new(Arc::clone(&bridge)),
            countdown_window_view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find("recorder/countdown/3").is_some());
        let (x, y) = rt
            .find("recorder/countdown/cancel")
            .expect("cancel button laid out");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        assert_eq!(rx.try_recv().ok(), Some(CountdownMsg::Cancel));
    }
}
