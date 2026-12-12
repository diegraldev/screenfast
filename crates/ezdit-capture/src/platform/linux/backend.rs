//! The Linux [`CaptureBackend`]: portal ScreenCast, PipeWire video, system audio and webcam.
//!
//! Screen capture goes through `xdg-desktop-portal` because Wayland has no other way to see
//! monitors or windows; the portal's own dialog is the picker. System audio reads the default
//! sink's monitor through `parec`/`pw-record`, so PipeWire and PulseAudio follow the active
//! output (Bluetooth, HDMI, USB) automatically. The webcam runs through nokhwa.
//!
//! # Clock
//!
//! Frames are timestamped with the [`Clock`] the backend was built with. Pass the same clock the
//! recording session uses (`LinuxCaptureBackend::with_clock`) so timeline mapping lines up; the
//! default is a fresh [`SystemClock`], which is only safe when the backend is constructed next to
//! the session.

use crate::platform::linux::cursor::{CursorTelemetry, load_system_cursor_bank};
use crate::platform::linux::pipewire_capture::{CaptureControl, CaptureOptions};
use crate::platform::linux::portal::PortalSource;
use crate::platform::linux::system_audio::SystemAudioCapture;
use crate::platform::linux::webcam::WebcamCapture;
use crate::{
    AssetKind, AudioCapture, AudioSink, CaptureBackend, CaptureError, CaptureRequest,
    CaptureSurface, CaptureSurfaceInfo, Clock, FrameSink, SystemClock,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

/// Screen, system audio and webcam capture on Linux.
pub struct LinuxCaptureBackend {
    clock: Arc<dyn Clock>,
    cursor: CursorTelemetry,
    webcam_device: Option<String>,
    /// Erase the burned-in native cursor from embedded-mode frames (the editor draws its
    /// own styled cursor from telemetry, so keeping the native one doubles it — on niri,
    /// where embedded is the only accurate mode, this is the only way to avoid the double).
    erase_native_cursor: bool,
    /// Deduplicated Xcursor template bank for the active theme, loaded lazily on
    /// first prepare (all shapes, for native-cursor detection/erasure).
    cursor_bank: Option<Arc<ezdit_telemetry::TemplateBank>>,
    screen: Option<CaptureControl>,
    /// Shared slot the prepared screen thread forwards frames through.
    ///
    /// It stays empty (frames dropped) during `Preparing` and the countdown, then receives the
    /// session's real sink when recording starts.
    screen_sink: Option<Arc<Mutex<FrameSink>>>,
    audio: Option<SystemAudioCapture>,
    /// Loopback input requested for the current take; `None` means auto-select.
    system_audio_device: Option<String>,
    webcam: WebcamCapture,
}

impl LinuxCaptureBackend {
    /// Creates a backend that timestamps frames with a fresh system clock.
    ///
    /// Prefer [`with_clock`](Self::with_clock) with the recording session's clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock::new()))
    }

    /// Creates a backend that stamps frames with `clock`.
    #[must_use]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            cursor: CursorTelemetry::new(),
            webcam_device: None,
            erase_native_cursor: true,
            cursor_bank: None,
            screen: None,
            screen_sink: None,
            audio: None,
            system_audio_device: None,
            webcam: WebcamCapture::default(),
        }
    }

    /// Chooses the camera id used when the take asks for the webcam.
    #[must_use]
    pub fn with_webcam_device(mut self, device_id: Option<String>) -> Self {
        self.webcam_device = device_id;
        self
    }

    /// Enables or disables erasing the native OS cursor from embedded-mode capture (on by
    /// default, matching the editor's styled cursor being enabled by default).
    #[must_use]
    pub fn with_erase_native_cursor(mut self, erase: bool) -> Self {
        self.erase_native_cursor = erase;
        self
    }

    /// Chooses a loopback input, or `None` to auto-select the default sink's monitor.
    #[must_use]
    pub fn with_system_audio_device(mut self, device_id: Option<String>) -> Self {
        self.system_audio_device = device_id.filter(|id| !id.trim().is_empty());
        self
    }

    /// Returns the cursor samples collected by the screen stream.
    ///
    /// Keep a handle before boxing the backend: the session owns the trait object and the recorder
    /// worker reads the samples after `stop` to re-anchor the input telemetry. Cursor vision
    /// already ran on the capture thread if no SPA samples ever arrived.
    #[must_use]
    pub fn cursor_telemetry(&self) -> CursorTelemetry {
        self.cursor.clone()
    }
}

impl Default for LinuxCaptureBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for LinuxCaptureBackend {
    fn surfaces(&self) -> Result<Vec<CaptureSurfaceInfo>, CaptureError> {
        // One automatic source: the portal owns the real choice, so the recorder UI never asks
        // "monitor or window?" up front. Starting a take opens the system screen-sharing dialog,
        // which lets the user pick either, every time.
        Ok(vec![CaptureSurfaceInfo {
            id: "portal:any".to_owned(),
            name: "Share a screen or window (system picker)".to_owned(),
            kind: CaptureSurface::Monitor,
            width: 0,
            height: 0,
        }])
    }

