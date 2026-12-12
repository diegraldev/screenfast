//! Recording setup, countdown, floating HUD and permission onboarding.
//!
//! The card is presentational and stateful but never touches capture: [`state::Recorder`] mirrors
//! `ezdit-capture`'s [`RecorderPhase`](ezdit_capture::RecorderPhase) and produces
//! [`RecordingOptions`](ezdit_capture::RecordingOptions), the shell starts the session and feeds
//! [`Msg::Tick`] / [`Msg::Saved`] back. That split lets the headless tree tests drive every state
//! the session reports, and keeps platform permission code in the shell.
//!
//! Layout of the card:
//!
//! - [`pickers`] — the single automatic share-screen panel, device dropdowns, toggles, the
//!   anchored settings popover and the setup card.
//! - [`countdown`] — the spring pre-roll overlay and the in-header recording strip.
//! - [`sfx`] — the soft countdown tick / record-start chime cues.
//! - [`hud`] — the always-on-top HUD window (Windows/macOS capture-excluded, Linux dot) and its
//!   window options.
//! - [`hotkeys`] — global shortcut labels plus OS registration.
//! - [`onboarding`] — permission cards with the exact platform fix for each.
//! - [`state`] — plain data, preferences and transitions.

#![allow(dead_code, unused_imports)]

pub mod countdown;
pub mod encode;
pub mod glyphs;
pub mod hotkeys;
pub mod hud;
pub mod onboarding;
pub mod pickers;
pub mod session_worker;
pub mod sfx;
pub mod state;

pub use hotkeys::{HotkeyAction, HotkeyError, HotkeyMap, NativeHotkeys, Shortcut};
pub use hud::{HudMsg, HudState};
pub use onboarding::{Onboarding, Permission, PermissionState};
pub use state::{
    DeviceKind, Devices, HudMode, KeysPreferences, MemoryPreferences, Msg, PhoneCameraUi, Platform,
    PreferenceStore, Recorder, RecorderPreferences, SavedTake, SourceChoice, SurfaceItem,
    SurfaceThumb, qr_modules,
};
