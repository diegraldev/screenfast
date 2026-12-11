//! Recorder setup state: sources, devices, toggles, countdown and preferences.
//!
//! Everything here is plain data and pure transitions so the headless tree tests drive exactly
//! the states the capture session reports. The shell owns the session and answers [`Msg::Start`];
//! this module never touches the platform.

use std::collections::BTreeMap;

use ezdit_capture::{
    CaptureSurface, DeviceCatalog, PHONE_CAMERA_DEVICE_ID, PHONE_CAMERA_LABEL, PanelMode,
    PhoneCameraStatus, RecorderPhase, RecordingOptions, RecordingResult, format_elapsed,
    is_phone_camera_id,
};
use serde::{Deserialize, Serialize};

use crate::recorder::hotkeys::HotkeyMap;

/// Countdown durations offered in the setup card, in seconds.
pub const COUNTDOWNS: [u32; 3] = [0, 3, 5];

/// Capture frame rates offered in the setup card, in frames per second.
pub const FRAME_RATES: [u32; 2] = [30, 60];

fn default_frame_rate() -> u32 {
    60
}

/// Which kind of surface the picker shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceTab {
    /// Whole monitors.
    #[default]
    Screen,
    /// Individual application windows.
    Window,
}

impl SourceTab {
    /// Both tabs, in display order.
    pub const ALL: [Self; 2] = [Self::Screen, Self::Window];

    /// Tab label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Screen => "Screens",
            Self::Window => "Windows",
        }
    }

    /// The capture surface this tab produces.
    pub fn surface(self) -> CaptureSurface {
        match self {
            Self::Screen => CaptureSurface::Monitor,
            Self::Window => CaptureSurface::Window,
        }
    }
}

/// One pickable screen or window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceItem {
    /// Stable backend id.
    pub id: String,
    /// Window title or monitor name.
    pub title: String,
    /// Owning application, when the backend reports one.
    pub app: String,
    /// Native width in pixels.
    pub width: u32,
    /// Native height in pixels.
    pub height: u32,
    /// Whether the picker lists it under Screens or Windows.
    pub tab: SourceTab,
}

impl SurfaceItem {
    /// A monitor entry.
    #[must_use]
    pub fn screen(
        id: impl Into<String>,
        title: impl Into<String>,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            app: String::new(),
            width,
            height,
            tab: SourceTab::Screen,
        }
    }

    /// A window entry.
    #[must_use]
    pub fn window(
        id: impl Into<String>,
        title: impl Into<String>,
        app: impl Into<String>,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            app: app.into(),
            width,
            height,
            tab: SourceTab::Window,
        }
    }

    /// `1920 × 1080` formatted for the tile caption.
    #[must_use]
    pub fn dimensions(&self) -> String {
        format!("{} × {}", self.width, self.height)
    }
}

/// A camera, microphone or loopback choice.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceChoice {
    /// The source is off.
    #[default]
    Off,
    /// The platform default device.
    Default,
    /// A specific device id, with its label kept for the closed dropdown.
    Device { id: String, label: String },
}

impl SourceChoice {
    /// Builds a choice from a catalog entry, collapsing the platform default.
    #[must_use]
    pub fn from_device(id: &str, label: &str) -> Self {
        if id.is_empty() || id == "default" {
            Self::Default
        } else {
            Self::Device {
                id: id.to_owned(),
                label: label.to_owned(),
            }
        }
    }

    /// The device id handed to capture, or `None` when off/default.
    #[must_use]
    pub fn device_id(&self) -> Option<&str> {
        match self {
            Self::Device { id, .. } => Some(id),
            Self::Off | Self::Default => None,
        }
    }

    /// Whether the source records at all.
    #[must_use]
    pub fn is_on(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Text shown on the closed control.
    #[must_use]
    pub fn label(&self, default_label: &'static str) -> String {
        match self {
            Self::Off => "Off".to_owned(),
            Self::Default => default_label.to_owned(),
            Self::Device { label, .. } => label.clone(),
        }
    }
}

/// Device lists from the capture crate, ready for the picker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Devices {
    /// Cameras.
    pub cameras: Vec<(String, String)>,
    /// Microphones and other audio inputs.
    pub microphones: Vec<(String, String)>,
    /// Loopback inputs that mirror desktop audio.
    pub system_audio: Vec<(String, String)>,
}

impl Devices {
    /// Converts a capture catalog into picker rows.
    #[must_use]
    pub fn from_catalog(catalog: &DeviceCatalog) -> Self {
        let pairs = |items: &[ezdit_capture::DeviceOption]| {
            items
                .iter()
                .map(|item| (item.id.clone(), item.label.clone()))
                .collect::<Vec<_>>()
        };
        Self {
            cameras: pairs(&catalog.cameras),
            microphones: pairs(&catalog.microphones),
            system_audio: pairs(&catalog.system_audio),
        }
    }

    /// Rows for a source, with `Off` and the platform default in front.
    #[must_use]
    pub fn options(&self, kind: DeviceKind) -> Vec<(String, String)> {
        let list = match kind {
            DeviceKind::Camera => &self.cameras,
            DeviceKind::Microphone => &self.microphones,
            DeviceKind::SystemAudio => &self.system_audio,
        };
        let mut rows = vec![
            (String::new(), "Off".to_owned()),
            (String::new(), default_label(kind).to_owned()),
        ];
        rows.extend(list.iter().cloned());
        rows
    }
}

/// Which device list a dropdown reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    /// Camera list.
    Camera,
    /// Microphone list.
    Microphone,
    /// System audio list.
    SystemAudio,
}

