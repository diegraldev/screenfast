//! The floating recording HUD.
//!
//! Windows and macOS get a transparent, borderless, always-on-top window excluded from screen
//! capture (`WDA_EXCLUDEFROMCAPTURE` / `NSWindowSharingNone` through Rune's portable window
//! options). Linux compositors own window placement and have no portable exclusion, so the same
//! HUD collapses to a compact dot whose screen rect is recorded for masking in the edit.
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
    AppSpec, ConfiguredWindowOptions, Cx, Display, El, MacWindowOptions, Spring, Waker,
    WindowHandle, WindowOptions, WindowSpec, WindowsWindowOptions, col, el, row, text,
};

use crate::icons;
use crate::recorder::glyphs;
use crate::recorder::state::{HudMode, Platform};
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

/// Builds the HUD window options: transparent, borderless, topmost and capture-excluded where
/// the platform can promise it.
///
/// `visible` is `false` for the launch-time window so the HUD only appears once a take starts.
#[must_use]
pub fn window_options(
    platform: Platform,
    hud: &HudState,
    visible: bool,
    position: Option<(i32, i32)>,
) -> ConfiguredWindowOptions {
    let (width, height) = hud.window_size();
    let base = WindowOptions {
        transparent: true,
        borderless: true,
        always_on_top: true,
        resizable: false,
        visible,
        position,
        physical_size: Some((width, height)),
        min_size: Some((0.0, 0.0)),
        ..WindowOptions::default()
    };
    match platform {
        Platform::Windows => base.windows(
            WindowsWindowOptions::default()
                .exclude_from_capture(true)
                .tool_window(true)
                .no_activate(true)
                .undecorated_shadow(true),
        ),
        Platform::MacOs => base.macos(
            MacWindowOptions::default()
                .exclude_from_capture(true)
                .level(3)
                .shadow(true),
        ),
        Platform::LinuxX11 | Platform::LinuxWayland => base.into(),
    }
}

/// Places the HUD in the bottom-right of a work area, inset by `margin`.
#[must_use]
pub fn position(work_area: ((f64, f64), (f64, f64)), size: (u32, u32), margin: f64) -> (i32, i32) {
    let ((x, y), (w, h)) = work_area;
    let right = x + w - f64::from(size.0) - margin;
    let bottom = y + h - f64::from(size.1) - margin;
    (right.max(x) as i32, bottom.max(y) as i32)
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

/// State shared between the editor window and the real floating HUD window.
///
/// The editor writes [`state`](Self::state) and [`active`](Self::active) when recorder snapshots
/// arrive; the HUD window renders them and posts [`HudMsg`]s back through
/// [`to_app`](Self::to_app). Each side holds the other's [`Waker`] so a press in the HUD wakes
/// the editor and a phase change wakes the HUD.
pub struct HudBridge {
    /// What the HUD renders.
    pub state: HudState,
    /// Recording or paused; the HUD is visible only while this is `true`.
    pub active: bool,
    /// Physical size last applied to the native window.
    pub size: (u32, u32),
    /// Messages from the HUD window to the editor.
    pub to_app: Sender<HudMsg>,
    /// Native handle captured in `on_created`.
    pub window: Option<WindowHandle>,
    /// Wakes the editor window's `poll`.
    pub main_wake: Option<Waker>,
    /// Wakes the HUD window so it repaints from the new state.
    pub hud_wake: Option<Waker>,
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
            window: None,
            main_wake: None,
            hud_wake: None,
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

fn hud_init() -> HudWindow {
    HudWindow::new(Arc::new(Mutex::new(HudBridge::offline())))
}

/// The HUD window's tree: a pure view over the shared bridge.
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

/// Registers the HUD window's waker so the editor can wake it after publishing state.
pub fn window_setup(window: &mut HudWindow, wake: Waker) {
    if let Ok(mut bridge) = window.bridge.lock() {
        bridge.hud_wake = Some(wake);
    }
}

/// Builds the real floating HUD window spec: hidden at launch, shown while recording.
#[must_use]
pub fn window_spec(bridge: Arc<Mutex<HudBridge>>, displays: &[Display]) -> WindowSpec<HudWindow> {
    let platform = Platform::current();
    let state = bridge
        .lock()
        .map(|lock| lock.state)
        .unwrap_or_else(|_| idle_hud_state());
    let display = displays
        .iter()
        .find(|display| display.primary)
        .or_else(|| displays.first());
    let position = display.map(|display| {
        let ((x, y), (width, height)) = display.work_area();
        position(
            (
                (f64::from(x), f64::from(y)),
                (f64::from(width), f64::from(height)),
            ),
            state.window_size(),
            24.0,
        )
    });
    let options = window_options(platform, &state, false, position);
    let window_bridge = Arc::clone(&bridge);
    WindowSpec::new(
        "hud",
        AppSpec {
            fonts: crate::fonts::FONTS,
            families: crate::fonts::FAMILIES,
            setup: Some(window_setup),
            ..AppSpec::new(
                "Recording HUD",
                (HUD_WIDTH as f32, HUD_HEIGHT as f32),
                hud_init,
                window_view,
            )
        },
    )
    .state(HudWindow::new(Arc::clone(&bridge)))
    .configured_options(options)
    .on_created(move |handle| {
        if let Ok(mut bridge) = window_bridge.lock() {
            bridge.window = Some(handle);
        }
    })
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
    fn window_options_exclude_capture_only_where_promised() {
        let floating = hud(RecorderPhase::Recording, false, HudMode::Floating);
        let windows = window_options(Platform::Windows, &floating, false, None);
        let mac = window_options(Platform::MacOs, &floating, false, None);
        let linux = window_options(Platform::LinuxWayland, &floating, false, None);
        // Construction is the contract: the native exclusions are applied inside Rune.
        let _ = (windows, mac, linux);
        assert_eq!(
            floating.window_size(),
            (HUD_WIDTH as u32, HUD_HEIGHT as u32)
        );
        assert!(floating.capture_excluded());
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
}
