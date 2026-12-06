//! The recording session on its own thread.
//!
//! [`run`] owns the platform `CaptureBackend` and the `RecordingSession`:
//! the UI sends [`RecorderCommand`]s, this thread drives countdown ticks
//! every 100 ms while a take is active, and reports
//! [`RecorderEvent::Snapshot`]s plus the finished take back. Nothing here
//! touches Rune state, and dropping the command sender cancels any live
//! take so hooks and encoders never outlive the app.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use ezdit_capture::{
    CaptureBackend, CaptureError, CaptureSurface, Clock, CpalMicCapture, InputTelemetryProvider,
    RecorderPhase, RecordingOptions, RecordingResult, RecordingSession, RecordingSnapshot,
    SessionConfig, SystemClock, list_devices,
};
use rune::Waker;

use super::encode::FfmpegEncoderFactory;
use super::hud::{HudState, overlay_rect};
use super::state::{Devices, HudMode, SurfaceItem};

/// Commands from the UI to the recording thread.
pub enum RecorderCommand {
    /// Enumerate screens/windows and audio/video devices.
    RefreshSources,
    /// Start a take writing into `media_dir`.
    Start {
        /// Options picked in the recorder setup.
        options: Box<RecordingOptions>,
        /// Bundle media folder the take is written to.
        media_dir: PathBuf,
    },
    /// Pause or resume the active take.
    TogglePause,
    /// Stop and save the active take.
    Stop,
    /// Discard any countdown or take.
    Cancel,
}

/// Events from the recording thread to the UI.
pub enum RecorderEvent {
    /// Surfaces and devices for the setup picker.
    Catalog {
        /// Pickable surfaces.
        surfaces: Vec<SurfaceItem>,
        /// Camera/microphone/loopback lists.
        devices: Devices,
    },
    /// Latest session snapshot (phase, countdown, elapsed, warnings).
    Snapshot(Box<RecordingSnapshot>),
    /// A finished take, ready for `flows::recording`.
    Finished(Box<RecordingResult>),
    /// The user dismissed the OS screen-share picker; return to idle without a toast.
    Cancelled,
    /// A user-readable failure (backend, encoder, permission…).
    Failed(String),
}

/// Sends one event and wakes the editor so `poll` drains it promptly.
fn send(events: &Sender<RecorderEvent>, wake: Option<&Waker>, event: RecorderEvent) {
    let _ = events.send(event);
    if let Some(wake) = wake {
        wake();
    }
}