/// The default label for a device kind.
fn default_label(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Camera => "Default camera",
        DeviceKind::Microphone => "Default microphone",
        DeviceKind::SystemAudio => "From shared device",
    }
}

/// The recording-time Keys preferences, mirroring `keysPreferences.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeysPreferences {
    /// Generate the keystroke overlay when a take lands.
    pub overlay: bool,
    /// Generate click and typing SFX when a take lands.
    pub sfx: bool,
}

impl Default for KeysPreferences {
    fn default() -> Self {
        Self {
            overlay: true,
            sfx: true,
        }
    }
}

/// Preferences persisted between launches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecorderPreferences {
    /// Camera choice.
    pub camera: SourceChoice,
    /// Microphone choice.
    pub microphone: SourceChoice,
    /// Record system audio.
    pub system_audio: bool,
    /// Optional explicit loopback input.
    pub system_audio_device: Option<String>,
    /// Countdown seconds (one of [`COUNTDOWNS`]).
    pub countdown: u32,
    /// Capture frame rate in fps (one of [`FRAME_RATES`]).
    #[serde(default = "default_frame_rate")]
    pub frame_rate: u32,
    /// Create auto-zoom blocks from recorded clicks.
    pub auto_zoom: bool,
    /// Keys overlay and SFX preferences.
    pub keys: KeysPreferences,
    /// Capture pointer telemetry (cursor and clicks).
    pub telemetry: bool,
    /// Register global start/pause/stop hotkeys during a take.
    pub hotkeys: bool,
    /// Show the floating HUD when the platform supports it.
    pub floating_hud: bool,
}

impl Default for RecorderPreferences {
    fn default() -> Self {
        Self {
            camera: SourceChoice::Off,
            microphone: SourceChoice::Default,
            system_audio: true,
            system_audio_device: None,
            countdown: 3,
            frame_rate: default_frame_rate(),
            auto_zoom: true,
            keys: KeysPreferences::default(),
            telemetry: true,
            hotkeys: true,
            floating_hud: true,
        }
    }
}

/// Storage keys. The first two match the TypeScript app so existing prefs carry over.
pub mod keys {
    /// Keystroke overlay preference.
    pub const KEYS_OVERLAY: &str = "ezdit.recording.keys";
    /// Click and typing SFX preference.
    pub const KEYS_SFX: &str = "ezdit.recording.sfx";
    /// Camera choice.
    pub const CAMERA: &str = "ezdit.recording.camera";
    /// Microphone choice.
    pub const MICROPHONE: &str = "ezdit.recording.microphone";
    /// System audio toggle.
    pub const SYSTEM_AUDIO: &str = "ezdit.recording.systemAudio";
    /// System audio device.
    pub const SYSTEM_AUDIO_DEVICE: &str = "ezdit.recording.systemAudioDevice";
    /// Countdown seconds.
    pub const COUNTDOWN: &str = "ezdit.recording.countdown";
    /// Capture frame rate.
    pub const FRAME_RATE: &str = "ezdit.recording.frameRate";
    /// Auto-zoom toggle.
    pub const AUTO_ZOOM: &str = "ezdit.recording.autoZoom";
    /// Pointer telemetry toggle.
    pub const TELEMETRY: &str = "ezdit.recording.telemetry";
    /// Global hotkeys toggle.
    pub const HOTKEYS: &str = "ezdit.recording.hotkeys";
    /// Floating HUD toggle.
    pub const FLOATING_HUD: &str = "ezdit.recording.floatingHud";
}

/// A synchronous key-value store, so preferences load before the first frame.
pub trait PreferenceStore {
    /// Reads a key.
    fn get(&self, key: &str) -> Option<String>;
    /// Writes a key; failures are the store's concern.
    fn set(&mut self, key: &str, value: String);
}

/// An in-memory store for tests and headless runs.
#[derive(Clone, Debug, Default)]
pub struct MemoryPreferences {
    values: BTreeMap<String, String>,
}

impl MemoryPreferences {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl PreferenceStore for MemoryPreferences {
    fn get(&self, key: &str) -> Option<String> {
        self.values.get(key).cloned()
    }

