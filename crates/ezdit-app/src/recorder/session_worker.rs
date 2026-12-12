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
        /// Live phone pairing server when the phone camera is picked. Created on demand by the
        /// shell only while that camera is selected; never at app start.
        phone_camera: Option<Arc<ezdit_capture::PhoneCameraServer>>,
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
/// Handle to the Linux backend's cursor telemetry (SPA metadata + vision detections), kept
/// across a take so absolute cursor samples can re-anchor the relative evdev track at stop.
#[cfg(target_os = "linux")]
type CursorHandle = Option<ezdit_capture::CursorTelemetry>;
#[cfg(not(target_os = "linux"))]
type CursorHandle = Option<()>;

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
    let mut cursor_handle: CursorHandle = None;
    // The live take's media folder on every platform: Linux uses it for the telemetry
    // sidecar rewrite, and finalisation uses it to mux audio into the video files.
    let mut current_media_dir: Option<PathBuf> = None;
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
                        let surfaces: Vec<SurfaceItem> = infos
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
                        // Monitor sizes worth prewarming before the user picks
                        // sources (window sizes are portal-chosen and vary, so
                        // probing every one would be wasted spawns). Extracted
                        // before `surfaces` moves into the catalog event.
                        let monitor_sizes: Vec<(u32, u32)> = surfaces
                            .iter()
                            .filter(|surface| surface.kind == CaptureSurface::Monitor)
                            .map(|surface| (surface.width, surface.height))
                            .collect();
                        send(
                            &events,
                            wake.as_ref(),
                            RecorderEvent::Catalog {
                                surfaces,
                                devices: Devices::from_catalog(&list_devices()),
                            },
                        );
                        // Warm the encoder on this worker thread while the setup
                        // dialog is open, so the first take never pays the cold
                        // probe walk after its clock and microphone start. The
                        // catalog is already sent, so the picker stays responsive;
                        // a `Start` queued meanwhile runs right after this.
                        super::encode::prewarm_encoder();
                        let mut prewarmed: Vec<(u32, u32)> = Vec::new();
                        for (width, height) in monitor_sizes {
                            if (width, height) == (0, 0) || prewarmed.contains(&(width, height)) {
                                continue;
                            }
                            prewarmed.push((width, height));
                            // The default capture rate; a 30 fps take still hits
                            // the cached winner and probes only its own size.
                            super::encode::prewarm_encoder_for(width, height, 60.0);
                        }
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
            Ok(RecorderCommand::Start {
                options,
                media_dir,
                phone_camera,
            }) => {
                if let Some(mut old) = session.take() {
                    let _ = old.cancel();
                }
                last_key.clear();
                let next_hud_mask = options.floating_panel == Some(true)
                    && options.hud_capture_excluded == Some(false);
                current_media_dir = Some(media_dir.clone());
                // Before `session.start()`: the cold probe walk must never run
                // after the countdown ends (microphone already recording from
                // t = 0). A fast no-op when setup refresh already warmed it.
                super::encode::prewarm_encoder();
                match start_session(
                    *options,
                    media_dir,
                    phone_camera,
                    events.clone(),
                    wake.clone(),
                ) {
                    Ok((mut fresh, handle)) => {
                        cursor_handle = handle;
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
                        Ok(Some(mut result)) => {
                            // The session already wrote its telemetry sidecars from the raw
                            // track. Re-anchor onto absolute cursor measurements (PipeWire
                            // SPA_META_Cursor, or cursor vision where the compositor sends no
                            // metadata) and rewrite the sidecars so preview/export load the
                            // corrected track, not the dead-reckoned one.
                            #[cfg(target_os = "linux")]
                            if let Some(cursor) = cursor_handle.take() {
                                apply_cursor_samples(&mut result.telemetry, &cursor);
                                if let Some(media_dir) = current_media_dir.as_ref() {
                                    rewrite_telemetry_sidecars(media_dir, &result);
                                }
                            }
                            #[cfg(not(target_os = "linux"))]
                            let _ = &cursor_handle;
                            // Embed system audio into the screen file and mic audio into
                            // the webcam file, so the take lands as two timeline elements
                            // instead of four. Failures keep the separate WAVs.
                            if let Some(media_dir) = current_media_dir.as_ref() {
                                let outcome = super::encode::mux_take_audio(&mut result, media_dir);
                                if outcome.screen_embedded || outcome.webcam_embedded {
                                    tracing::info!(
                                        screen_embedded = outcome.screen_embedded,
                                        webcam_embedded = outcome.webcam_embedded,
                                        "recording audio embedded into video clips"
                                    );
                                }
                            }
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
                    cursor_handle = None;
                    current_media_dir = None;
                }
            }
            Ok(RecorderCommand::Cancel) => {
                if let Some(mut active) = session.take() {
                    let _ = active.cancel();
                    last_key.clear();
                    hud_mask_enabled = false;
                    cursor_handle = None;
                    current_media_dir = None;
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
    phone_camera: Option<Arc<ezdit_capture::PhoneCameraServer>>,
    events: Sender<RecorderEvent>,
    wake: Option<Waker>,
) -> Result<(RecordingSession, CursorHandle), CaptureError> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let mut config = SessionConfig::new(media_dir)
        .with_encoder(Arc::new(FfmpegEncoderFactory))
        .with_clock(clock.clone());
    if let Some(server) = phone_camera {
        config = config.with_phone_camera(server);
    }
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
    let (backend, cursor_handle) = platform_backend_for(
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
    Ok((session, cursor_handle))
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
) -> (Box<dyn CaptureBackend>, CursorHandle) {
    #[cfg(target_os = "linux")]
    {
        let backend = ezdit_capture::LinuxCaptureBackend::with_clock(clock)
            .with_webcam_device(camera)
            .with_system_audio_device(system_audio);
        // Keep a clone of the cursor-telemetry handle before boxing: the trait object hides
        // `cursor_telemetry()`, and the samples must survive until the take stops.
        let handle = Some(backend.cursor_telemetry());
        (Box::new(backend), handle)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (clock, camera, system_audio);
        (platform_backend(), None)
    }
}

/// Keeps only vision detections whose *movement* agrees with the evdev deltas in the track.
///
/// Vision runs only when the compositor sent no SPA metadata — which includes compositors
/// that hide the cursor from the pixels entirely (niri in metadata mode). There the detector
/// can only false-positive on static artwork, and a static false anchor while the user is
/// clearly moving the mouse is exactly the signature filtered out here: a kept sample must
/// move in the same direction as the dead-reckoned track (within a generous acceleration
/// ratio), or both must be still. Returns at most the consistent prefix chain; the caller
/// additionally requires a minimum count before applying anything.
#[cfg(target_os = "linux")]
fn consistent_vision_samples(
    track: &ezdit_core::TelemetryTrack,
    samples: &[ezdit_capture::CursorSample],
) -> Vec<ezdit_telemetry::AbsoluteSample> {
    use ezdit_core::TelemetryEvent;

    let mut pointer: Vec<(f64, f64, f64)> = Vec::new();
    for event in &track.events {
        match event {
            TelemetryEvent::Move { t, x, y }
            | TelemetryEvent::Down { t, x, y, .. }
            | TelemetryEvent::Up { t, x, y, .. }
            | TelemetryEvent::Wheel { t, x, y, .. } => pointer.push((*t, *x, *y)),
            TelemetryEvent::Key { .. } | TelemetryEvent::Cursor { .. } => {}
        }
    }
    if pointer.is_empty() || samples.is_empty() {
        return Vec::new();
    }
    pointer.sort_by(|a, b| a.0.total_cmp(&b.0));
    let dead_at = |t: f64| -> (f64, f64) {
        match pointer.binary_search_by(|probe| probe.0.total_cmp(&t)) {
            Ok(index) => (pointer[index].1, pointer[index].2),
            Err(0) => (pointer[0].1, pointer[0].2),
            Err(index) => (pointer[index - 1].1, pointer[index - 1].2),
        }
    };

    let to_absolute = |sample: &ezdit_capture::CursorSample| ezdit_telemetry::AbsoluteSample {
        t: sample.t,
        x: sample.x,
        y: sample.y,
        confidence: 0.8,
        shape: sample.shape,
    };

    let mut accepted: Vec<ezdit_telemetry::AbsoluteSample> = Vec::new();
    for sample in samples {
        let Some(last) = accepted.last() else {
            accepted.push(to_absolute(sample));
            continue;
        };
        // Warp resync: after a >0.5 s gap with no pointer events the compositor may have
        // warped the cursor somewhere dead reckoning never went (a large vision jump with
        // no matching evdev delta is exactly that signature). Trust the fix and restart
        // the consistency chain from it instead of rejecting every post-warp sample.
        let pointer_gap = match pointer.binary_search_by(|probe| probe.0.total_cmp(&sample.t)) {
            Ok(at) => sample.t - pointer[at].0,
            Err(0) => f64::INFINITY,
            Err(at) => sample.t - pointer[at - 1].0,
        };
        if pointer_gap > 0.5 {
            accepted.push(to_absolute(sample));
            continue;
        }
        let (dead_from_x, dead_from_y) = dead_at(last.t);
        let (dead_to_x, dead_to_y) = dead_at(sample.t);
        let dead_delta = (dead_to_x - dead_from_x, dead_to_y - dead_from_y);
        let sample_delta = (sample.x - last.x, sample.y - last.y);
        let dead_mag = dead_delta.0.hypot(dead_delta.1);
        let sample_mag = sample_delta.0.hypot(sample_delta.1);
        let agrees = if dead_mag < 0.01 {
            sample_mag < 0.02
        } else if sample_mag < 0.005 {
            false
        } else {
            let dot = (dead_delta.0 * sample_delta.0 + dead_delta.1 * sample_delta.1)
                / (dead_mag * sample_mag);
            let ratio = sample_mag / dead_mag;
            dot > 0.5 && (0.2..=5.0).contains(&ratio)
        };
        if agrees {
            accepted.push(to_absolute(sample));
        }
    }
    accepted
}

/// Re-anchors the finished track onto the absolute cursor measurements collected during the
/// take: PipeWire `SPA_META_Cursor` samples when the compositor sent them, otherwise the
/// cursor-vision detections recovered from the captured pixels.
#[cfg(target_os = "linux")]
fn apply_cursor_samples(
    track: &mut ezdit_core::TelemetryTrack,
    cursor: &ezdit_capture::CursorTelemetry,
) {
    let spa = cursor.samples();
    if spa.is_empty() {
        // Vision only: detections must first agree with the evdev movement (see
        // `consistent_vision_samples`) and there must be enough of them to trust.
        let absolute = consistent_vision_samples(track, &cursor.vision_samples());
        if absolute.len() < 3 {
            tracing::info!(
                mode = ?cursor.mode(),
                consistent = absolute.len(),
                "no trusted absolute cursor measurements; keeping the relative track"
            );
            return;
        }
        tracing::info!(
            mode = ?cursor.mode(),
            samples = absolute.len(),
            "re-anchoring telemetry onto cursor-vision measurements"
        );
        *track = ezdit_telemetry::reanchor_track(track, &absolute);
        return;
    }
    let absolute: Vec<ezdit_telemetry::AbsoluteSample> = spa
        .iter()
        .map(|sample| ezdit_telemetry::AbsoluteSample {
            t: sample.t,
            x: sample.x,
            y: sample.y,
            // SPA samples with a valid cursor bitmap are exact; position-only samples (no new
            // bitmap) still carry the compositor position but get less trust.
            confidence: if sample.visible { 1.0 } else { 0.65 },
            shape: sample.shape,
        })
        .collect();
    tracing::info!(
        mode = ?cursor.mode(),
        samples = absolute.len(),
        "re-anchoring telemetry onto SPA cursor metadata"
    );
    *track = ezdit_telemetry::reanchor_track(track, &absolute);
}

/// Rewrites the telemetry sidecars a finished take wrote, with the re-anchored track.
///
/// The capture session writes `<media>/<session>-telemetry.json` during `stop`, before this
/// worker can merge absolute cursor samples; the preview loader reads that file (and the
/// canonical `<bundle>/telemetry/<screen asset>.json`), so both are rewritten in place.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn rewrite_telemetry_sidecars(media_dir: &std::path::Path, result: &RecordingResult) {
    let Ok(bytes) = serde_json::to_vec(&result.telemetry) else {
        return;
    };
    if let Some(file_name) = result.telemetry_file.as_ref() {
        let _ = std::fs::write(media_dir.join(file_name), &bytes);
    }
    if media_dir.file_name().is_some_and(|name| name == "media")
        && let Some(bundle_root) = media_dir.parent()
    {
        let dir = bundle_root.join("telemetry");
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::write(dir.join(format!("{}.json", result.screen.id)), &bytes);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_capture::{AssetKind, CaptureSurface, PanelMode, RecordedAsset};
    use ezdit_core::{TelemetryEvent, TelemetrySource, TelemetryTrack};

    fn result() -> RecordingResult {
        let mut telemetry = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        telemetry.events.push(TelemetryEvent::Move {
            t: 0.0,
            x: 0.25,
            y: 0.75,
        });
        RecordingResult {
            id: "rec-1".to_owned(),
            started_at: 0,
            duration: 2.0,
            surface: CaptureSurface::Monitor,
            panel_mode: PanelMode::None,
            screen: RecordedAsset {
                start_offset: 0.0,
                id: "rec-1-screen".to_owned(),
                kind: AssetKind::Screen,
                mime_type: "video/mp4".to_owned(),
                file_name: "rec-1-screen.mp4".to_owned(),
                bytes: 10,
                duration: 2.0,
                width: Some(1920),
                height: Some(1080),
                has_audio: false,
            },
            webcam: None,
            mic: None,
            system_audio: None,
            telemetry,
            telemetry_file: Some("rec-1-telemetry.json".to_owned()),
            pip_rects: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[cfg(target_os = "linux")]
    fn cursor_sample(t: f64, x: f64, y: f64) -> ezdit_capture::CursorSample {
        ezdit_capture::CursorSample {
            t,
            x,
            y,
            screen_x: x * 1920.0,
            screen_y: y * 1080.0,
            visible: true,
            shape: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn static_vision_false_positives_are_rejected_while_the_mouse_moves() {
        // The evdev track sweeps right; a detector locked onto static artwork reports a
        // frozen position. Only the provisional first sample may pass.
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.0,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 1.0,
                x: 0.7,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 2.0,
                x: 0.9,
                y: 0.5,
            },
        ];
        let samples = vec![
            cursor_sample(0.0, 0.225, 0.778),
            cursor_sample(1.0, 0.225, 0.778),
            cursor_sample(2.0, 0.225, 0.778),
        ];
        let kept = consistent_vision_samples(&track, &samples);
        assert_eq!(
            kept.len(),
            1,
            "static detections while moving must not anchor"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vision_samples_moving_with_the_mouse_are_kept() {
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.0,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 1.0,
                x: 0.6,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 2.0,
                x: 0.7,
                y: 0.45,
            },
        ];
        // Real cursor: offset by (-0.4, -0.3), accelerated ~2x on the first leg.
        let samples = vec![
            cursor_sample(0.0, 0.1, 0.2),
            cursor_sample(1.0, 0.3, 0.2),
            cursor_sample(2.0, 0.45, 0.17),
        ];
        let kept = consistent_vision_samples(&track, &samples);
        assert_eq!(kept.len(), 3);
        assert!((kept[1].x - 0.3).abs() < 1e-9);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vision_after_a_pointer_gap_is_trusted_as_a_warp_resync() {
        // The evdev track moves until t=0.5 and then goes quiet; during the gap the
        // compositor warps the cursor to (0.9, 0.8). The post-gap vision sample disagrees
        // with dead reckoning wildly but follows a >0.5 s event gap, so it is kept — the
        // old agreement check rejected it and left the warp offset in place forever.
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.0,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Move {
                t: 0.5,
                x: 0.6,
                y: 0.5,
            },
        ];
        let samples = vec![
            cursor_sample(0.0, 0.1, 0.2),
            cursor_sample(0.5, 0.3, 0.2),
            cursor_sample(2.0, 0.9, 0.8),
        ];
        let kept = consistent_vision_samples(&track, &samples);
        assert_eq!(kept.len(), 3, "warp sample after the gap must be trusted");
        assert!((kept[2].x - 0.9).abs() < 1e-9 && (kept[2].y - 0.8).abs() < 1e-9);
    }

    #[test]
    fn sidecar_rewrite_updates_media_and_canonical_telemetry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let media_dir = dir.path().join("media");
        std::fs::create_dir_all(&media_dir).expect("media dir");
        std::fs::write(media_dir.join("rec-1-telemetry.json"), b"stale").expect("stale sidecar");

        rewrite_telemetry_sidecars(&media_dir, &result());

        let media_bytes = std::fs::read(media_dir.join("rec-1-telemetry.json")).expect("media");
        let canonical =
            std::fs::read(dir.path().join("telemetry").join("rec-1-screen.json")).expect("canon");
        assert_eq!(media_bytes, canonical);
        let text = String::from_utf8(media_bytes).expect("utf8");
        assert!(text.contains("\"x\":0.25"), "rewritten track: {text}");
    }
}