    fn prepare(&mut self, request: &CaptureRequest) -> Result<(), CaptureError> {
        // Never reuse a previous take's stream: stopping it joins the PipeWire thread, which
        // closes the portal session, so the next take asks the portal for a fresh stream and the
        // system dialog shows again. Silently keeping the old stream (the previous behaviour)
        // skipped `portal::open` entirely on a second recording.
        if let Some(mut previous) = self.screen.take() {
            info!("closing the previous screen capture stream before preparing a new take");
            previous.stop();
        }
        self.screen_sink = None;
        self.cursor.reset();
        self.system_audio_device = request
            .system_audio_device_id
            .clone()
            .filter(|id| !id.trim().is_empty());
        // Frames that arrive during the picker/countdown are discarded; `start` swaps in the
        // session sink once recording actually begins.
        let shared: Arc<Mutex<FrameSink>> = Arc::new(Mutex::new(Box::new(|_| {})));
        if self.erase_native_cursor && self.cursor_bank.is_none() {
            self.cursor_bank = load_system_cursor_bank();
        }
        let options = CaptureOptions {
            source: portal_source(request.surface_id.as_deref()),
            frame_rate: request.frame_rate.clamp(1.0, 120.0),
            clock: Arc::clone(&self.clock),
            cursor: self.cursor.clone(),
            erase_native_cursor: self.erase_native_cursor,
            cursor_bank: self.cursor_bank.clone(),
        };
        let control = CaptureControl::spawn(options, shared_sink(&shared))?;
        self.screen = Some(control);
        self.screen_sink = Some(shared);
        info!("screen picker accepted; capture stream ready");
        Ok(())
    }

    fn start(&mut self, request: &CaptureRequest, sink: FrameSink) -> Result<(), CaptureError> {
        if self.screen.is_none() {
            self.prepare(request)?;
        }
        let Some(shared) = self.screen_sink.as_ref().cloned() else {
            return Err(CaptureError::State {
                message: "the screen capture stream was not prepared for this take.".to_owned(),
            });
        };
        // Countdown frames were dropped; restart the cursor and frame origin at GO so
        // telemetry timestamps line up with the first recorded frame. With a webcam in the
        // take, GO is its first frame instead: the session's start gate opens at the slowest
        // source's first frame, and the cursor origin must sit at that same instant or the
        // vision/SPA samples land a warm-up's worth of seconds late against the media.
        let begin_on_webcam = request.include_webcam;
        let sink = if begin_on_webcam {
            match self.screen.as_ref().map(|control| control.begin_sender()) {
                Some(begin_tx) => {
                    let fired = Arc::new(AtomicBool::new(false));
                    let mut inner = sink;
                    let wrapped: FrameSink = Box::new(move |frame| {
                        if frame.kind == AssetKind::Webcam && !fired.swap(true, Ordering::SeqCst) {
                            let _ = begin_tx.send(());
                        }
                        inner(frame);
                    });
                    wrapped
                }
                None => sink,
            }
        } else {
            sink
        };
        match shared.lock() {
            Ok(mut slot) => *slot = sink,
            Err(_) => {
                return Err(CaptureError::State {
                    message: "the screen capture stream is unavailable.".to_owned(),
                });
            }
        }
        if !begin_on_webcam && let Some(control) = self.screen.as_ref() {
            control.begin_recording();
        }
        info!("screen capture started");

        if request.include_webcam {
            match self.webcam.start(
                self.webcam_device.clone(),
                request.frame_rate,
                Arc::clone(&self.clock),
                Arc::clone(&shared),
            ) {
                Ok(()) => info!("webcam capture started"),
                Err(error) => {
                    warn!(%error, "webcam capture could not start; recording the screen only");
                    // No webcam frame will ever fire the deferred origin reset.
                    if let Some(control) = self.screen.as_ref() {
                        control.begin_recording();
                    }
                }
            }
        }
        Ok(())
    }

    fn start_audio(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
        if self.audio.is_some() {
            return Ok(());
        }
        let mut capture =
            SystemAudioCapture::open(self.system_audio_device.as_deref(), Arc::clone(&self.clock))?;
        capture.start(sink)?;
        self.audio = Some(capture);
        info!("system audio capture started");
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CaptureError> {
        self.webcam.stop();
        let audio = match self.audio.take() {
            Some(mut audio) => audio.stop(),
            None => Ok(()),
        };
        self.screen_sink = None;
        if let Some(mut screen) = self.screen.take() {
            screen.stop();
        }
        audio
    }
}

/// Builds a `FrameSink` that forwards into a sink shared with the webcam thread.
fn shared_sink(shared: &Arc<Mutex<FrameSink>>) -> FrameSink {
    let shared = Arc::clone(shared);
    Box::new(move |frame| {
        if let Ok(mut sink) = shared.lock() {
            sink(frame);
        }
    })
}

/// Maps a saved surface id onto the portal source for this take.
///
/// The recorder UI offers a single automatic source (`portal:any`), so the system dialog always
/// decides. The legacy monitor/window ids are still honoured for ids saved by older builds, but
/// nothing new produces them.
fn portal_source(surface_id: Option<&str>) -> PortalSource {
    match surface_id.map(str::trim) {
        Some("portal:window") => PortalSource::Window,
        Some("portal:monitor") => PortalSource::Monitor,
        _ => PortalSource::Any,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_surface_ids_choose_the_portal_source() {
        assert_eq!(portal_source(Some("portal:any")), PortalSource::Any);
        assert_eq!(portal_source(Some("portal:monitor")), PortalSource::Monitor);
        assert_eq!(portal_source(Some("portal:window")), PortalSource::Window);
        assert_eq!(portal_source(Some("legacy-monitor-id")), PortalSource::Any);
        assert_eq!(portal_source(None), PortalSource::Any);
    }

    #[test]
    fn surfaces_offer_one_automatic_source() {
        let backend = LinuxCaptureBackend::new();
        let surfaces = backend.surfaces().expect("surfaces are static");
        assert_eq!(surfaces.len(), 1, "the system dialog is the only picker");
        assert_eq!(surfaces[0].id, "portal:any");
        assert_eq!(portal_source(Some(&surfaces[0].id)), PortalSource::Any);
    }
}