    fn set(&mut self, key: &str, value: String) {
        self.values.insert(key.to_owned(), value);
    }
}

fn read_bool(store: &dyn PreferenceStore, key: &str, fallback: bool) -> bool {
    match store.get(key) {
        Some(value) => value == "true",
        None => fallback,
    }
}

fn read_source(store: &dyn PreferenceStore, key: &str, fallback: SourceChoice) -> SourceChoice {
    match store.get(key) {
        Some(encoded) => serde_json::from_str(&encoded).unwrap_or(fallback),
        None => fallback,
    }
}

impl RecorderPreferences {
    /// Loads preferences, falling back to the defaults for missing keys.
    #[must_use]
    pub fn load(store: &dyn PreferenceStore) -> Self {
        let fallback = Self::default();
        let countdown = store
            .get(keys::COUNTDOWN)
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| COUNTDOWNS.contains(value))
            .unwrap_or(fallback.countdown);
        let frame_rate = store
            .get(keys::FRAME_RATE)
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| FRAME_RATES.contains(value))
            .unwrap_or(fallback.frame_rate);
        Self {
            camera: read_source(store, keys::CAMERA, fallback.camera),
            microphone: read_source(store, keys::MICROPHONE, fallback.microphone),
            system_audio: read_bool(store, keys::SYSTEM_AUDIO, fallback.system_audio),
            system_audio_device: store
                .get(keys::SYSTEM_AUDIO_DEVICE)
                .filter(|value| !value.is_empty()),
            countdown,
            frame_rate,
            auto_zoom: read_bool(store, keys::AUTO_ZOOM, fallback.auto_zoom),
            keys: KeysPreferences {
                overlay: read_bool(store, keys::KEYS_OVERLAY, fallback.keys.overlay),
                sfx: read_bool(store, keys::KEYS_SFX, fallback.keys.sfx),
            },
            telemetry: read_bool(store, keys::TELEMETRY, fallback.telemetry),
            hotkeys: read_bool(store, keys::HOTKEYS, fallback.hotkeys),
            floating_hud: read_bool(store, keys::FLOATING_HUD, fallback.floating_hud),
        }
    }

    /// Writes every preference, stringifying choices as JSON so labels survive.
    pub fn save(&self, store: &mut dyn PreferenceStore) {
        let source = |choice: &SourceChoice| {
            serde_json::to_string(choice).unwrap_or_else(|_| "\"default\"".to_owned())
        };
        store.set(keys::CAMERA, source(&self.camera));
        store.set(keys::MICROPHONE, source(&self.microphone));
        store.set(keys::SYSTEM_AUDIO, self.system_audio.to_string());
        match &self.system_audio_device {
            Some(device) => store.set(keys::SYSTEM_AUDIO_DEVICE, device.clone()),
            None => store.set(keys::SYSTEM_AUDIO_DEVICE, String::new()),
        }
        store.set(keys::COUNTDOWN, self.countdown.to_string());
        store.set(keys::FRAME_RATE, self.frame_rate.to_string());
        store.set(keys::AUTO_ZOOM, self.auto_zoom.to_string());
        store.set(keys::KEYS_OVERLAY, self.keys.overlay.to_string());
        store.set(keys::KEYS_SFX, self.keys.sfx.to_string());
        store.set(keys::TELEMETRY, self.telemetry.to_string());
        store.set(keys::HOTKEYS, self.hotkeys.to_string());
        store.set(keys::FLOATING_HUD, self.floating_hud.to_string());
    }
}

/// The desktop family, which decides HUD placement and shortcut labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// Windows.
    Windows,
    /// macOS.
    MacOs,
    /// Linux under X11.
    LinuxX11,
    /// Linux under a Wayland compositor.
    LinuxWayland,
}

impl Platform {
    /// The running platform.
    #[must_use]
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Self::LinuxWayland
        } else {
            Self::LinuxX11
        }
    }

    /// Linux under a Wayland compositor, where xdg-desktop-portal owns capture consent.
    #[must_use]
    pub fn is_wayland(self) -> bool {
        matches!(self, Self::LinuxWayland)
    }

    /// Whether the OS can exclude a window from screen capture.
    #[must_use]
    pub fn excludes_hud_from_capture(self) -> bool {
        matches!(self, Self::Windows | Self::MacOs)
    }

    /// Whether the OS lets an app place a borderless window freely.
    #[must_use]
    pub fn positions_windows(self) -> bool {
        !self.is_wayland()
    }

    /// The compact shortcut label prefix (`⌘⇧` or `Ctrl+Shift`).
    #[must_use]
    pub fn modifier_label(self) -> &'static str {
        match self {
            Self::MacOs => "⌘⇧",
            Self::Windows | Self::LinuxX11 | Self::LinuxWayland => "Ctrl+Shift",
        }
    }
}

/// How the floating HUD presents itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudMode {
    /// A separate always-on-top window, excluded from capture on Windows and macOS.
    Floating,
    /// A small dot window on Linux, where placement and exclusion are compositor-controlled.
    CollapsedDot,
    /// Drawn inside the main window when the user turned the floating HUD off.
    InApp,
}

impl HudMode {
    /// Human-readable explanation shown in the settings panel.
    #[must_use]
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Floating => {
                "The HUD floats above other windows and is excluded from the recording."
            }
            Self::CollapsedDot => {
                "The compositor places the HUD; it collapses to a dot and its rect is masked in the editor."
            }
            Self::InApp => {
                "The HUD stays inside the editor and may appear in a full-screen capture."
            }
        }
    }
}

/// Picks the HUD presentation for a platform and the user's preference.
#[must_use]
pub fn hud_mode(platform: Platform, floating_enabled: bool) -> HudMode {
    if !floating_enabled {
        return HudMode::InApp;
    }
    // Windows and macOS get a normal always-on-top panel; Linux gets a wlr-layer-shell overlay
    // (Wayland) or an override-redirect window (X11) whose small surface the compositor owns.
    // Both start expanded; the dot is only a user-chosen collapse.
    match platform {
        Platform::Windows | Platform::MacOs => HudMode::Floating,
        Platform::LinuxX11 | Platform::LinuxWayland => HudMode::CollapsedDot,
    }
}

/// A finished take shown in the saved badge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedTake {
    /// Duration in seconds.
    pub duration: f64,
    /// Total bytes across all sources.
    pub bytes: u64,
}

impl SavedTake {
    /// Summarises a recording result.
    #[must_use]
    pub fn from_result(result: &RecordingResult) -> Self {
        Self {
            duration: result.duration,
            bytes: result_bytes(result),
        }
    }

    /// `Saved 00:14 · 120 MB`.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "Saved {} · {}",
            format_elapsed(self.duration),
            format_bytes(self.bytes)
        )
    }
}

