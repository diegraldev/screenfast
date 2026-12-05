//! The Linux [`CaptureBackend`]: portal ScreenCast, PipeWire video, system audio and webcam.
//!
//! Screen capture goes through `xdg-desktop-portal` because Wayland has no other way to see
//! monitors or windows; the portal's own dialog is the picker. Audio reuses the shared cpal
//! microphone path with the default sink's `.monitor` source, which is what PulseAudio and
//! PipeWire expose as "system audio". The webcam runs through nokhwa.
//!
//! # Clock
//!
//! Frames are timestamped with the [`Clock`] the backend was built with. Pass the same clock the
//! recording session uses (`LinuxCaptureBackend::with_clock`) so timeline mapping lines up; the
//! default is a fresh [`SystemClock`], which is only safe when the backend is constructed next to
//! the session.

use crate::devices::{CpalMicCapture, preferred_system_audio};
use crate::platform::linux::cursor::CursorTelemetry;
use crate::platform::linux::pipewire_capture::{CaptureControl, CaptureOptions};
use crate::platform::linux::portal::PortalSource;
use crate::platform::linux::webcam::WebcamCapture;
use crate::{
    AudioCapture, AudioSink, CaptureBackend, CaptureError, CaptureRequest, CaptureSurface,
    CaptureSurfaceInfo, Clock, FrameSink, SystemClock, list_devices,
};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

/// Screen, system audio and webcam capture on Linux.
pub struct LinuxCaptureBackend {
    clock: Arc<dyn Clock>,
    cursor: CursorTelemetry,
    webcam_device: Option<String>,
    screen: Option<CaptureControl>,
    /// Shared slot the prepared screen thread forwards frames through.
    ///
    /// It stays empty (frames dropped) during `Preparing` and the countdown, then receives the
    /// session's real sink when recording starts.
    screen_sink: Option<Arc<Mutex<FrameSink>>>,
    audio: Option<CpalMicCapture>,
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

    /// Chooses a loopback input, or `None` to auto-select the default sink's monitor.
    #[must_use]
    pub fn with_system_audio_device(mut self, device_id: Option<String>) -> Self {
        self.system_audio_device = device_id.filter(|id| !id.trim().is_empty());
        self
    }

    /// Returns the cursor samples collected by the screen stream.
    ///
    /// Keep a handle before boxing the backend: the session owns the trait object and the recorder
    /// UI reads the samples after `stop` to build input telemetry. When
    /// [`CursorTelemetry::needs_vision_fallback`] is `true`, run cursor vision on the pixels.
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
        // The portal owns the real list, but it only returns it *after* the user picks. Offering
        // the two source kinds here lets the recorder UI ask "monitor or window?" before the
        // system dialog opens.
        Ok(vec![
            CaptureSurfaceInfo {
                id: "portal:monitor".to_owned(),
                name: "Pick a monitor in the system screen picker".to_owned(),
                kind: CaptureSurface::Monitor,
                width: 0,
                height: 0,
            },
            CaptureSurfaceInfo {
                id: "portal:window".to_owned(),
                name: "Pick a window in the system screen picker".to_owned(),
                kind: CaptureSurface::Window,
                width: 0,
                height: 0,
            },
        ])
    }

    fn prepare(&mut self, request: &CaptureRequest) -> Result<(), CaptureError> {
        if self.screen.is_some() {
            return Ok(());
        }
        self.cursor.reset();
        self.system_audio_device = request
            .system_audio_device_id
            .clone()
            .filter(|id| !id.trim().is_empty());
        // Frames that arrive during the picker/countdown are discarded; `start` swaps in the
        // session sink once recording actually begins.
        let shared: Arc<Mutex<FrameSink>> = Arc::new(Mutex::new(Box::new(|_| {})));
        let options = CaptureOptions {
            source: portal_source(request.surface_id.as_deref()),
            frame_rate: request.frame_rate.clamp(1.0, 120.0),
            clock: Arc::clone(&self.clock),
            cursor: self.cursor.clone(),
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
        match shared.lock() {
            Ok(mut slot) => *slot = sink,
            Err(_) => {
                return Err(CaptureError::State {
                    message: "the screen capture stream is unavailable.".to_owned(),
                });
            }
        }
        // Countdown frames were dropped; restart the cursor and frame origin at GO so telemetry
        // timestamps line up with the first recorded frame.
        if let Some(control) = self.screen.as_ref() {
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
                }
            }
        }
        Ok(())
    }

    fn start_audio(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
        if self.audio.is_some() {
            return Ok(());
        }
        let mut capture = system_audio_capture(self.system_audio_device.as_deref())?;
        capture.start(sink)?;
        self.audio = Some(capture);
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

/// Maps a saved surface id onto the portal source the user asked for.
fn portal_source(surface_id: Option<&str>) -> PortalSource {
    match surface_id.map(str::trim) {
        Some("portal:window") => PortalSource::Window,
        Some("portal:monitor") => PortalSource::Monitor,
        _ => PortalSource::Any,
    }
}

/// Builds a cpal capture for the default sink's monitor source.
///
/// PipeWire and PulseAudio both expose desktop audio as the monitor of the current sink. The
/// catalog usually lists it, so this only falls back to the explicit request when the user picked
/// another loopback. If no monitor is present the take keeps recording video and the session
/// surfaces one actionable warning instead of failing.
fn system_audio_capture(requested: Option<&str>) -> Result<CpalMicCapture, CaptureError> {
    let catalog = list_devices();
    let default_sink = default_sink_name();
    let Some(monitor) = preferred_system_audio(&catalog, requested, default_sink.as_deref()) else {
        return Err(CaptureError::Start {
            message: "no system-audio monitor was found; create one with \
                      `pactl load-module module-remap-source master=\"$(pactl get-default-sink).monitor\" \
                      source_name=ezdit_system`, then pick it under System audio source."
                .to_owned(),
        });
    };
    debug!(
        device = %monitor.id,
        label = %monitor.label,
        "system audio monitor selected"
    );
    Ok(CpalMicCapture::new(Some(monitor.id)))
}

/// The current PulseAudio/PipeWire default sink name, when `pactl` is available.
fn default_sink_name() -> Option<String> {
    let output = Command::new("pactl")
        .args(["get-default-sink"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_surface_ids_choose_the_portal_source() {
        assert_eq!(portal_source(Some("portal:monitor")), PortalSource::Monitor);
        assert_eq!(portal_source(Some("portal:window")), PortalSource::Window);
        assert_eq!(portal_source(Some("legacy-monitor-id")), PortalSource::Any);
        assert_eq!(portal_source(None), PortalSource::Any);
    }

    #[test]
    fn surfaces_offer_monitor_and_window_choices() {
        let backend = LinuxCaptureBackend::new();
        let surfaces = backend.surfaces().expect("surfaces are static");
        assert_eq!(surfaces.len(), 2);
        assert_eq!(surfaces[0].kind, CaptureSurface::Monitor);
        assert_eq!(surfaces[1].kind, CaptureSurface::Window);
    }
}
