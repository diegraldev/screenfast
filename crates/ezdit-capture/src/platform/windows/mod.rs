//! Windows capture backend: Windows Graphics Capture, WASAPI loopback and nokhwa webcam.
//!
//! This module is compiled only on Windows. It implements the portable [`CaptureBackend`] seam so
//! the shared recording session (T2.5C) runs unchanged on every OS:
//!
//! - monitors and top-level windows are captured with Windows Graphics Capture (WGC) at the
//!   requested rate, with the system cursor disabled because the editor renders its own;
//! - desktop audio comes from a WASAPI shared-mode **loopback** stream on the default render
//!   endpoint;
//! - the webcam uses nokhwa, which keeps the device plumbing identical on macOS and Windows;
//! - [`exclude_window_from_capture`] marks the recorder HUD with
//!   `WDA_EXCLUDEFROMCAPTURE` so it never appears in the recording.
//!
//! Frames are timestamped on the same monotonic origin as the session clock: both are created per
//! take, so `t = 0` is the moment the backend is constructed. The WGC and WASAPI timestamps are
//! QPC-based and are converted against the QPC reading taken at construction.

#![allow(unsafe_code)]

mod hud;
mod protocol;
mod surfaces;
mod wasapi;
mod webcam;
mod wgc;

use crate::{
    AudioSink, CaptureBackend, CaptureError, CaptureRequest, CaptureSurfaceInfo, FrameSink,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Graphics::Capture::GraphicsCaptureItem;

pub use hud::exclude_window_from_capture;
use protocol::parse_surface_id;

/// A frame sink shared by the screen and webcam workers.
pub(crate) type SharedSink = Arc<std::sync::Mutex<FrameSink>>;

/// Delivers one frame without letting a poisoned lock stop capture.
pub(crate) fn deliver(sink: &SharedSink, frame: crate::CapturedFrame) {
    if let Ok(mut sink) = sink.lock() {
        sink(frame);
    }
}

/// Screen, system-audio and webcam capture on Windows.
///
/// Create one backend per take, next to the [`crate::RecordingSession`], so frame timestamps and
/// the session clock share the same origin.
pub struct WindowsCaptureBackend {
    origin_qpc: f64,
    video_stop: Arc<AtomicBool>,
    audio_stop: Arc<AtomicBool>,
    video: Option<JoinHandle<()>>,
    webcam: Option<JoinHandle<()>>,
    audio: Option<JoinHandle<()>>,
    /// Item chosen in the system picker by [`CaptureBackend::prepare`].
    ///
    /// `GraphicsCaptureItem` is agile (safe across apartments), so the STA
    /// picker thread can hand it to the backend and the MTA capture thread
    /// can consume it in `start`. Cleared at the start of every `prepare`
    /// so recording a second time always shows the picker dialog fresh.
    picked_item: Option<GraphicsCaptureItem>,
}

impl WindowsCaptureBackend {
    /// Creates an idle backend and pins the capture clock origin.
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin_qpc: qpc_seconds().unwrap_or(0.0),
            video_stop: Arc::new(AtomicBool::new(false)),
            audio_stop: Arc::new(AtomicBool::new(false)),
            video: None,
            webcam: None,
            audio: None,
            picked_item: None,
        }
    }

    fn stop_video(&mut self) {
        self.video_stop.store(true, Ordering::SeqCst);
        for handle in [self.video.take(), self.webcam.take()]
            .into_iter()
            .flatten()
        {
            let _ = handle.join();
        }
    }

    fn stop_audio(&mut self) {
        self.audio_stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.audio.take() {
            let _ = handle.join();
        }
    }
}

impl Default for WindowsCaptureBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for WindowsCaptureBackend {
    fn surfaces(&self) -> Result<Vec<CaptureSurfaceInfo>, CaptureError> {
        // One automatic source, like the Linux portal: the native
        // GraphicsCapturePicker dialog decides window vs whole screen.
        Ok(vec![surfaces::picker_surface()])
    }

    fn prepare(&mut self, request: &CaptureRequest) -> Result<(), CaptureError> {
        // Never reuse a previous take's pick: dropping it here means every
        // recording shows the system picker dialog fresh.
        self.picked_item = None;
        if !protocol::wants_system_picker(request.surface_id.as_deref()) {
            return Ok(());
        }
        let item = wgc::pick_item_blocking()?;
        tracing::info!("Windows capture picker selected a screen or window");
        self.picked_item = Some(item);
        Ok(())
    }