/// Total bytes written by every source of a take.
#[must_use]
pub fn result_bytes(result: &RecordingResult) -> u64 {
    result.screen.bytes
        + result.webcam.as_ref().map_or(0, |asset| asset.bytes)
        + result.mic.as_ref().map_or(0, |asset| asset.bytes)
        + result.system_audio.as_ref().map_or(0, |asset| asset.bytes)
}

/// Formats a byte count the way the take badge does.
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 MB".to_owned();
    }
    let megabytes = bytes as f64 / (1024.0 * 1024.0);
    if megabytes < 0.1 {
        "<0.1 MB".to_owned()
    } else if megabytes < 1000.0 {
        if megabytes < 10.0 {
            format!("{megabytes:.1} MB")
        } else {
            format!("{megabytes:.0} MB")
        }
    } else {
        format!("{:.1} GB", megabytes / 1024.0)
    }
}

/// A live thumbnail for one surface, fed by the backend.
pub struct SurfaceThumb {
    /// The texture Rune presents.
    pub surface: rune::NativeSurface,
    /// Source width in pixels.
    pub width: u32,
    /// Source height in pixels.
    pub height: u32,
}

impl SurfaceThumb {
    /// An empty thumbnail surface; the backend pushes NV12 frames into it.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            surface: rune::NativeSurface::new(),
            width,
            height,
        }
    }

    /// Aspect ratio as `width / height`.
    #[must_use]
    pub fn aspect(&self) -> f32 {
        if self.height == 0 {
            16.0 / 9.0
        } else {
            self.width as f32 / self.height as f32
        }
    }
}

/// The phone pairing panel's data: the QR payload URL plus the live server status.
///
/// The QR module grid is computed once when the panel data is built (see
/// [`PhoneCameraUi::new`]) and cached, so `view` never re-encodes it per frame.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneCameraUi {
    /// Pairing URL (QR payload).
    pub url: String,
    /// Live server status (connected, resolution, fps).
    pub status: PhoneCameraStatus,
    /// QR module grid (`true` = dark module), without the quiet zone.
    pub qr: Vec<Vec<bool>>,
}

impl PhoneCameraUi {
    /// Builds panel data from a server status snapshot, encoding the QR grid once.
    #[must_use]
    pub fn new(url: String, status: PhoneCameraStatus) -> Self {
        let qr = qr_modules(&url);
        Self { url, status, qr }
    }

    /// One-line status for the panel badge (`Waiting for phone…`, `Phone connected · …`).
    #[must_use]
    pub fn status_label(&self) -> String {
        self.status.label()
    }
}

/// Encodes `payload` as a QR module grid (`true` = dark). Returns an empty grid when the
/// payload cannot be encoded (the panel then shows the URL text only).
#[must_use]
pub fn qr_modules(payload: &str) -> Vec<Vec<bool>> {
    let Ok(code) = qrcode::QrCode::new(payload.as_bytes()) else {
        return Vec::new();
    };
    let width = code.width();
    let colors = code.to_colors();
    (0..width)
        .map(|y| {
            (0..width)
                .map(|x| colors.get(y * width + x) == Some(&qrcode::Color::Dark))
                .collect()
        })
        .collect()
}

/// Messages the recorder UI sends to its owner.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// Switch the picker tab.
    SetTab(SourceTab),
    /// Pick a surface by id.
    SelectSurface(String),
    /// Ask the capture backend to refresh surfaces and devices.
    RefreshSources,
    /// Replace the surface list.
    SetSurfaces(Vec<SurfaceItem>),
    /// Replace the device list.
    SetDevices(Devices),
    /// Choose a camera.
    SetCamera(SourceChoice),
    /// The phone pairing server's live panel data (`None` when it is not running).
    ///
    /// Pushed by the shell from the server's status channel (event-driven): the shell starts
    /// the server only while the phone camera is picked, and stops it the moment the user
    /// switches away, closes the dialog, or stops recording.
    SetPhoneCamera(Option<PhoneCameraUi>),
    /// Choose a microphone.
    SetMicrophone(SourceChoice),
    /// Toggle system audio.
    ToggleSystemAudio(bool),
    /// Choose a loopback device.
    SetSystemAudioDevice(Option<String>),
    /// Toggle pointer telemetry.
    ToggleTelemetry(bool),
    /// Toggle auto-zoom blocks.
    ToggleAutoZoom(bool),
    /// Toggle the keystroke overlay.
    ToggleKeysOverlay(bool),
    /// Toggle click and typing SFX.
    ToggleKeysSfx(bool),
    /// Toggle global hotkeys.
    ToggleHotkeys(bool),
    /// Toggle the floating HUD.
    ToggleFloatingHud(bool),
    /// Set the countdown length.
    SetCountdown(u32),
    /// Set the capture frame rate.
    SetFrameRate(u32),
    /// Open a dropdown by id, or close it when `None`.
    OpenSelect(Option<&'static str>),
    /// Start a take.
    Start,
    /// Pause or resume.
    TogglePause,
    /// Stop and save.
    Stop,
    /// Discard the countdown or take.
    Cancel,
    /// The session entered a new phase.
    SetPhase(RecorderPhase),
    /// The session clock advanced.
    Tick { elapsed: f64, countdown: u32 },
    /// The countdown reached zero and recording began.
    Started,
    /// A take finished.
    Saved(SavedTake),
    /// Show a recoverable warning.
    Warn(String),
    /// Show an actionable error.
    Error(String),
    /// Dismiss the error toast.
    DismissError,
    /// Dismiss the warning toast.
    DismissWarning,
    /// Dismiss the saved badge.
    DismissSaved,
    /// Dismiss the permission onboarding cards.
    DismissOnboarding,
}

