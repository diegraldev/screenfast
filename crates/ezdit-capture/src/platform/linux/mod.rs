//! Linux capture backend.
//!
//! This module is compiled as `ezdit_capture::platform::linux` on Linux only. It implements
//! [`CaptureBackend`](crate::CaptureBackend) with the stack the S2-L spike validated:
//!
//! - **Screen / window picker and frames** — `xdg-desktop-portal` ScreenCast, negotiated with
//!   [`CursorMetadataMode::Metadata`] so the pointer stays out of the pixels. Both CPU-mapped and
//!   DMA-BUF frames are converted to RGBA (linear modifiers only; tiled GPU buffers are skipped
//!   with a log rather than turned into garbage).
//! - **Cursor telemetry** — `SPA_META_Cursor` samples are normalized to the captured surface and
//!   kept in a [`CursorTelemetry`] handle. Compositors that advertise metadata but never send it
//!   (niri today) are reported through [`CursorTelemetry::needs_vision_fallback`]; while no SPA
//!   sample arrives the capture thread runs cursor vision on the frames into the same handle.
//! - **System audio** — the default sink's monitor read directly through `parec`/`pw-record`,
//!   which follow PipeWire and PulseAudio's `@DEFAULT_MONITOR@` on every sink (Bluetooth, HDMI,
//!   USB). cpal remains a last-resort loopback fallback.
//! - **Webcam** — nokhwa over V4L2, RGBA frames tagged [`AssetKind::Webcam`](crate::AssetKind::Webcam).
//!
//! There is no X11-specific capture path: the portal works on X11 desktops too and keeps one code
//! path for picker, HUD exclusion and permissions.

mod backend;
mod cursor;
mod dmabuf;
mod pipewire_capture;
mod pixel;
mod portal;
mod system_audio;
mod webcam;

pub use backend::LinuxCaptureBackend;
pub use cursor::{CursorMetadataMode, CursorSample, CursorTelemetry};