    fn start(&mut self, request: &CaptureRequest, sink: FrameSink) -> Result<(), CaptureError> {
        self.stop_video();
        self.video_stop = Arc::new(AtomicBool::new(false));
        let source = if let Some(item) = self.picked_item.take() {
            wgc::CaptureSource::Item(item)
        } else if protocol::wants_system_picker(request.surface_id.as_deref()) {
            // `start` without a prior `prepare`: ask now, so direct callers
            // still get the system dialog instead of a silent primary display.
            wgc::CaptureSource::Item(wgc::pick_item_blocking()?)
        } else {
            wgc::CaptureSource::Target(parse_surface_id(request.surface_id.as_deref())?)
        };
        let stop = Arc::clone(&self.video_stop);
        let origin = self.origin_qpc;
        let frame_rate = request.frame_rate;

        let (ready_tx, ready_rx) = channel();
        let sink: SharedSink = Arc::new(std::sync::Mutex::new(sink));
        let screen_sink = Arc::clone(&sink);
        let video = std::thread::Builder::new()
            .name("ezdit-wgc".to_owned())
            .spawn(move || wgc::run(source, frame_rate, origin, screen_sink, stop, ready_tx))
            .map_err(|error| CaptureError::Start {
                message: format!("the screen capture worker could not start: {error}"),
            })?;
        if let Err(error) = wait_ready(ready_rx, "screen capture") {
            self.video_stop.store(true, Ordering::SeqCst);
            let _ = video.join();
            return Err(error);
        }
        self.video = Some(video);

        if request.include_webcam {
            let stop = Arc::clone(&self.video_stop);
            let origin = self.origin_qpc;
            let camera_sink = Arc::clone(&sink);
            let (ready_tx, ready_rx) = channel();
            match std::thread::Builder::new()
                .name("ezdit-webcam".to_owned())
                .spawn(move || webcam::run(frame_rate, origin, camera_sink, stop, ready_tx))
            {
                Ok(handle) => {
                    if let Err(error) = wait_ready(ready_rx, "webcam") {
                        // The screen keeps recording; the user just loses the webcam source.
                        tracing::warn!(%error, "webcam capture did not start");
                        let _ = handle.join();
                    } else {
                        self.webcam = Some(handle);
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "webcam worker could not start");
                }
            }
        }
        Ok(())
    }

    fn start_audio(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
        self.stop_audio();
        self.audio_stop = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&self.audio_stop);
        let origin = self.origin_qpc;
        let (ready_tx, ready_rx) = channel();
        let handle = std::thread::Builder::new()
            .name("ezdit-wasapi".to_owned())
            .spawn(move || wasapi::run(sink, stop, origin, ready_tx))
            .map_err(|error| CaptureError::Start {
                message: format!("the system audio worker could not start: {error}"),
            })?;
        if let Err(error) = wait_ready(ready_rx, "system audio") {
            self.audio_stop.store(true, Ordering::SeqCst);
            let _ = handle.join();
            return Err(error);
        }
        self.audio = Some(handle);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CaptureError> {
        self.stop_video();
        self.stop_audio();
        self.picked_item = None;
        Ok(())
    }
}

fn wait_ready(ready: Receiver<Result<(), CaptureError>>, what: &str) -> Result<(), CaptureError> {
    match ready.recv_timeout(Duration::from_secs(10)) {
        Ok(result) => result,
        Err(_) => Err(CaptureError::Start {
            message: format!(
                "{what} did not start in time. Close other capture apps and try again."
            ),
        }),
    }
}

/// Reads the Windows performance counter in seconds.
pub(crate) fn qpc_seconds() -> Option<f64> {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let mut counter = 0_i64;
    let mut frequency = 0_i64;
    // SAFETY: both out-parameters are valid stack slots.
    unsafe {
        QueryPerformanceCounter(&mut counter).ok()?;
        QueryPerformanceFrequency(&mut frequency).ok()?;
    }
    if frequency <= 0 {
        return None;
    }
    Some(counter as f64 / frequency as f64)
}

/// Parses a picker id into the monitor or window it names.
///
/// Kept public for the recorder UI so it can show the right surface kind before starting.
#[must_use]
pub fn target_kind(surface_id: Option<&str>) -> crate::CaptureSurface {
    protocol::surface_kind(surface_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_kind_matches_the_picker_prefix() {
        assert_eq!(
            target_kind(Some("display:0")),
            crate::CaptureSurface::Monitor
        );
        assert_eq!(
            target_kind(Some("window:1a2b")),
            crate::CaptureSurface::Window
        );
        assert_eq!(
            target_kind(Some("nonsense")),
            crate::CaptureSurface::Unknown
        );
    }

    #[test]
    fn qpc_is_monotonic() {
        let first = qpc_seconds().expect("QPC is available on Windows");
        let second = qpc_seconds().expect("QPC is available on Windows");
        assert!(second >= first);
        assert!(first > 0.0);
    }
}