/// The recorder setup panel, countdown and HUD state.
pub struct Recorder {
    /// The picker tab.
    pub tab: SourceTab,
    /// Surfaces reported by the backend.
    pub surfaces: Vec<SurfaceItem>,
    /// Devices reported by the backend.
    pub devices: Devices,
    /// Phone pairing panel data while the phone camera server runs; `None` otherwise.
    pub phone_camera: Option<PhoneCameraUi>,
    /// Selected surface id.
    pub selected_surface: Option<String>,
    /// Saved preferences, including sources and toggles.
    pub preferences: RecorderPreferences,
    /// The session phase, mirrored from `ezdit-capture`.
    pub phase: RecorderPhase,
    /// Elapsed recording seconds.
    pub elapsed: f64,
    /// Countdown seconds remaining.
    pub countdown: u32,
    /// A start is in flight.
    pub starting: bool,
    /// Thumbnails keyed by surface id.
    pub thumbnails: BTreeMap<String, SurfaceThumb>,
    /// The platform, captured once so the view is deterministic.
    pub platform: Platform,
    /// HUD presentation derived from the platform and preference.
    pub hud_mode: HudMode,
    /// Global shortcut labels.
    pub hotkeys: HotkeyMap,
    /// The open dropdown, if any.
    pub open_select: Option<&'static str>,
    /// The permission onboarding is dismissed.
    pub onboarding_dismissed: bool,
    /// The optional floating HUD is collapsed to its dot.
    pub hud_collapsed: bool,
    /// An actionable error message.
    pub error: Option<String>,
    /// A recoverable warning message.
    pub warning: Option<String>,
    /// The last saved take.
    pub saved: Option<SavedTake>,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new(RecorderPreferences::default(), Platform::current())
    }
}

impl Recorder {
    /// Builds recorder state from preferences and a platform.
    #[must_use]
    pub fn new(preferences: RecorderPreferences, platform: Platform) -> Self {
        let hud_mode = hud_mode(platform, preferences.floating_hud);
        Self {
            tab: SourceTab::Screen,
            surfaces: Vec::new(),
            devices: Devices::default(),
            phone_camera: None,
            selected_surface: None,
            preferences,
            phase: RecorderPhase::Idle,
            elapsed: 0.0,
            countdown: 0,
            starting: false,
            thumbnails: BTreeMap::new(),
            platform,
            hud_mode,
            hotkeys: HotkeyMap::default(),
            open_select: None,
            onboarding_dismissed: true,
            // Always start expanded: the floating HUD is a real overlay on every desktop, so the
            // compact dot is only the user's explicit collapse choice.
            hud_collapsed: false,
            error: None,
            warning: None,
            saved: None,
        }
    }

    /// Loads preferences from a store.
    #[must_use]
    pub fn from_store(store: &dyn PreferenceStore, platform: Platform) -> Self {
        Self::new(RecorderPreferences::load(store), platform)
    }