/// Runs the recording thread until the UI drops the command sender.
pub fn run(
    commands: Receiver<RecorderCommand>,
    events: Sender<RecorderEvent>,
    wake: Option<Waker>,
) {
    let mut session: Option<RecordingSession> = None;
    let mut hud_mask_enabled = false;
    let mut last_key = String::new();

    let emit = |session: &RecordingSession,
                last_key: &mut String,
                events: &Sender<RecorderEvent>,
                wake: Option<&Waker>| {
        let snapshot = session.snapshot().clone();
        let key = format!(
            "{:?}|{}|{:.1}|{}",
            snapshot.phase,
            snapshot.countdown,
            snapshot.elapsed,
            snapshot.warnings.len()
        );
        if key != *last_key {
            *last_key = key;
            send(events, wake, RecorderEvent::Snapshot(Box::new(snapshot)));
        }
    };

    loop {
        let timeout = if session.is_some() {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(1)
        };
        match commands.recv_timeout(timeout) {
            Ok(RecorderCommand::RefreshSources) => {
                let backend = platform_backend();
                match backend.surfaces() {
                    Ok(infos) => {
                        let surfaces = infos
                            .iter()
                            .map(|info| match info.kind {
                                CaptureSurface::Monitor => SurfaceItem::screen(
                                    info.id.clone(),
                                    info.name.clone(),
                                    info.width,
                                    info.height,
                                ),
                                _ => SurfaceItem::window(
                                    info.id.clone(),
                                    info.name.clone(),
                                    String::new(),
                                    info.width,
                                    info.height,
                                ),
                            })
                            .collect();
                        send(
                            &events,
                            wake.as_ref(),
                            RecorderEvent::Catalog {
                                surfaces,
                                devices: Devices::from_catalog(&list_devices()),
                            },
                        );
                    }
                    Err(error) => {
                        send(
                            &events,
                            wake.as_ref(),
                            RecorderEvent::Failed(error.to_string()),
                        );
                    }
                }
            }
            Ok(RecorderCommand::Start { options, media_dir }) => {
                if let Some(mut old) = session.take() {
                    let _ = old.cancel();
                }
                last_key.clear();
                let next_hud_mask = options.floating_panel == Some(true)
                    && options.hud_capture_excluded == Some(false);
                match start_session(*options, media_dir, events.clone(), wake.clone()) {
                    Ok(mut fresh) => {
                        hud_mask_enabled = next_hud_mask;
                        record_hud_if_needed(&mut fresh, hud_mask_enabled);
                        emit(&fresh, &mut last_key, &events, wake.as_ref());
                        session = Some(fresh);
                    }
                    Err(CaptureError::Cancelled) => {
                        send(&events, wake.as_ref(), RecorderEvent::Cancelled);
                    }
                    Err(error) => {
                        send(
                            &events,
                            wake.as_ref(),
                            RecorderEvent::Failed(error.to_string()),
                        );
                    }
                }
            }
            Ok(RecorderCommand::TogglePause) => {
                if let Some(active) = session.as_mut() {
                    active.toggle_pause();
                    emit(active, &mut last_key, &events, wake.as_ref());
                }
            }
            Ok(RecorderCommand::Stop) => {
                if let Some(mut active) = session.take() {
                    match active.stop() {
                        Ok(Some(result)) => {
                            send(
                                &events,
                                wake.as_ref(),
                                RecorderEvent::Finished(Box::new(result)),
                            );
                        }
                        Ok(None) => {
                            send(
                                &events,
                                wake.as_ref(),
                                RecorderEvent::Failed(
                                    "The take ended before any frames were recorded.".to_owned(),
                                ),
                            );
                        }
                        Err(error) => {
                            send(
                                &events,
                                wake.as_ref(),
                                RecorderEvent::Failed(error.to_string()),
                            );
                        }
                    }
                    last_key.clear();
                    hud_mask_enabled = false;
                }
            }
            Ok(RecorderCommand::Cancel) => {
                if let Some(mut active) = session.take() {
                    let _ = active.cancel();
                    last_key.clear();
                    hud_mask_enabled = false;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(active) = session.as_mut() {
                    let _ = active.tick();
                    record_hud_if_needed(active, hud_mask_enabled);
                    emit(active, &mut last_key, &events, wake.as_ref());
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(mut active) = session.take() {
                    let _ = active.cancel();
                }
                return;
            }
        }
    }
}

/// Records the floating HUD's screen-space rectangle when the OS cannot exclude it from capture.
fn record_hud_if_needed(session: &mut RecordingSession, hud_mask_enabled: bool) {
    if !hud_mask_enabled {
        return;
    }
    let snapshot = session.snapshot();
    if snapshot.phase != RecorderPhase::Recording {
        return;
    }
    let Some(size) = session.screen_size() else {
        return;
    };
    let hud_state = HudState {
        phase: snapshot.phase,
        elapsed: snapshot.elapsed,
        countdown: snapshot.countdown,
        mic: snapshot.mic_enabled,
        camera: snapshot.cam_enabled,
        mode: HudMode::CollapsedDot,
        collapsed: false,
    };
    session.record_hud_rect(overlay_rect(size, &hud_state));
}

/// Builds and starts one session from the UI's options.
fn start_session(
    options: RecordingOptions,
    media_dir: PathBuf,
    events: Sender<RecorderEvent>,
    wake: Option<Waker>,
) -> Result<RecordingSession, CaptureError> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let mut config = SessionConfig::new(media_dir)
        .with_encoder(Arc::new(FfmpegEncoderFactory))
        .with_clock(clock.clone());
    if options.mic {
        config = config.with_mic(Box::new(CpalMicCapture::new(options.mic_device_id.clone())));
    }
    if options.telemetry
        && let Some(backend) = ezdit_input::platform_backend()
    {
        config = config.with_telemetry(Box::new(InputTelemetryProvider::new(
            backend,
            clock.clone(),
        )));
    }
    let backend = platform_backend_for(
        Arc::clone(&clock),
        options.cam_device_id.clone(),
        options.system_audio_device_id.clone(),
    );
    let mut session = RecordingSession::new(backend, config);
    // Subscribing before `start` lets the UI show `Preparing` while the OS picker is modal;
    // `start` blocks on that dialog, so the outer loop cannot emit until it returns. The gate
    // turns the listener off afterwards, where `emit` handles snapshots with de-duplication.
    let listening = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gate = Arc::clone(&listening);
    let listener_wake = wake.clone();
    session.subscribe(move |snapshot| {
        if gate.load(std::sync::atomic::Ordering::Relaxed) {
            send(
                &events,
                listener_wake.as_ref(),
                RecorderEvent::Snapshot(Box::new(snapshot.clone())),
            );
        }
    });
    let started = session.start(&options);
    listening.store(false, std::sync::atomic::Ordering::Relaxed);
    started?;
    Ok(session)
}

/// The platform capture backend, wired to the session's clock and device choices.
///
/// A backend that timestamps frames with a different clock than the session produces a small
/// constant offset between input, audio and video. Handing it the session clock keeps PTS monotonic
/// and aligned from the first frame.
fn platform_backend_for(
    clock: Arc<dyn Clock>,
    camera: Option<String>,
    system_audio: Option<String>,
) -> Box<dyn CaptureBackend> {
    #[cfg(target_os = "linux")]
    {
        Box::new(
            ezdit_capture::LinuxCaptureBackend::with_clock(clock)
                .with_webcam_device(camera)
                .with_system_audio_device(system_audio),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (clock, camera, system_audio);
        platform_backend()
    }
}

/// The platform capture backend for this build.
pub fn platform_backend() -> Box<dyn CaptureBackend> {
    #[cfg(target_os = "linux")]
    {
        Box::new(ezdit_capture::LinuxCaptureBackend::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(ezdit_capture::MacCaptureBackend::new())
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(ezdit_capture::WindowsCaptureBackend::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Box::new(UnsupportedBackend)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
struct UnsupportedBackend;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
impl CaptureBackend for UnsupportedBackend {
    fn surfaces(&self) -> Result<Vec<ezdit_capture::CaptureSurfaceInfo>, CaptureError> {
        Err(CaptureError::Start {
            message: "screen recording is not available on this platform yet.".to_owned(),
        })
    }

    fn start(
        &mut self,
        _request: &ezdit_capture::CaptureRequest,
        _sink: ezdit_capture::FrameSink,
    ) -> Result<(), CaptureError> {
        Err(CaptureError::Start {
            message: "screen recording is not available on this platform yet.".to_owned(),
        })
    }

    fn stop(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
}