    /// Whether a take is preparing, counting down or recording.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            RecorderPhase::Preparing
                | RecorderPhase::Countdown
                | RecorderPhase::Recording
                | RecorderPhase::Paused
                | RecorderPhase::Stopping
        )
    }

    /// Whether the session is opening the OS picker and capture stream.
    #[must_use]
    pub fn is_preparing(&self) -> bool {
        self.phase == RecorderPhase::Preparing
    }

    /// Whether the countdown overlay is showing.
    #[must_use]
    pub fn is_counting(&self) -> bool {
        self.phase == RecorderPhase::Countdown
    }

    /// Whether the take is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.phase == RecorderPhase::Paused
    }

    /// Surfaces for the active tab.
    #[must_use]
    pub fn visible_surfaces(&self) -> Vec<&SurfaceItem> {
        self.surfaces
            .iter()
            .filter(|surface| surface.tab == self.tab)
            .collect()
    }

    /// The selected surface, when it still exists.
    #[must_use]
    pub fn surface(&self) -> Option<&SurfaceItem> {
        let id = self.selected_surface.as_deref()?;
        self.surfaces.iter().find(|surface| surface.id == id)
    }

    /// Whether the start button can begin a take.
    #[must_use]
    pub fn can_start(&self) -> bool {
        !self.starting && !self.is_active() && self.surface().is_some()
    }

    /// The countdown label: the seconds remaining, or `GO` at zero.
    #[must_use]
    pub fn countdown_label(&self) -> String {
        if self.countdown == 0 {
            "GO".to_owned()
        } else {
            self.countdown.to_string()
        }
    }

    /// The HUD state the floating window renders.
    #[must_use]
    pub fn hud(&self) -> crate::recorder::hud::HudState {
        crate::recorder::hud::HudState {
            phase: self.phase,
            elapsed: self.elapsed,
            countdown: self.countdown,
            mic: self.preferences.microphone.is_on(),
            camera: self.preferences.camera.is_on(),
            mode: self.hud_mode,
            collapsed: self.hud_collapsed,
        }
    }

    /// Whether the virtual phone (Wi-Fi / QR) camera is the current pick.
    #[must_use]
    pub fn phone_camera_selected(&self) -> bool {
        is_phone_camera_id(self.preferences.camera.device_id())
    }

    /// Status text for the phone pairing panel.
    #[must_use]
    pub fn phone_status_label(&self) -> String {
        match &self.phone_camera {
            Some(ui) => ui.status_label(),
            None if self.phone_camera_selected() => "Starting phone camera…".to_owned(),
            None => "Phone camera is off".to_owned(),
        }
    }

    /// Camera rows for the dropdown, with `Off`, the default and the virtual phone camera.
    #[must_use]
    pub fn camera_rows(&self) -> Vec<(String, String)> {
        let mut rows = source_rows(&self.devices.cameras, DeviceKind::Camera);
        if !rows.iter().any(|(id, _)| id == PHONE_CAMERA_DEVICE_ID) {
            rows.push((
                PHONE_CAMERA_DEVICE_ID.to_owned(),
                PHONE_CAMERA_LABEL.to_owned(),
            ));
        }
        rows
    }

    /// Microphone rows for the dropdown.
    #[must_use]
    pub fn microphone_rows(&self) -> Vec<(String, String)> {
        source_rows(&self.devices.microphones, DeviceKind::Microphone)
    }

    /// Loopback rows, with the shared-screen default first.
    #[must_use]
    pub fn system_audio_rows(&self) -> Vec<(String, String)> {
        let mut rows = vec![(String::new(), "From shared device".to_owned())];
        rows.extend(self.devices.system_audio.iter().cloned());
        rows
    }

    /// Options handed to `ezdit-capture`.
    #[must_use]
    pub fn recording_options(&self) -> RecordingOptions {
        RecordingOptions {
            webcam: self.preferences.camera.is_on(),
            mic: self.preferences.microphone.is_on(),
            system_audio: self.preferences.system_audio,
            telemetry: self.preferences.telemetry
                || self.preferences.keys.overlay
                || self.preferences.keys.sfx,
            prefer_surface: Some(self.tab.surface()),
            surface_id: self.selected_surface.clone(),
            frame_rate: Some(f64::from(self.preferences.frame_rate)),
            countdown_seconds: Some(f64::from(self.preferences.countdown)),
            cam_device_id: self.preferences.camera.device_id().map(str::to_owned),
            mic_device_id: self.preferences.microphone.device_id().map(str::to_owned),
            system_audio_device_id: self.preferences.system_audio_device.clone(),
            floating_panel: Some(self.hud_mode != HudMode::InApp),
            hud_capture_excluded: Some(self.hud().capture_excluded()),
            shortcuts: Some(self.preferences.hotkeys),
            ..RecordingOptions::default()
        }
    }

    /// The panel mode the session should use.
    #[must_use]
    pub fn panel_mode(&self) -> PanelMode {
        match self.hud_mode {
            HudMode::Floating | HudMode::CollapsedDot => PanelMode::Pip,
            HudMode::InApp => PanelMode::Overlay,
        }
    }

    /// Persists the current preferences.
    pub fn save(&self, store: &mut dyn PreferenceStore) {
        self.preferences.save(store);
    }

    /// Applies one message. Pure: the owner performs the I/O that `Start`, `Stop` and
    /// `RefreshSources` imply.
    pub fn apply(&mut self, msg: Msg) {
        match msg {
            Msg::SetTab(tab) => {
                self.tab = tab;
                self.open_select = None;
                let selection_matches = self.surface().is_some_and(|surface| surface.tab == tab);
                if !selection_matches {
                    self.selected_surface = self
                        .surfaces
                        .iter()
                        .find(|surface| surface.tab == tab)
                        .map(|surface| surface.id.clone());
                }
            }
            Msg::SelectSurface(id) => {
                self.selected_surface = Some(id);
                self.starting = false;
                self.error = None;
            }
            Msg::RefreshSources => self.starting = true,
            Msg::SetSurfaces(surfaces) => {
                self.starting = false;
                let selected = self
                    .selected_surface
                    .as_deref()
                    .is_some_and(|id| surfaces.iter().any(|surface| surface.id == id));
                if !selected {
                    self.selected_surface = surfaces
                        .iter()
                        .find(|surface| surface.tab == self.tab)
                        .map(|surface| surface.id.clone());
                }
                self.thumbnails
                    .retain(|id, _| surfaces.iter().any(|surface| &surface.id == id));
                self.surfaces = surfaces;
            }
            Msg::SetDevices(devices) => self.devices = devices,
            Msg::SetCamera(camera) => {
                let phone = is_phone_camera_id(camera.device_id());
                self.preferences.camera = camera;
                if !phone {
                    // Switching away hides the pairing panel; the shell stops the server.
                    self.phone_camera = None;
                }
            }
            Msg::SetPhoneCamera(ui) => self.phone_camera = ui,
            Msg::SetMicrophone(microphone) => self.preferences.microphone = microphone,
            Msg::ToggleSystemAudio(on) => {
                self.preferences.system_audio = on;
                if !on {
                    self.preferences.system_audio_device = None;
                }
            }
            Msg::SetSystemAudioDevice(device) => {
                self.preferences.system_audio_device = device.filter(|id| !id.is_empty());
            }
            Msg::ToggleTelemetry(on) => self.preferences.telemetry = on,
            Msg::ToggleAutoZoom(on) => self.preferences.auto_zoom = on,
            Msg::ToggleKeysOverlay(on) => self.preferences.keys.overlay = on,
            Msg::ToggleKeysSfx(on) => self.preferences.keys.sfx = on,
            Msg::ToggleHotkeys(on) => {
                self.preferences.hotkeys = on;
                if !on {
                    self.error = None;
                }
            }
            Msg::ToggleFloatingHud(on) => {
                self.preferences.floating_hud = on;
                self.hud_mode = hud_mode(self.platform, on);
                self.hud_collapsed = false;
            }
            Msg::SetCountdown(seconds) => {
                if COUNTDOWNS.contains(&seconds) {
                    self.preferences.countdown = seconds;
                }
            }
            Msg::SetFrameRate(fps) => {
                if FRAME_RATES.contains(&fps) {
                    self.preferences.frame_rate = fps;
                }
            }
            Msg::OpenSelect(id) => self.open_select = id,
            Msg::Start => {
                self.starting = true;
                self.error = None;
                self.warning = None;
                self.saved = None;
            }
            Msg::TogglePause => {
                self.phase = match self.phase {
                    RecorderPhase::Recording => RecorderPhase::Paused,
                    RecorderPhase::Paused => RecorderPhase::Recording,
                    other => other,
                };
            }
            Msg::Stop => self.phase = RecorderPhase::Stopping,
            Msg::Cancel => {
                self.phase = RecorderPhase::Cancelled;
                self.countdown = 0;
                self.elapsed = 0.0;
                self.starting = false;
            }
            Msg::SetPhase(phase) => {
                self.phase = phase;
                self.starting = false;
                if phase == RecorderPhase::Idle {
                    self.countdown = 0;
                    self.elapsed = 0.0;
                }
            }
            Msg::Tick { elapsed, countdown } => {
                self.elapsed = elapsed;
                self.countdown = countdown;
            }
            Msg::Started => {
                self.starting = false;
                self.phase = RecorderPhase::Recording;
                self.countdown = 0;
                self.elapsed = 0.0;
            }
            Msg::Saved(take) => {
                self.saved = Some(take);
                self.phase = RecorderPhase::Stopped;
                self.starting = false;
                self.countdown = 0;
                self.elapsed = 0.0;
            }
            Msg::Warn(message) => self.warning = Some(message),
            Msg::Error(message) => {
                self.starting = false;
                self.error = Some(message);
            }
            Msg::DismissError => self.error = None,
            Msg::DismissWarning => self.warning = None,
            Msg::DismissSaved => self.saved = None,
            Msg::DismissOnboarding => self.onboarding_dismissed = true,
        }
    }
}

fn source_rows(devices: &[(String, String)], kind: DeviceKind) -> Vec<(String, String)> {
    let mut rows = vec![
        (String::new(), "Off".to_owned()),
        (String::new(), default_label(kind).to_owned()),
    ];
    rows.extend(
        devices
            .iter()
            .filter(|(id, _)| !id.is_empty() && id != "default")
            .cloned(),
    );
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder() -> Recorder {
        let mut recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxX11);
        recorder.apply(Msg::SetSurfaces(vec![
            SurfaceItem::screen("screen:1", "Display 1", 1920, 1080),
            SurfaceItem::window("win:1", "Editor", "ezdit", 1280, 720),
        ]));
        recorder
    }

    #[test]
    fn selecting_a_tab_filters_surfaces() {
        let mut recorder = recorder();
        assert_eq!(recorder.visible_surfaces().len(), 1);
        assert_eq!(recorder.selected_surface.as_deref(), Some("screen:1"));
        recorder.apply(Msg::SetTab(SourceTab::Window));
        assert_eq!(recorder.visible_surfaces().len(), 1);
        assert_eq!(
            recorder.visible_surfaces()[0].title,
            "Editor",
            "window tab lists windows"
        );
    }

    #[test]
    fn removing_the_selected_surface_picks_another() {
        let mut recorder = recorder();
        recorder.apply(Msg::SelectSurface("win:1".to_owned()));
        recorder.apply(Msg::SetSurfaces(vec![SurfaceItem::screen(
            "screen:2",
            "Display 2",
            2560,
            1440,
        )]));
        assert_eq!(recorder.selected_surface.as_deref(), Some("screen:2"));
    }

    #[test]
    fn preferences_round_trip_through_a_store() {
        let mut store = MemoryPreferences::new();
        let preferences = RecorderPreferences {
            camera: SourceChoice::Device {
                id: "cam-1".to_owned(),
                label: "FaceTime HD".to_owned(),
            },
            keys: KeysPreferences {
                overlay: false,
                sfx: true,
            },
            countdown: 5,
            ..RecorderPreferences::default()
        };
        preferences.save(&mut store);
        assert_eq!(RecorderPreferences::load(&store), preferences);
    }

    #[test]
    fn ts_keys_preferences_are_honoured() {
        let mut store = MemoryPreferences::new();
        store.set(keys::KEYS_OVERLAY, "false".to_owned());
        store.set(keys::KEYS_SFX, "false".to_owned());
        let preferences = RecorderPreferences::load(&store);
        assert!(!preferences.keys.overlay);
        assert!(!preferences.keys.sfx);
    }

    #[test]
    fn options_carry_sources_and_toggles() {
        let mut recorder = recorder();
        recorder.apply(Msg::SetCamera(SourceChoice::Device {
            id: "cam-1".to_owned(),
            label: "Studio".to_owned(),
        }));
        recorder.apply(Msg::SetMicrophone(SourceChoice::Off));
        recorder.apply(Msg::ToggleKeysSfx(false));
        recorder.preferences.keys.overlay = false;
        recorder.preferences.telemetry = false;
        let options = recorder.recording_options();
        assert!(options.webcam);
        assert!(!options.mic);
        assert_eq!(options.cam_device_id.as_deref(), Some("cam-1"));
        assert!(
            !options.telemetry,
            "keys off and telemetry off drops capture"
        );
        assert_eq!(options.surface_id.as_deref(), Some("screen:1"));
    }

    #[test]
    fn linux_hud_starts_expanded_as_a_floating_overlay() {
        let recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxWayland);
        assert_eq!(recorder.hud_mode, HudMode::CollapsedDot);
        assert!(!recorder.platform.excludes_hud_from_capture());
        assert!(!recorder.hud().collapsed);
        assert!(!recorder.hud().is_dot());
    }

    #[test]
    fn windows_hud_floats_and_is_capture_excluded() {
        let recorder = Recorder::new(RecorderPreferences::default(), Platform::Windows);
        assert_eq!(recorder.hud_mode, HudMode::Floating);
        assert!(recorder.platform.excludes_hud_from_capture());
        assert_eq!(
            recorder.recording_options().hud_capture_excluded,
            Some(true)
        );
    }

    #[test]
    fn linux_recording_options_mark_hud_not_capture_excluded() {
        let recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxWayland);
        assert_eq!(
            recorder.recording_options().hud_capture_excluded,
            Some(false)
        );
        assert_eq!(recorder.recording_options().floating_panel, Some(true));
    }

    #[test]
    fn disabling_the_float_keeps_the_hud_in_app() {
        let mut recorder = Recorder::new(RecorderPreferences::default(), Platform::MacOs);
        recorder.apply(Msg::ToggleFloatingHud(false));
        assert_eq!(recorder.hud_mode, HudMode::InApp);
        assert_eq!(recorder.panel_mode(), PanelMode::Overlay);
    }

    #[test]
    fn pause_toggles_the_local_phase() {
        let mut recorder = recorder();
        recorder.apply(Msg::SetPhase(RecorderPhase::Recording));
        recorder.apply(Msg::TogglePause);
        assert!(recorder.is_paused());
        recorder.apply(Msg::TogglePause);
        assert!(!recorder.is_paused());
    }

    #[test]
    fn countdown_only_accepts_offered_values() {
        let mut recorder = recorder();
        recorder.apply(Msg::SetCountdown(4));
        assert_eq!(recorder.preferences.countdown, 3);
        recorder.apply(Msg::SetCountdown(5));
        assert_eq!(recorder.preferences.countdown, 5);
    }

    #[test]
    fn frame_rate_only_accepts_offered_values() {
        let mut recorder = recorder();
        recorder.apply(Msg::SetFrameRate(45));
        assert_eq!(recorder.preferences.frame_rate, 60);
        recorder.apply(Msg::SetFrameRate(30));
        assert_eq!(recorder.preferences.frame_rate, 30);
        assert_eq!(recorder.recording_options().frame_rate, Some(30.0));
    }

    #[test]
    fn start_requires_a_surface() {
        let mut recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxX11);
        assert!(!recorder.can_start());
        recorder.apply(Msg::SetSurfaces(vec![SurfaceItem::screen(
            "screen:1",
            "Display 1",
            1920,
            1080,
        )]));
        assert!(recorder.can_start());
    }

    #[test]
    fn camera_rows_end_with_the_virtual_phone_camera() {
        let mut recorder = recorder();
        recorder.apply(Msg::SetDevices(Devices {
            cameras: vec![("cam-1".to_owned(), "Studio Camera".to_owned())],
            microphones: Vec::new(),
            system_audio: Vec::new(),
        }));
        let rows = recorder.camera_rows();
        assert_eq!(
            rows.last().map(|(id, label)| (id.as_str(), label.as_str())),
            Some(("phone-lan", "Phone (Wi-Fi / QR)"))
        );
        assert!(!recorder.phone_camera_selected());
        recorder.apply(Msg::SetCamera(SourceChoice::Device {
            id: PHONE_CAMERA_DEVICE_ID.to_owned(),
            label: PHONE_CAMERA_LABEL.to_owned(),
        }));
        assert!(recorder.phone_camera_selected());
        assert_eq!(recorder.phone_status_label(), "Starting phone camera…");
        assert_eq!(
            recorder.recording_options().cam_device_id.as_deref(),
            Some("phone-lan")
        );
        assert!(recorder.recording_options().webcam);
    }

    #[test]
    fn phone_panel_data_clears_when_switching_away() {
        let mut recorder = recorder();
        recorder.apply(Msg::SetCamera(SourceChoice::Device {
            id: PHONE_CAMERA_DEVICE_ID.to_owned(),
            label: PHONE_CAMERA_LABEL.to_owned(),
        }));
        recorder.apply(Msg::SetPhoneCamera(Some(PhoneCameraUi::new(
            "https://192.168.1.2:47471/camera?t=tok".to_owned(),
            PhoneCameraStatus {
                running: true,
                ..PhoneCameraStatus::default()
            },
        ))));
        assert_eq!(recorder.phone_status_label(), "Waiting for phone…");
        assert!(recorder.phone_camera.is_some());
        recorder.apply(Msg::SetCamera(SourceChoice::Off));
        assert!(recorder.phone_camera.is_none());
    }

    #[test]
    fn qr_grid_is_square_with_dark_modules() {
        let url = "https://192.168.1.2:47471/camera?t=0123456789abcdef0123456789abcdef";
        let grid = qr_modules(url);
        assert!(!grid.is_empty());
        assert!(grid.iter().all(|row| row.len() == grid.len()));
        assert!(grid.iter().flatten().any(|dark| *dark));
        assert!(grid.iter().flatten().any(|dark| !*dark));
    }

    #[test]
    fn bytes_are_formatted_like_the_pwa() {
        assert_eq!(format_bytes(0), "0 MB");
        assert_eq!(format_bytes(1024 * 1024 / 20), "<0.1 MB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(500 * 1024 * 1024), "500 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.0 GB");
    }
}
