//! The recording session state machine and its encoder/writer worker.
//!
//! The session is the single owner of a take: it arms the platform capture backend, drives the
//! countdown, pauses and resumes every source, and finalises the files into the project bundle's
//! `media/` folder. Encoding and file I/O happen on a worker thread reached through a channel, so
//! the UI thread only ever transitions state and reads snapshots.

use crate::devices::AudioCapture;
use crate::errors::{
    backlog_warning, device_error_message, missing_screen_error, storage_error_message,
    transition_error,
};
use crate::phone_camera::{PhoneCameraServer, is_phone_camera_id};
use crate::state::{
    Clock, RecorderClock, SystemClock, assert_transition, begin_clock, countdown_remaining,
    elapsed_seconds, freeze_clock, pause_clock, resume_clock,
};
use crate::telemetry_recorder::{
    HUD_HEIGHT, HUD_WIDTH, HudRect, HudRectMapping, HudRectSpace, TelemetryRecorder, hud_position,
    is_plausible_hud_rect, is_tiled_hud_size,
};
use crate::writer::{ChunkBacklog, EncodedSample, Mp4AssetWriter, VideoSpec, WavAssetWriter};
use crate::{
    AssetKind, AudioSink, CaptureBackend, CaptureError, CaptureRequest, CaptureSurface,
    CapturedAudio, CapturedFrame, FrameSink, PanelMode, RecordedAsset, RecorderPhase,
    RecordingController, RecordingOptions, RecordingResult, RecordingSnapshot, TelemetryProvider,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Encodes RGBA frames for one source.
///
/// Platform encoders (VideoToolbox, Media Foundation, VAAPI) implement this; the recorder only asks
/// for the codec configuration once, then feeds frames in presentation order.
pub trait VideoEncoder: Send {
    /// The stream shape and `avcC` payload the writer needs for the initialisation segment.
    fn spec(&self) -> &VideoSpec;

    /// Encodes one frame at the active-timeline timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when the encoder rejects the frame.
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        pts: f64,
    ) -> Result<Vec<EncodedSample>, CaptureError>;

    /// Flushes buffered samples at the end of the take.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when the encoder cannot flush.
    fn flush(&mut self) -> Result<Vec<EncodedSample>, CaptureError> {
        Ok(Vec::new())
    }
}

/// Creates per-source encoders for a take.
pub trait EncoderFactory: Send + Sync {
    /// Warms any process-wide encoder state (codec probing, candidate
    /// selection) before a take's sources start.
    ///
    /// The session calls this at the start of `begin`, before the backend,
    /// system audio or microphone are started and before the take timeline
    /// is armed, so a factory whose first [`EncoderFactory::video`] call
    /// would otherwise probe synchronously (spawning a codec process) pays
    /// that cost with no source recording yet — instead of blocking the
    /// encoder worker mid-take while audio runs ahead of the first frame.
    /// Implementations must be best-effort (failures surface again from
    /// [`EncoderFactory::video`]) and cheap when already warm: warming is
    /// expected to repeat on every take.
    fn prewarm(&self) {}

    /// Creates an encoder for one capture source.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when the platform cannot configure the codec at this size.
    fn video(
        &self,
        kind: AssetKind,
        width: u32,
        height: u32,
        frame_rate: f64,
    ) -> Result<Box<dyn VideoEncoder>, CaptureError>;
}

/// Everything the session needs from the shell.
pub struct SessionConfig {
    /// Folder that receives finished assets (`<bundle>/media`).
    pub media_dir: PathBuf,
    /// Optional deterministic session id; generated when missing.
    pub session_id: Option<String>,
    /// Platform encoder factory.
    pub encoder: Option<Arc<dyn EncoderFactory>>,
    /// Microphone capture; `None` disables the mic even when options ask for it.
    pub mic: Option<Box<dyn AudioCapture>>,
    /// Global input telemetry provider.
    pub telemetry: Option<Box<dyn TelemetryProvider>>,
    /// Monotonic clock.
    pub clock: Arc<dyn Clock>,
    /// Virtual-desktop origin for HUD normalisation (defaults to `0, 0`).
    pub hud_origin: (f64, f64),
    /// Fixed HUD mapping; when missing it is derived from the first screen frame.
    pub hud_mapping: Option<HudRectMapping>,
    /// Phone-over-LAN webcam server; the webcam source when the user picked
    /// [`PHONE_CAMERA_DEVICE_ID`](crate::PHONE_CAMERA_DEVICE_ID). The server is created on
    /// demand by the shell (only while that camera is selected) and stays running across the
    /// take; the session attaches its sink at record start and detaches it at stop.
    pub phone_camera: Option<Arc<PhoneCameraServer>>,
}

impl SessionConfig {
    /// Creates a config that writes into `media_dir` on the system clock.
    #[must_use]
    pub fn new(media_dir: impl Into<PathBuf>) -> Self {
        Self {
            media_dir: media_dir.into(),
            session_id: None,
            encoder: None,
            mic: None,
            telemetry: None,
            clock: Arc::new(SystemClock::new()),
            hud_origin: (0.0, 0.0),
            hud_mapping: None,
            phone_camera: None,
        }
    }

    /// Supplies the phone camera server used when the phone device id is picked.
    #[must_use]
    pub fn with_phone_camera(mut self, server: Arc<PhoneCameraServer>) -> Self {
        self.phone_camera = Some(server);
        self
    }

    /// Sets the encoder factory.
    #[must_use]
    pub fn with_encoder(mut self, encoder: Arc<dyn EncoderFactory>) -> Self {
        self.encoder = Some(encoder);
        self
    }

    /// Sets the microphone capture.
    #[must_use]
    pub fn with_mic(mut self, mic: Box<dyn AudioCapture>) -> Self {
        self.mic = Some(mic);
        self
    }

    /// Sets the telemetry provider.
    #[must_use]
    pub fn with_telemetry(mut self, provider: Box<dyn TelemetryProvider>) -> Self {
        self.telemetry = Some(provider);
        self
    }

    /// Overrides the clock (tests).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Forces a session id (tests and deterministic imports).
    #[must_use]
    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }

    /// Sets the HUD mapping used to normalise the panel rectangles.
    #[must_use]
    pub fn with_hud_mapping(mut self, mapping: HudRectMapping) -> Self {
        self.hud_mapping = Some(mapping);
        self
    }

    /// Sets the virtual-desktop origin used when the mapping is derived from frames.
    #[must_use]
    pub fn with_hud_origin(mut self, x: f64, y: f64) -> Self {
        self.hud_origin = (x, y);
        self
    }
}

/// How long the start gate waits for a required source's first frame before opening without
/// it. The webcam is the slowest source to warm up (0.6–1.0 s on the reference machine); a
/// camera that never delivers must not hold the whole take hostage.
const GATE_TIMEOUT_SECONDS: f64 = 3.0;

struct Timeline {
    start: f64,
    paused_total: f64,
    pause_started: Option<f64>,
    active: bool,
    clock: Arc<dyn Clock>,
    /// Sources whose first frame must arrive before written media begins. Until the gate
    /// opens every frame is dropped and [`Timeline::start`] is rebased to the last first
    /// frame, so screen, webcam and audio all begin at take-relative `t = 0` even when the
    /// webcam takes most of a second to warm up — no junk lead-in from the faster sources.
    gate_required: Vec<AssetKind>,
    gate_first: Vec<(AssetKind, f64)>,
    gate_opened_at: Option<f64>,
    armed_at: f64,
}

impl Timeline {
    fn new(start: f64, clock: Arc<dyn Clock>, gate_required: Vec<AssetKind>) -> Self {
        Self {
            start,
            paused_total: 0.0,
            pause_started: None,
            active: true,
            clock,
            gate_required,
            gate_first: Vec::new(),
            gate_opened_at: None,
            armed_at: start,
        }
    }

    /// Records a source's first frame and reports whether frames may flow to the writer yet.
    ///
    /// The frame that completes the set opens the gate (rebasing `start` to the latest first
    /// frame) and is itself forwarded at `t = 0`.
    fn gate_observe(&mut self, kind: AssetKind, timestamp: f64) -> bool {
        if self.gate_opened_at.is_some() {
            return true;
        }
        if !self.gate_required.contains(&kind) {
            return false;
        }
        if !self.gate_first.iter().any(|(seen, _)| *seen == kind) {
            self.gate_first.push((kind, timestamp));
        }
        self.gate_try_open()
    }

    /// Opens the gate when every required source has delivered its first frame.
    fn gate_try_open(&mut self) -> bool {
        if self.gate_opened_at.is_some() {
            return true;
        }
        let complete = self
            .gate_required
            .iter()
            .all(|required| self.gate_first.iter().any(|(seen, _)| seen == required));
        if !complete {
            return false;
        }
        let opened = self
            .gate_first
            .iter()
            .map(|(_, at)| *at)
            .fold(f64::NEG_INFINITY, f64::max);
        self.open_gate(opened);
        true
    }

    fn open_gate(&mut self, opened_at: f64) {
        self.gate_opened_at = Some(opened_at);
        self.start = opened_at;
    }

    /// Stops requiring a source (it failed to start) and opens the gate if the rest arrived.
    fn gate_disarm(&mut self, kind: AssetKind) {
        self.gate_required.retain(|required| *required != kind);
        let _ = self.gate_try_open();
    }

    /// Opens the gate without the missing sources once the warm-up deadline passes.
    ///
    /// Returns the opening instant, or `None` while still waiting (or when the screen itself
    /// has produced nothing, which `stop` reports as a missing screen take).
    fn gate_open_timeout(&mut self, now: f64) -> Option<f64> {
        if self.gate_opened_at.is_some() || now - self.armed_at <= GATE_TIMEOUT_SECONDS {
            return None;
        }
        let screen_at = self
            .gate_first
            .iter()
            .find(|(kind, _)| *kind == AssetKind::Screen)
            .map(|(_, at)| *at)?;
        let opened = self
            .gate_first
            .iter()
            .map(|(_, at)| *at)
            .fold(screen_at, f64::max);
        self.open_gate(opened);
        Some(opened)
    }

    fn gate_opened_at(&self) -> Option<f64> {
        self.gate_opened_at
    }

    /// Required sources that never delivered a first frame (for the timeout warning).
    fn gate_missing(&self) -> Vec<AssetKind> {
        self.gate_required
            .iter()
            .copied()
            .filter(|required| !self.gate_first.iter().any(|(seen, _)| seen == required))
            .collect()
    }

    fn adjust(&self, timestamp: f64) -> f64 {
        (timestamp - self.start - self.paused_total).max(0.0)
    }

    fn pause(&mut self) {
        self.active = false;
        if self.pause_started.is_none() {
            self.pause_started = Some(self.clock.now());
        }
    }

    fn resume(&mut self) {
        if let Some(started) = self.pause_started.take() {
            self.paused_total += (self.clock.now() - started).max(0.0);
        }
        self.active = true;
    }

    fn deactivate(&mut self) {
        self.active = false;
    }
}

enum MediaMessage {
    Video(CapturedFrame),
    Audio {
        kind: AssetKind,
        chunk: CapturedAudio,
    },
    Finish(Sender<Result<Vec<ClosedAsset>, CaptureError>>),
    Abort(Sender<()>),
}

struct ClosedAsset {
    kind: AssetKind,
    asset: RecordedAsset,
}

struct VideoPipeline {
    encoder: Box<dyn VideoEncoder>,
    writer: Mp4AssetWriter,
    backlog: ChunkBacklog,
}

struct WorkerHandle {
    tx: SyncSender<MediaMessage>,
    join: Option<std::thread::JoinHandle<()>>,
}

/// Capacity of the bounded capture→encoder channel. At 60 fps this is about
/// half a second of frames: enough to absorb encoder jitter, small enough
/// that a lagging encoder drops frames (see [`try_send_video_frame`]) instead
/// of buffering the whole take in RAM.
const MEDIA_CHANNEL_CAPACITY: usize = 32;

/// Minimum spacing between dropped-frame warnings.
const DROP_WARN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Offers one video frame to the encoder worker without ever blocking the
/// capture callback. When the bounded channel is full the frame is dropped,
/// counted in `dropped_frames`, and a warning is logged at most once per
/// [`DROP_WARN_INTERVAL`]. Audio and control messages do not use this path:
/// they block on `send`, so audio/stop are never dropped silently.
///
/// Returns `true` when the frame was queued.
fn try_send_video_frame(
    tx: &SyncSender<MediaMessage>,
    frame: CapturedFrame,
    dropped_frames: &AtomicU64,
    last_drop_warn: &Mutex<std::time::Instant>,
) -> bool {
    match tx.try_send(MediaMessage::Video(frame)) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            let dropped = dropped_frames.fetch_add(1, Ordering::Relaxed) + 1;
            if let Ok(mut last) = last_drop_warn.lock()
                && last.elapsed() >= DROP_WARN_INTERVAL
            {
                *last = std::time::Instant::now();
                tracing::warn!(
                    dropped_frames = dropped,
                    "capture encoder is lagging; dropping video frames to bound memory"
                );
            }
            false
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

/// One recording session.
pub struct RecordingSession {
    backend: Box<dyn CaptureBackend>,
    config: SessionConfig,
    options: RecordingOptions,
    phase: RecorderPhase,
    clock: RecorderClock,
    countdown_started_at: f64,
    started_at_epoch: u64,
    session_id: String,
    surface: CaptureSurface,
    panel_mode: PanelMode,
    warnings: Arc<Mutex<Vec<String>>>,
    timeline: Option<Arc<Mutex<Timeline>>>,
    worker: Option<WorkerHandle>,
    telemetry: Option<TelemetryRecorder>,
    mic: Option<Box<dyn AudioCapture>>,
    mic_started: bool,
    /// Whether the start-gate bookkeeping (clock rebase, telemetry start) has run.
    gate_synced: bool,
    /// Whether the telemetry provider has been started (deferred to gate open).
    telemetry_started: bool,
    screen_size: Arc<Mutex<Option<(u32, u32)>>>,
    hud_mask_rect: Arc<Mutex<Option<HudRect>>>,
    snapshot: RecordingSnapshot,
    listeners: Vec<SnapshotListener>,
}

type SnapshotListener = Box<dyn FnMut(&RecordingSnapshot) + Send>;

/// The canonical bundle sidecar for a take's telemetry: `<bundle>/telemetry/<assetId>.json`.
///
/// Only derivable when the media folder really is the bundle's `media/` directory (the layout
/// `SessionConfig::media_dir` documents); ad-hoc folders (tests) return `None` rather than
/// guessing a sibling layout.
fn canonical_telemetry_path(media_dir: &std::path::Path, screen_asset_id: &str) -> Option<PathBuf> {
    if media_dir.file_name()?.to_str()? != "media" {
        return None;
    }
    Some(
        media_dir
            .parent()?
            .join("telemetry")
            .join(format!("{screen_asset_id}.json")),
    )
}

impl RecordingSession {
    /// Creates an idle session around a platform backend.
    #[must_use]
    pub fn new(backend: Box<dyn CaptureBackend>, config: SessionConfig) -> Self {
        let session_id = config
            .session_id
            .clone()
            .unwrap_or_else(|| make_session_id("rec"));
        Self {
            backend,
            config,
            options: RecordingOptions::default(),
            phase: RecorderPhase::Idle,
            clock: RecorderClock::idle(),
            countdown_started_at: 0.0,
            started_at_epoch: 0,
            session_id,
            surface: CaptureSurface::Unknown,
            panel_mode: PanelMode::None,
            warnings: Arc::new(Mutex::new(Vec::new())),
            timeline: None,
            worker: None,
            telemetry: None,
            mic: None,
            mic_started: false,
            gate_synced: false,
            telemetry_started: false,
            screen_size: Arc::new(Mutex::new(None)),
            hud_mask_rect: Arc::new(Mutex::new(None)),
            snapshot: RecordingSnapshot::default(),
            listeners: Vec::new(),
        }
    }

    /// Returns the session id used for asset file names.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Returns the latest captured screen frame dimensions, if any frame has arrived.
    #[must_use]
    pub fn screen_size(&self) -> Option<(u32, u32)> {
        self.screen_size.lock().ok().and_then(|size| *size)
    }

    /// Registers a snapshot listener (the HUD and the recorder window).
    pub fn subscribe(&mut self, listener: impl FnMut(&RecordingSnapshot) + Send + 'static) {
        self.listeners.push(Box::new(listener));
    }

    /// Opens the capture source, then arms the session and runs the countdown.
    ///
    /// The platform picker (on Linux the xdg-desktop-portal dialog) is shown first, in the
    /// [`RecorderPhase::Preparing`] phase. Only once the user has picked a screen and the stream
    /// is connected does the countdown start, so the `3`→`2`→`1` never freezes behind a system
    /// dialog. Dismissing the picker returns the session to [`RecorderPhase::Idle`] cleanly.
    ///
    /// # Errors
    ///
    /// Returns a user-readable error when the session is not idle, no encoder is configured or the
    /// platform backend refuses to prepare or start. [`CaptureError::Cancelled`] means the user
    /// dismissed the OS picker.
    pub fn start(&mut self, options: &RecordingOptions) -> Result<(), CaptureError> {
        if self.phase != RecorderPhase::Idle {
            return Err(CaptureError::State {
                message: "a take is already in progress.".to_owned(),
            });
        }
        if self.config.encoder.is_none() {
            return Err(CaptureError::Start {
                message: "video encoding is unavailable. Install the platform capture backend and try again.".to_owned(),
            });
        }
        if is_phone_camera_id(options.cam_device_id.as_deref())
            && self.config.phone_camera.is_none()
        {
            return Err(CaptureError::Start {
                message: "the phone camera server is not running. Pick \"Phone (Wi-Fi / QR)\" again and scan the QR code before recording.".to_owned(),
            });
        }
        self.options = options.clone();
        self.surface = options.prefer_surface.unwrap_or(CaptureSurface::Unknown);
        self.panel_mode = if options.floating_panel.unwrap_or(true) {
            PanelMode::Pip
        } else {
            PanelMode::None
        };
        self.clock = RecorderClock::idle();
        self.countdown_started_at = 0.0;
        self.started_at_epoch = 0;
        self.mic_started = false;
        self.hud_mask_rect
            .lock()
            .map(|mut rect| *rect = None)
            .unwrap_or(());
        self.warnings
            .lock()
            .map(|mut warnings| warnings.clear())
            .unwrap_or(());

        self.transition(RecorderPhase::Preparing)?;
        self.emit();
        if let Err(error) = self.backend.prepare(&self.capture_request()) {
            // A dismissed picker is a normal outcome, not a failure: return to idle quietly.
            self.phase = if matches!(error, CaptureError::Cancelled) {
                RecorderPhase::Idle
            } else {
                RecorderPhase::Cancelled
            };
            let _ = self.backend.stop();
            self.emit();
            return Err(error);
        }

        self.countdown_started_at = self.config.clock.now();
        self.transition(RecorderPhase::Countdown)?;
        self.emit();
        if self.countdown_seconds() <= 0.0 {
            self.begin()?;
        }
        Ok(())
    }

    /// The request handed to the platform backend for both preparing and starting capture.
    /// The phone camera never opens a local device: the backend is told there is no webcam and
    /// the phone server feeds the same sink instead.
    fn capture_request(&self) -> CaptureRequest {
        CaptureRequest {
            surface_id: self.options.surface_id.clone(),
            include_webcam: self.options.webcam
                && !is_phone_camera_id(self.options.cam_device_id.as_deref()),
            include_mic: false,
            include_system_audio: self.options.system_audio,
            system_audio_device_id: self.options.system_audio_device_id.clone(),
            frame_rate: self.frame_rate(),
        }
    }

    /// Advances countdowns and refreshes the elapsed clock.
    ///
    /// The shell calls this from its 250 ms ticker; it is also what tests use to cross the
    /// countdown without sleeping.
    ///
    /// # Errors
    ///
    /// Returns an error when the countdown ends but the capture backend cannot start.
    pub fn tick(&mut self) -> Result<(), CaptureError> {
        if self.phase == RecorderPhase::Countdown && self.countdown_remaining() == 0 {
            self.begin()?;
        }
        self.sync_gate_bookkeeping();
        // Forward the real surface size to telemetry as soon as the first frame reveals it, so
        // pointer normalization uses the captured resolution instead of the nominal default.
        if matches!(
            self.phase,
            RecorderPhase::Recording | RecorderPhase::Paused | RecorderPhase::Stopping
        ) && let Some((width, height)) = self.screen_size()
            && let Some(telemetry) = self.telemetry.as_mut()
        {
            telemetry.set_surface_size(width, height);
        }
        self.emit();
        Ok(())
    }

    /// Pauses active recording, freezing the elapsed clock.
    pub fn pause(&mut self) {
        if self.phase != RecorderPhase::Recording {
            return;
        }
        if let Err(error) = self.transition(RecorderPhase::Paused) {
            tracing::warn!(%error, "recorder pause was rejected");
            return;
        }
        self.clock = pause_clock(self.clock, self.config.clock.now());
        self.set_timeline_paused(true);
        if let Some(telemetry) = self.telemetry.as_mut() {
            telemetry.set_phase(self.phase);
        }
        self.emit();
    }

    /// Resumes a paused recording.
    pub fn resume(&mut self) {
        if self.phase != RecorderPhase::Paused {
            return;
        }
        if let Err(error) = self.transition(RecorderPhase::Recording) {
            tracing::warn!(%error, "recorder resume was rejected");
            return;
        }
        self.clock = resume_clock(self.clock, self.config.clock.now());
        self.set_timeline_paused(false);
        if let Some(telemetry) = self.telemetry.as_mut() {
            telemetry.set_phase(self.phase);
        }
        self.emit();
    }

    /// Toggles pause and returns the new paused state.
    pub fn toggle_pause(&mut self) -> bool {
        if self.phase == RecorderPhase::Paused {
            self.resume();
            return false;
        }
        if self.phase == RecorderPhase::Recording {
            self.pause();
            return true;
        }
        false
    }

    /// Records one HUD rectangle for the editor's mask and live frame masking.
    ///
    /// A zero timestamp is filled with the current take time.
    pub fn sample_hud(&mut self, mut rect: HudRect) {
        if rect.t <= 0.0 {
            rect.t = elapsed_seconds(self.clock, self.config.clock.now());
        }
        if rect.space == HudRectSpace::Screen
            && let Ok(mut mask) = self.hud_mask_rect.lock()
        {
            *mask = Some(rect);
        }
        if let Some(telemetry) = self.telemetry.as_mut() {
            telemetry.sample_hud(rect);
        }
    }

    /// Records the floating HUD's screen-space rectangle during a take.
    pub fn record_hud_rect(&mut self, rect: HudRect) {
        self.sample_hud(rect);
    }

    /// Finalises files and returns the take.
    ///
    /// # Errors
    ///
    /// Returns a user-readable error when the screen file is missing or the encoder worker failed;
    /// in that case the session is already back in a terminal state.
    pub fn stop(&mut self) -> Result<Option<RecordingResult>, CaptureError> {
        match self.phase {
            RecorderPhase::Idle | RecorderPhase::Preparing | RecorderPhase::Countdown => {
                self.cancel()?;
                return Ok(None);
            }
            RecorderPhase::Stopping | RecorderPhase::Stopped | RecorderPhase::Cancelled => {
                return Ok(None);
            }
            RecorderPhase::Recording | RecorderPhase::Paused => {}
        }

        self.transition(RecorderPhase::Stopping)?;
        self.sync_gate_bookkeeping();
        let (clock, duration) = freeze_clock(self.clock, self.config.clock.now());
        self.clock = clock;
        self.set_timeline_active(false);
        self.detach_phone_camera();
        if let Some(telemetry) = self.telemetry.as_mut() {
            telemetry.set_phase(RecorderPhase::Stopping);
        }
        self.stop_mic();
        if let Err(error) = self.backend.stop() {
            self.warn(format!(
                "The capture source could not be shut down cleanly: {error}"
            ));
        }

        let closed = match self.finish_worker() {
            Ok(closed) => closed,
            Err(error) => {
                self.phase = RecorderPhase::Cancelled;
                self.emit();
                return Err(error);
            }
        };

        let screen = closed
            .iter()
            .find(|entry| entry.kind == AssetKind::Screen)
            .map(|entry| entry.asset.clone())
            .filter(|asset| asset.bytes > 0);
        let Some(screen) = screen else {
            self.phase = RecorderPhase::Cancelled;
            self.emit();
            return Err(missing_screen_error());
        };

        if self.panel_mode == PanelMode::Pip
            && self.options.hud_capture_excluded == Some(false)
            && self.surface != CaptureSurface::Window
            && let Some(rect) = self.hud_mask_rect.lock().ok().and_then(|rect| *rect)
            && let Some(telemetry) = self.telemetry.as_mut()
            && telemetry.pip_rects().is_empty()
        {
            telemetry.sample_hud(rect);
        }

        let pip_rects = if self.panel_mode == PanelMode::Pip {
            self.telemetry
                .as_ref()
                .map(TelemetryRecorder::pip_rects)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let telemetry = self.finish_telemetry();
        let telemetry_file = self.write_telemetry(&telemetry, &screen.id);

        let mut result = RecordingResult {
            id: self.session_id.clone(),
            started_at: self.started_at_epoch,
            duration,
            surface: self.surface,
            panel_mode: self.panel_mode,
            screen,
            webcam: None,
            mic: None,
            system_audio: None,
            telemetry,
            telemetry_file,
            pip_rects,
            warnings: self.take_warnings(),
        };
        for entry in closed {
            match entry.kind {
                AssetKind::Webcam => result.webcam = Some(entry.asset),
                AssetKind::Mic => result.mic = Some(entry.asset),
                AssetKind::SystemAudio => result.system_audio = Some(entry.asset),
                AssetKind::Screen => {}
            }
        }

        self.phase = RecorderPhase::Stopped;
        self.emit();
        Ok(Some(result))
    }

    /// Discards files and returns to idle.
    ///
    /// # Errors
    ///
    /// Returns an error only when the backend refuses to stop; files are still removed.
    pub fn cancel(&mut self) -> Result<(), CaptureError> {
        if matches!(
            self.phase,
            RecorderPhase::Stopped | RecorderPhase::Cancelled
        ) {
            return Ok(());
        }
        self.phase = RecorderPhase::Cancelled;
        self.clock = RecorderClock::idle();
        self.set_timeline_active(false);
        self.detach_phone_camera();
        if let Some(telemetry) = self.telemetry.as_mut() {
            telemetry.set_phase(RecorderPhase::Stopping);
        }
        self.stop_mic();
        let backend_error = self.backend.stop().err();
        self.abort_worker();
        if let Some(telemetry) = self.telemetry.take() {
            let _ = telemetry.finish();
        }
        self.emit();
        match backend_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Returns the current snapshot.
    #[must_use]
    pub fn snapshot(&self) -> &RecordingSnapshot {
        &self.snapshot
    }

    fn begin(&mut self) -> Result<(), CaptureError> {
        if self.phase != RecorderPhase::Countdown {
            return Ok(());
        }
        self.transition(RecorderPhase::Recording)?;
        // Warm the encoder factory before the take clock starts and before
        // any source (backend, system audio, mic) is started below: a cold
        // factory probe must not block the encoder worker while audio is
        // already recording from t = 0. Factories that already warmed up
        // pay a no-op here.
        let Some(encoder) = self.config.encoder.clone() else {
            self.phase = RecorderPhase::Cancelled;
            self.emit();
            return Err(CaptureError::Start {
                message: "video encoding is unavailable. Install the platform capture backend and try again.".to_owned(),
            });
        };
        encoder.prewarm();
        let now = self.config.clock.now();
        self.clock = begin_clock(now);
        self.started_at_epoch = epoch_millis();
        self.gate_synced = false;
        self.telemetry_started = false;
        // Every enabled source must deliver its first frame before written media begins:
        // the gate drops the faster sources' warm-up frames and rebases the take clock to
        // the slowest source's first frame, so all streams start together at t = 0.
        let mut gate_required = vec![AssetKind::Screen];
        if self.options.webcam {
            gate_required.push(AssetKind::Webcam);
        }
        if self.options.system_audio {
            gate_required.push(AssetKind::SystemAudio);
        }
        if self.options.mic && self.config.mic.is_some() {
            gate_required.push(AssetKind::Mic);
        }
        self.timeline = Some(Arc::new(Mutex::new(Timeline::new(
            now,
            Arc::clone(&self.config.clock),
            gate_required,
        ))));

        let media_dir = self.config.media_dir.clone();
        let session_id = self.session_id.clone();
        let warnings = Arc::clone(&self.warnings);
        let screen_size = Arc::clone(&self.screen_size);
        let hud_mask_rect = Arc::clone(&self.hud_mask_rect);
        let mask_hud = self.panel_mode == PanelMode::Pip
            && self.options.hud_capture_excluded == Some(false)
            && self.surface != CaptureSurface::Window;
        let hud_origin = self
            .config
            .hud_mapping
            .map_or(self.config.hud_origin, |mapping| {
                (mapping.origin_x, mapping.origin_y)
            });
        let frame_rate = self.frame_rate();
        let (tx, rx) = sync_channel::<MediaMessage>(MEDIA_CHANNEL_CAPACITY);
        let dropped_video_frames = Arc::new(AtomicU64::new(0));
        let last_drop_warn = Arc::new(Mutex::new(std::time::Instant::now() - DROP_WARN_INTERVAL));
        let join = std::thread::Builder::new()
            .name("ezdit-capture-writer".to_owned())
            .spawn(move || {
                worker_loop(
                    rx,
                    encoder,
                    media_dir,
                    session_id,
                    frame_rate,
                    warnings,
                    screen_size,
                    mask_hud,
                    hud_origin,
                    hud_mask_rect,
                );
            })
            .map_err(|error| CaptureError::Start {
                message: format!("the recording worker could not start: {error}"),
            })?;
        self.worker = Some(WorkerHandle {
            tx: tx.clone(),
            join: Some(join),
        });

        // Telemetry starts before capture so the first pointer event carries a valid timestamp.
        let telemetry = TelemetryRecorder::new(
            self.config.telemetry.take(),
            self.surface,
            self.screen_size
                .lock()
                .ok()
                .and_then(|size| *size)
                .map_or(1920, |size| size.0),
            self.screen_size
                .lock()
                .ok()
                .and_then(|size| *size)
                .map_or(1080, |size| size.1),
            self.config.hud_mapping.unwrap_or(HudRectMapping {
                origin_x: self.config.hud_origin.0,
                origin_y: self.config.hud_origin.1,
                width: 1920.0,
                height: 1080.0,
            }),
        );
        // Telemetry starts when the start gate opens (see `sync_gate_bookkeeping`), with its
        // origin at the gate instant, so input events and written media share the same t = 0
        // instead of the input track carrying the webcam warm-up as a silent offset.
        self.telemetry = Some(telemetry);

        let timeline = self.timeline.clone();
        let sink_dropped = Arc::clone(&dropped_video_frames);
        let sink_last_warn = Arc::clone(&last_drop_warn);
        let sink: FrameSink = Box::new(move |frame| {
            let Some(timeline) = timeline.as_ref() else {
                return;
            };
            let Ok(mut timeline) = timeline.lock() else {
                return;
            };
            if !timeline.active {
                return;
            }
            if !timeline.gate_observe(frame.kind, frame.timestamp) {
                return;
            }
            let mut frame = frame;
            frame.timestamp = timeline.adjust(frame.timestamp);
            // Non-blocking: a lagging encoder drops this frame (counted)
            // rather than stalling capture or buffering without bound.
            try_send_video_frame(&tx, frame, &sink_dropped, &sink_last_warn);
        });

        // The platform backend and (in phone mode) the phone server share one Timeline sink:
        // both call into the same gate/encoder path, so phone frames are indistinguishable
        // from local webcam frames downstream.
        let shared_sink = Arc::new(Mutex::new(sink));
        let backend_sink: FrameSink = {
            let shared = Arc::clone(&shared_sink);
            Box::new(move |frame| {
                if let Ok(mut sink) = shared.lock() {
                    sink(frame);
                }
            })
        };
        let request = self.capture_request();
        if let Err(error) = self.backend.start(&request, backend_sink) {
            self.warn(format!("Screen capture could not start: {error}"));
            self.fail_start();
            return Err(error);
        }

        if self.phone_mode()
            && let Some(server) = self.config.phone_camera.clone()
        {
            let shared = Arc::clone(&shared_sink);
            server.attach(
                Box::new(move |frame| {
                    if let Ok(mut sink) = shared.lock() {
                        sink(frame);
                    }
                }),
                Arc::clone(&self.config.clock),
            );
            if !server.status().connected {
                self.warn(
                    "The phone camera is not connected yet; connect the phone before the countdown ends or the take records the screen only.",
                );
            }
        }

        if self.options.system_audio {
            let audio_sink = self.audio_sink(AssetKind::SystemAudio);
            if let Err(error) = self.backend.start_audio(audio_sink) {
                self.warn(format!(
                    "System audio could not be recorded: {error}. The video keeps recording without it."
                ));
                self.disarm_gate(AssetKind::SystemAudio);
            }
        }

        if self.options.mic {
            if let Some(mut mic) = self.config.mic.take() {
                let sink = self.audio_sink(AssetKind::Mic);
                match mic.start(sink) {
                    Ok(()) => {
                        self.mic = Some(mic);
                        self.mic_started = true;
                    }
                    Err(error) => {
                        self.warn(device_error_message("microphone", &error.to_string()));
                        self.disarm_gate(AssetKind::Mic);
                    }
                }
            } else {
                self.warn("Microphone capture is unavailable. The take records the screen only.");
            }
        }

        self.sync_gate_bookkeeping();
        self.emit();
        Ok(())
    }

    /// Whether this take takes its webcam from the phone server.
    fn phone_mode(&self) -> bool {
        self.options.webcam && is_phone_camera_id(self.options.cam_device_id.as_deref())
    }

    /// Detaches the session sink from the phone server (the server itself keeps running for
    /// the next pairing unless the shell stops it).
    fn detach_phone_camera(&self) {
        if let Some(server) = &self.config.phone_camera {
            server.detach();
        }
    }

    fn audio_sink(&self, kind: AssetKind) -> AudioSink {
        let Some(worker) = self.worker.as_ref() else {
            return Box::new(|_| {});
        };
        let tx = worker.tx.clone();
        let timeline = self.timeline.clone();
        let clock = Arc::clone(&self.config.clock);
        Box::new(move |mut chunk| {
            let Some(timeline) = timeline.as_ref() else {
                return;
            };
            // Gate/timestamp work under the timeline lock, then release it
            // before the send below: the send blocks while the encoder
            // worker is busy (cold encoder creation on the first take), and
            // holding the lock across it would stall every other source's
            // sink — video frames queue behind a lock the audio callback is
            // waiting on the worker to release, stretching the head gap the
            // start gate exists to prevent. Per-kind ordering is preserved:
            // a source invokes this sink from one callback thread at a time.
            let adjusted = {
                let Ok(mut timeline) = timeline.lock() else {
                    return;
                };
                if !timeline.active {
                    return;
                }
                // Preserve the device's own timestamp (system audio's sample-count clock, the
                // macOS/WASAPI device PTS) mapped through the take timeline. Only unstamped
                // chunks (the cpal microphone's `0.0` placeholder) fall back to receipt time,
                // and then to the *first sample* of the block: `now - block_duration`, so a
                // callback that fires late does not shift the block's audio late with it.
                let source = resolve_audio_source_timestamp(&chunk, clock.now());
                if !timeline.gate_observe(kind, source) {
                    return;
                }
                timeline.adjust(source)
            };
            chunk.timestamp = adjusted;
            // Blocking send (unlike video frames): audio must never be
            // dropped silently, so backpressure propagates to the source.
            let _ = tx.send(MediaMessage::Audio { kind, chunk });
        })
    }

    fn finish_worker(&mut self) -> Result<Vec<ClosedAsset>, CaptureError> {
        let Some(worker) = self.worker.take() else {
            return Ok(Vec::new());
        };
        let (tx, rx) = channel();
        if worker.tx.send(MediaMessage::Finish(tx)).is_err() {
            return Err(CaptureError::Write {
                message: "the recording worker stopped before the take was saved.".to_owned(),
            });
        }
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(15))
            .map_err(|_| CaptureError::Write {
                message: "saving the recording timed out. Check the library folder and try again."
                    .to_owned(),
            })?;
        if let Some(join) = worker.join {
            let _ = join.join();
        }
        result
    }

    fn abort_worker(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let (tx, rx) = channel();
        let _ = worker.tx.send(MediaMessage::Abort(tx));
        let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
        if let Some(join) = worker.join {
            let _ = join.join();
        }
    }

    fn finish_telemetry(&mut self) -> crate::TelemetryTrack {
        let size = self.screen_size.lock().ok().and_then(|size| *size);
        let Some(telemetry) = self.telemetry.take() else {
            let (width, height) = size.unwrap_or((1920, 1080));
            return crate::TelemetryTrack::new(ezdit_core::TelemetrySource::Tab, width, height);
        };
        let mut telemetry = telemetry;
        if let Some((width, height)) = size {
            telemetry.set_surface_size(width, height);
        }
        telemetry.finish()
    }

    fn write_telemetry(
        &self,
        track: &crate::TelemetryTrack,
        screen_asset_id: &str,
    ) -> Option<String> {
        let file_name = format!("{}-telemetry.json", self.session_id);
        let path = self.config.media_dir.join(&file_name);
        match serde_json::to_vec(track) {
            Ok(bytes) => match std::fs::write(&path, &bytes) {
                Ok(()) => {
                    // Also write the canonical bundle sidecar (`telemetry/<assetId>.json`)
                    // that storage and the preview loader look for. The media-folder copy
                    // above is kept for take-level consumers; without the canonical copy a
                    // recorded cursor was invisible to preview and export after reload.
                    if let Some(canonical) =
                        canonical_telemetry_path(&self.config.media_dir, screen_asset_id)
                    {
                        if let Some(parent) = canonical.parent()
                            && let Err(error) = std::fs::create_dir_all(parent)
                        {
                            tracing::warn!(%error, "could not create the telemetry directory");
                        } else if let Err(error) = std::fs::write(&canonical, &bytes) {
                            tracing::warn!(%error, "could not save the canonical telemetry sidecar");
                        }
                    }
                    Some(file_name)
                }
                Err(error) => {
                    self.warn(format!(
                        "The telemetry file could not be saved: {error}. Input data stays with the take in memory."
                    ));
                    None
                }
            },
            Err(error) => {
                self.warn(format!("The telemetry data could not be encoded: {error}"));
                None
            }
        }
    }

    fn stop_mic(&mut self) {
        if let Some(mut mic) = self.mic.take()
            && let Err(error) = mic.stop()
        {
            self.warn(format!("The microphone could not be released: {error}"));
        }
        self.mic_started = false;
    }

    /// Drops a failed source from the start gate so the remaining sources can open it.
    fn disarm_gate(&self, kind: AssetKind) {
        if let Some(timeline) = self.timeline.as_ref()
            && let Ok(mut timeline) = timeline.lock()
        {
            timeline.gate_disarm(kind);
        }
    }

    /// Runs the bookkeeping the start gate opening requires, exactly once.
    ///
    /// Opening rebases the take clock to the gate instant (so elapsed and the recorded
    /// duration exclude the warm-up) and starts telemetry with its origin at the same
    /// instant. Called from `tick`, `stop` and the end of `begin`; the gate itself opens
    /// on the capture threads as first frames arrive, and by timeout when a required
    /// source never delivers.
    fn sync_gate_bookkeeping(&mut self) {
        if self.gate_synced {
            return;
        }
        let Some(timeline) = self.timeline.clone() else {
            return;
        };
        let Ok(mut timeline) = timeline.lock() else {
            return;
        };
        let opened_at = match timeline.gate_opened_at() {
            Some(opened) => Some((opened, Vec::new())),
            None => timeline
                .gate_open_timeout(self.config.clock.now())
                .map(|opened| (opened, timeline.gate_missing())),
        };
        let Some((opened_at, missing)) = opened_at else {
            return;
        };
        drop(timeline);
        self.gate_synced = true;
        if self.clock.started_at.is_some() {
            self.clock.started_at = Some(opened_at);
        }
        if !missing.is_empty() {
            let labels: Vec<&str> = missing.iter().map(|kind| kind_label(*kind)).collect();
            self.warn(format!(
                "{} did not start in time; the take keeps recording without it.",
                labels.join(" and ")
            ));
        }
        if self.options.telemetry && !self.telemetry_started {
            self.telemetry_started = true;
            let origin = self.config.clock.instant_at(opened_at);
            let started = self
                .telemetry
                .as_mut()
                .map(|telemetry| telemetry.start(self.started_at_epoch, origin));
            match started {
                Some(Err(error)) => {
                    // Linux input capture needs group membership or evdev access that a
                    // sandboxed or Wayland desktop may not grant. That is a normal
                    // degradation, not something to interrupt a take for: the video and
                    // audio still record cleanly.
                    if cfg!(target_os = "linux") {
                        tracing::debug!(%error, "global input telemetry unavailable; recording without it");
                    } else {
                        self.warn(format!(
                            "Global input telemetry could not start: {error}. Clicks and keystrokes will be missing from this take."
                        ));
                    }
                }
                _ => {
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_phase(self.phase);
                    }
                }
            }
        }
    }

    fn fail_start(&mut self) {
        self.phase = RecorderPhase::Cancelled;
        self.set_timeline_active(false);
        self.detach_phone_camera();
        self.stop_mic();
        let _ = self.backend.stop();
        self.abort_worker();
        if let Some(telemetry) = self.telemetry.take() {
            let _ = telemetry.finish();
        }
        self.emit();
    }

    fn set_timeline_paused(&self, paused: bool) {
        if let Some(timeline) = self.timeline.as_ref()
            && let Ok(mut timeline) = timeline.lock()
        {
            if paused {
                timeline.pause();
            } else {
                timeline.resume();
            }
        }
    }

    fn set_timeline_active(&self, active: bool) {
        if let Some(timeline) = self.timeline.as_ref()
            && let Ok(mut timeline) = timeline.lock()
        {
            if active {
                timeline.active = true;
            } else {
                timeline.deactivate();
            }
        }
    }

    fn transition(&mut self, to: RecorderPhase) -> Result<(), CaptureError> {
        assert_transition(self.phase, to).map_err(transition_error)?;
        self.phase = to;
        Ok(())
    }

    fn warn(&self, message: impl Into<String>) {
        let message = message.into();
        if message.trim().is_empty() {
            return;
        }
        if let Ok(mut warnings) = self.warnings.lock()
            && !warnings.iter().any(|existing| existing == &message)
        {
            warnings.push(message);
        }
    }

    fn take_warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .map(|warnings| warnings.clone())
            .unwrap_or_default()
    }

    fn countdown_seconds(&self) -> f64 {
        self.options
            .countdown_seconds
            .filter(|seconds| seconds.is_finite())
            .unwrap_or(3.0)
            .max(0.0)
    }

    fn countdown_remaining(&self) -> u32 {
        if self.phase != RecorderPhase::Countdown {
            return 0;
        }
        countdown_remaining(
            self.countdown_started_at,
            self.config.clock.now(),
            self.countdown_seconds(),
        )
    }

    fn frame_rate(&self) -> f64 {
        self.options
            .frame_rate
            .filter(|rate| rate.is_finite())
            .map(|rate| rate.clamp(1.0, 120.0))
            .unwrap_or(60.0)
    }

    fn emit(&mut self) {
        self.snapshot = self.build_snapshot();
        for listener in &mut self.listeners {
            listener(&self.snapshot);
        }
    }

    fn build_snapshot(&self) -> RecordingSnapshot {
        let now = self.config.clock.now();
        let elapsed = match self.phase {
            RecorderPhase::Recording | RecorderPhase::Paused | RecorderPhase::Stopping => {
                elapsed_seconds(self.clock, now)
            }
            _ => 0.0,
        };
        RecordingSnapshot {
            phase: self.phase,
            elapsed,
            countdown: self.countdown_remaining(),
            surface: self.surface,
            panel_mode: self.panel_mode,
            mic_enabled: self.options.mic && self.mic_started,
            cam_enabled: self.options.webcam,
            has_mic: self.mic_started,
            has_webcam: self.options.webcam,
            warnings: self.take_warnings(),
        }
    }
}

impl RecordingController for RecordingSession {
    fn snapshot(&self) -> RecordingSnapshot {
        self.snapshot.clone()
    }

    fn pause(&mut self) {
        Self::pause(self);
    }

    fn resume(&mut self) {
        Self::resume(self);
    }

    fn toggle_pause(&mut self) -> bool {
        Self::toggle_pause(self)
    }

    fn stop(&mut self) -> Result<Option<RecordingResult>, CaptureError> {
        Self::stop(self)
    }

    fn cancel(&mut self) -> Result<(), CaptureError> {
        Self::cancel(self)
    }
}

#[allow(clippy::map_entry, clippy::too_many_arguments)]
fn worker_loop(
    rx: Receiver<MediaMessage>,
    encoder: Arc<dyn EncoderFactory>,
    media_dir: PathBuf,
    session_id: String,
    frame_rate: f64,
    warnings: Arc<Mutex<Vec<String>>>,
    screen_size: Arc<Mutex<Option<(u32, u32)>>>,
    mask_hud: bool,
    hud_origin: (f64, f64),
    hud_mask_rect: Arc<Mutex<Option<HudRect>>>,
) {
    let mut videos: HashMap<AssetKind, VideoPipeline> = HashMap::new();
    let mut audio: HashMap<AssetKind, WavAssetWriter> = HashMap::new();
    let mut audio_specs: HashMap<AssetKind, (u32, u16)> = HashMap::new();

    let warn = |message: String| {
        if let Ok(mut warnings) = warnings.lock()
            && !warnings.iter().any(|existing| existing == &message)
        {
            warnings.push(message);
        }
    };

    loop {
        match rx.recv() {
            Ok(MediaMessage::Video(mut frame)) => {
                let kind = frame.kind;
                if kind == AssetKind::Screen
                    && let Ok(mut size) = screen_size.lock()
                {
                    *size = Some((frame.width, frame.height));
                }
                if mask_hud && kind == AssetKind::Screen {
                    apply_hud_mask(&mut frame, hud_origin, &hud_mask_rect);
                }
                if !videos.contains_key(&kind) {
                    match encoder.video(kind, frame.width, frame.height, frame_rate) {
                        Ok(encoded) => {
                            let spec = encoded.spec().clone();
                            let file_name = format!("{session_id}-{}.mp4", kind_slug(kind));
                            match Mp4AssetWriter::create(&media_dir, &file_name, spec) {
                                Ok(writer) => {
                                    videos.insert(
                                        kind,
                                        VideoPipeline {
                                            encoder: encoded,
                                            writer,
                                            backlog: ChunkBacklog::new(),
                                        },
                                    );
                                }
                                Err(error) => {
                                    warn(format!(
                                        "{} could not be saved: {error}",
                                        kind_label(kind)
                                    ));
                                    continue;
                                }
                            }
                        }
                        Err(error) => {
                            warn(format!(
                                "{} encoder could not start: {error}",
                                kind_label(kind)
                            ));
                            continue;
                        }
                    }
                }
                let Some(pipeline) = videos.get_mut(&kind) else {
                    continue;
                };
                let pts = frame.timestamp;
                match pipeline.encoder.encode(&frame, pts) {
                    Ok(samples) => {
                        for sample in samples {
                            let bytes = sample.data.len() as u64;
                            if pipeline.backlog.enqueue(bytes) {
                                warn(backlog_warning());
                            }
                            if let Err(error) = pipeline.writer.write(sample) {
                                warn(format!("{} could not be saved: {error}", kind_label(kind)));
                                break;
                            }
                            let _ = pipeline.backlog.settle(bytes);
                        }
                    }
                    Err(error) => {
                        warn(format!(
                            "{} hit an encoder error: {error}",
                            kind_label(kind)
                        ));
                    }
                }
            }
            Ok(MediaMessage::Audio { kind, chunk }) => {
                if !audio.contains_key(&kind) {
                    let sample_rate = chunk.sample_rate.max(1);
                    let channels = chunk.channels.max(1);
                    let file_name = format!("{session_id}-{}.wav", kind_slug(kind));
                    match WavAssetWriter::create(&media_dir, &file_name, sample_rate, channels) {
                        Ok(writer) => {
                            audio.insert(kind, writer);
                            audio_specs.insert(kind, (sample_rate, channels));
                            // Leading-silence padding for the device-open delay (and any
                            // later dropped-block gap) happens inside `write_at` below,
                            // keyed off each chunk's take-relative timestamp.
                        }
                        Err(error) => {
                            warn(format!("{} could not be saved: {error}", kind_label(kind)));
                            continue;
                        }
                    }
                }
                if let Some(writer) = audio.get_mut(&kind)
                    && let Some((sample_rate, channels)) = audio_specs.get(&kind)
                {
                    if chunk.sample_rate != *sample_rate || chunk.channels != *channels {
                        warn(format!(
                            "{} changed format mid-take; the rest of this source is skipped.",
                            kind_label(kind)
                        ));
                        audio.remove(&kind);
                        audio_specs.remove(&kind);
                        continue;
                    }
                    if let Err(error) = writer.write_at(chunk.timestamp, &chunk.samples) {
                        warn(storage_error_message(Some(&error.to_string())));
                        audio.remove(&kind);
                        audio_specs.remove(&kind);
                    }
                }
            }
            Ok(MediaMessage::Finish(reply)) => {
                let mut closed = Vec::new();
                for (kind, mut pipeline) in videos.drain() {
                    match pipeline.encoder.flush() {
                        Ok(samples) => {
                            for sample in samples {
                                if let Err(error) = pipeline.writer.write(sample) {
                                    warn(format!(
                                        "{} could not be saved: {error}",
                                        kind_label(kind)
                                    ));
                                }
                            }
                        }
                        Err(error) => {
                            warn(format!("{} could not flush: {error}", kind_label(kind)));
                        }
                    }
                    match pipeline.writer.finish() {
                        Ok(written) => closed.push(ClosedAsset {
                            kind,
                            asset: RecordedAsset {
                                id: format!("{session_id}-{}", kind_slug(kind)),
                                kind,
                                mime_type: "video/mp4".to_owned(),
                                file_name: written.file_name,
                                bytes: written.bytes,
                                duration: written.duration,
                                start_offset: written.start_offset,
                                width: written.width,
                                height: written.height,
                                // Video files are silent until finalisation muxes the paired
                                // WAV in, which flips this flag on the finished take.
                                has_audio: false,
                            },
                        }),
                        Err(error) => warn(format!(
                            "{} could not be finalised: {error}",
                            kind_label(kind)
                        )),
                    }
                }
                for (kind, writer) in audio.drain() {
                    match writer.finish() {
                        Ok(written) => closed.push(ClosedAsset {
                            kind,
                            asset: RecordedAsset {
                                id: format!("{session_id}-{}", kind_slug(kind)),
                                kind,
                                mime_type: "audio/wav".to_owned(),
                                file_name: written.file_name,
                                bytes: written.bytes,
                                duration: written.duration,
                                start_offset: written.start_offset,
                                width: None,
                                height: None,
                                has_audio: true,
                            },
                        }),
                        Err(error) => warn(format!(
                            "{} could not be finalised: {error}",
                            kind_label(kind)
                        )),
                    }
                }
                let _ = reply.send(Ok(closed));
                break;
            }
            Ok(MediaMessage::Abort(reply)) => {
                for (_, mut pipeline) in videos.drain() {
                    pipeline.writer.abort();
                }
                for (_, mut writer) in audio.drain() {
                    writer.abort();
                }
                let _ = reply.send(());
                break;
            }
            Err(_) => break,
        }
    }
}

/// The clock-domain timestamp a chunk's first sample belongs to, before take adjustment.
///
/// A positive finite device timestamp wins as-is. An unstamped chunk (`0.0`, the cpal
/// microphone placeholder) is stamped with its first-sample time: receipt time minus the
/// block's own duration.
fn resolve_audio_source_timestamp(chunk: &CapturedAudio, receipt: f64) -> f64 {
    if chunk.timestamp.is_finite() && chunk.timestamp > 0.0 {
        return chunk.timestamp;
    }
    let frames = if chunk.sample_rate > 0 && chunk.channels > 0 {
        (chunk.samples.len() / usize::from(chunk.channels)) as f64
    } else {
        0.0
    };
    let block = frames / f64::from(chunk.sample_rate.max(1));
    receipt - block
}

/// Erases the burned-in native cursor around a detected tip with a tight silhouette mask.
///
/// The tip is the cursor hotspot. Only pixels inside the (slightly dilated) arrow/pointer/
/// text silhouette are replaced, inpainted from the clean pixels immediately around them;
/// the rest of the bounding box — text, borders, buttons under the cursor — stays
/// pixel-exact. The previous implementation border-interpolated the whole 32–72 px square,
/// which left a blurry smudge square travelling with the cursor and smeared whatever UI
/// happened to be under it (worst at clicks and inside zoomed areas, where the smudge is
/// magnified). The silhouette covers roughly a third of that square.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn erase_native_cursor_rgba(
    rgba: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    tip_x: f64,
    tip_y: f64,
) {
    erase_native_cursor_masked(
        rgba,
        frame_width,
        frame_height,
        tip_x,
        tip_y,
        ezdit_core::CursorShape::Arrow,
        0.04,
        0.04,
        32.0,
    );
}

/// Erases the native cursor of `shape` at `sprite_px` full-resolution pixels, inpainting
/// only the dilated silhouette from its immediate clean neighbours (layer-by-layer
/// diffusion, so horizontal/vertical strokes crossing the glyph fade over the glyph width
/// only instead of being smeared across a square).
#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn erase_native_cursor_masked(
    rgba: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    tip_x: f64,
    tip_y: f64,
    shape: ezdit_core::CursorShape,
    hotspot_x: f64,
    hotspot_y: f64,
    sprite_px: f64,
) {
    erase_native_cursor_masked_temporal(
        rgba,
        None,
        frame_width,
        frame_height,
        tip_x,
        tip_y,
        shape,
        hotspot_x,
        hotspot_y,
        sprite_px,
    );
}

/// Erases with an explicit glyph mask (`glyph_w`×`glyph_h`, already at destination
/// size, non-zero = erase) instead of a built-in silhouette — the exact theme
/// alpha of the matched Xcursor shape. `sprite_w`/`sprite_h` are the glyph's
/// full-resolution size for hotspot placement.
#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn erase_native_cursor_with_mask_temporal(
    rgba: &mut [u8],
    previous: Option<&[u8]>,
    frame_width: u32,
    frame_height: u32,
    tip_x: f64,
    tip_y: f64,
    glyph: &[u8],
    glyph_w: usize,
    glyph_h: usize,
    hotspot_x: f64,
    hotspot_y: f64,
    sprite_w: f64,
    sprite_h: f64,
) {
    erase_with_glyph(
        rgba,
        previous,
        frame_width,
        frame_height,
        tip_x,
        tip_y,
        glyph,
        glyph_w,
        glyph_h,
        hotspot_x,
        hotspot_y,
        sprite_w,
        sprite_h,
    );
}

/// Like [`erase_native_cursor_masked`], but when `previous` (the last forwarded, already
/// erased frame) matches the current frame around the cursor, the exact clean pixels from
/// it are restored under the silhouette — a stroke or glyph edge under the cursor comes
/// back sharp instead of diffused. Any real scene change around the cursor (scroll, video)
/// fails the ring check and falls back to diffusion, so stale pixels never ghost through.
#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn erase_native_cursor_masked_temporal(
    rgba: &mut [u8],
    previous: Option<&[u8]>,
    frame_width: u32,
    frame_height: u32,
    tip_x: f64,
    tip_y: f64,
    shape: ezdit_core::CursorShape,
    hotspot_x: f64,
    hotspot_y: f64,
    sprite_px: f64,
) {
    if !sprite_px.is_finite() {
        return;
    }
    let size = sprite_px.clamp(8.0, 160.0).round() as usize;
    let glyph = ezdit_telemetry::build_cursor_mask(shape, size);
    erase_with_glyph(
        rgba,
        previous,
        frame_width,
        frame_height,
        tip_x,
        tip_y,
        &glyph,
        size,
        size,
        hotspot_x,
        hotspot_y,
        sprite_px,
        sprite_px,
    );
}

/// Shared masked-erase core: dilate `glyph` by 2 px, restore exact pixels from
/// `previous` when the surround is static, otherwise diffusion-inpaint.
#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
fn erase_with_glyph(
    rgba: &mut [u8],
    previous: Option<&[u8]>,
    frame_width: u32,
    frame_height: u32,
    tip_x: f64,
    tip_y: f64,
    glyph: &[u8],
    glyph_w: usize,
    glyph_h: usize,
    hotspot_x: f64,
    hotspot_y: f64,
    sprite_w: f64,
    sprite_h: f64,
) {
    const DILATE: i64 = 2;
    if !tip_x.is_finite()
        || !tip_y.is_finite()
        || !sprite_w.is_finite()
        || !sprite_h.is_finite()
        || !hotspot_x.is_finite()
        || !hotspot_y.is_finite()
        || glyph_w == 0
        || glyph_h == 0
        || glyph.len() < glyph_w * glyph_h
    {
        return;
    }
    let fw = frame_width as usize;
    let fh = frame_height as usize;
    if fw == 0 || fh == 0 || rgba.len() < fw * fh * 4 {
        return;
    }
    let sprite_w = sprite_w.clamp(8.0, 160.0);
    let sprite_h = sprite_h.clamp(8.0, 160.0);
    let origin_x = tip_x - hotspot_x * sprite_w;
    let origin_y = tip_y - hotspot_y * sprite_h;
    let bx0 = (origin_x.floor() as i64 - DILATE).clamp(0, fw as i64) as usize;
    let by0 = (origin_y.floor() as i64 - DILATE).clamp(0, fh as i64) as usize;
    let bx1 =
        (origin_x.ceil() as i64 + sprite_w.round() as i64 + DILATE).clamp(0, fw as i64) as usize;
    let by1 =
        (origin_y.ceil() as i64 + sprite_h.round() as i64 + DILATE).clamp(0, fh as i64) as usize;
    if bx0 >= bx1 || by0 >= by1 {
        return;
    }
    let bw = bx1 - bx0;
    let bh = by1 - by0;

    // Dilated silhouette over the bounding box. Dilation covers anti-aliased fringes and
    // the 1–2 px outline-thickness difference between cursor themes.
    let mut mask = vec![false; bw * bh];
    let ox = origin_x.round() as i64;
    let oy = origin_y.round() as i64;
    for sy in 0..glyph_h as i64 {
        for sx in 0..glyph_w as i64 {
            if glyph[sy as usize * glyph_w + sx as usize] == 0 {
                continue;
            }
            for dy in -DILATE..=DILATE {
                for dx in -DILATE..=DILATE {
                    let px = ox + sx + dx;
                    let py = oy + sy + dy;
                    if px >= bx0 as i64 && px < bx1 as i64 && py >= by0 as i64 && py < by1 as i64 {
                        mask[(py as usize - by0) * bw + (px as usize - bx0)] = true;
                    }
                }
            }
        }
    }
    if !mask.iter().any(|inside| *inside) {
        return;
    }

    if let Some(previous) = previous.filter(|previous| previous.len() >= fw * fh * 4) {
        let mut ring = 0_usize;
        let mut mismatch = 0_usize;
        for py in by0..by1 {
            for px in bx0..bx1 {
                if mask[(py - by0) * bw + (px - bx0)] {
                    continue;
                }
                ring += 1;
                let index = (py * fw + px) * 4;
                let drift = (0..4)
                    .map(|c| rgba[index + c].abs_diff(previous[index + c]))
                    .max()
                    .unwrap_or(0);
                if drift > 8 {
                    mismatch += 1;
                }
            }
        }
        if ring > 0 && mismatch * 50 <= ring {
            for py in by0..by1 {
                for px in bx0..bx1 {
                    if mask[(py - by0) * bw + (px - bx0)] {
                        let index = (py * fw + px) * 4;
                        rgba[index..index + 4].copy_from_slice(&previous[index..index + 4]);
                    }
                }
            }
            return;
        }
    }

    // Diffusion inpainting inside the bounding box: clean pixels are the seeds, masked
    // pixels fill layer by layer from the average of their already-filled neighbours
    // (snapshot per layer, so the fill does not streak in the scan direction).
    let mut work = vec![0_u8; bw * bh * 4];
    for py in by0..by1 {
        let src = (py * fw + bx0) * 4;
        let dst = ((py - by0) * bw) * 4;
        work[dst..dst + bw * 4].copy_from_slice(&rgba[src..src + bw * 4]);
    }
    let mut filled = vec![false; bw * bh];
    for (index, slot) in filled.iter_mut().enumerate() {
        *slot = !mask[index];
    }
    let mut remaining = mask.iter().filter(|inside| **inside).count();
    while remaining > 0 {
        let mut updates: Vec<(usize, [u8; 4])> = Vec::new();
        for py in 0..bh {
            for px in 0..bw {
                let index = py * bw + px;
                if filled[index] {
                    continue;
                }
                let mut acc = [0_u32; 4];
                let mut neighbours = 0_u32;
                for (nx, ny) in [
                    (px.wrapping_sub(1), py),
                    (px + 1, py),
                    (px, py.wrapping_sub(1)),
                    (px, py + 1),
                ] {
                    if nx >= bw || ny >= bh || !filled[ny * bw + nx] {
                        continue;
                    }
                    neighbours += 1;
                    for c in 0..4 {
                        acc[c] += u32::from(work[(ny * bw + nx) * 4 + c]);
                    }
                }
                if neighbours > 0 {
                    updates.push((
                        index,
                        [
                            acc[0].checked_div(neighbours).unwrap_or(0) as u8,
                            acc[1].checked_div(neighbours).unwrap_or(0) as u8,
                            acc[2].checked_div(neighbours).unwrap_or(0) as u8,
                            acc[3].checked_div(neighbours).unwrap_or(0) as u8,
                        ],
                    ));
                }
            }
        }
        if updates.is_empty() {
            break;
        }
        remaining -= updates.len();
        for (index, pixel) in updates {
            work[index * 4..index * 4 + 4].copy_from_slice(&pixel);
            filled[index] = true;
        }
    }
    for py in by0..by1 {
        for px in bx0..bx1 {
            if mask[(py - by0) * bw + (px - bx0)] {
                let dst = (py * fw + px) * 4;
                let src = ((py - by0) * bw + (px - bx0)) * 4;
                rgba[dst..dst + 4].copy_from_slice(&work[src..src + 4]);
            }
        }
    }
}

fn kind_slug(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Screen => "screen",
        AssetKind::Webcam => "webcam",
        AssetKind::Mic => "mic",
        AssetKind::SystemAudio => "system-audio",
    }
}

fn kind_label(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Screen => "Screen recording",
        AssetKind::Webcam => "Camera recording",
        AssetKind::Mic => "Microphone recording",
        AssetKind::SystemAudio => "System audio recording",
    }
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn make_session_id(prefix: &str) -> String {
    let sanitized: String = prefix
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || *character == '-' || *character == '_'
        })
        .collect();
    let prefix = if sanitized.is_empty() {
        "rec".to_owned()
    } else {
        sanitized
    };
    let stamp = epoch_millis();
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{prefix}-{stamp:x}-{counter:04x}")
}

/// A helper for tests and the settings preview: positions the HUD bottom-right.
#[must_use]
pub fn default_hud_position(width: f64, height: f64, mapping: HudRectMapping) -> (f64, f64) {
    hud_position(width, height, mapping, 24.0)
}

/// Returns `true` when a platform-reported HUD rectangle is usable.
#[must_use]
pub fn hud_rect_is_usable(width: f64, height: f64, mapping: HudRectMapping) -> bool {
    !is_tiled_hud_size(width, height) && is_plausible_hud_rect(width, height, mapping)
}

fn apply_hud_mask(
    frame: &mut CapturedFrame,
    hud_origin: (f64, f64),
    hud_mask_rect: &Arc<Mutex<Option<HudRect>>>,
) {
    let mapping = HudRectMapping {
        origin_x: hud_origin.0,
        origin_y: hud_origin.1,
        width: f64::from(frame.width),
        height: f64::from(frame.height),
    };
    let rect = match hud_mask_rect.lock() {
        Ok(mut slot) => {
            if let Some(existing) = *slot {
                existing
            } else {
                let (x, y) = default_hud_position(HUD_WIDTH, HUD_HEIGHT, mapping);
                let derived = HudRect {
                    t: frame.timestamp,
                    x,
                    y,
                    w: HUD_WIDTH,
                    h: HUD_HEIGHT,
                    space: HudRectSpace::Screen,
                    collapsed: false,
                };
                *slot = Some(derived);
                derived
            }
        }
        Err(_) => return,
    };
    if !is_plausible_hud_rect(rect.w, rect.h, mapping) {
        return;
    }
    mask_hud_rect_rgba(
        &mut frame.rgba,
        frame.width,
        frame.height,
        rect.x - hud_origin.0,
        rect.y - hud_origin.1,
        rect.w,
        rect.h,
    );
}

/// Replaces pixels inside `[rect_x, rect_x + rect_w) x [rect_y, rect_y + rect_h)` with a smooth
/// 4-edge border interpolation from the clean pixels immediately outside the rectangle.
pub(crate) fn mask_hud_rect_rgba(
    rgba: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    rect_x: f64,
    rect_y: f64,
    rect_w: f64,
    rect_h: f64,
) {
    let fw = frame_width as usize;
    let fh = frame_height as usize;
    if fw == 0 || fh == 0 || rgba.len() < fw * fh * 4 {
        return;
    }
    if !rect_x.is_finite()
        || !rect_y.is_finite()
        || !rect_w.is_finite()
        || !rect_h.is_finite()
        || rect_w <= 0.0
        || rect_h <= 0.0
    {
        return;
    }
    let x0 = (rect_x.floor().max(0.0) as usize).min(fw);
    let y0 = (rect_y.floor().max(0.0) as usize).min(fh);
    let x1 = ((rect_x + rect_w).ceil().max(0.0) as usize).min(fw);
    let y1 = ((rect_y + rect_h).ceil().max(0.0) as usize).min(fh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let has_top = y0 > 0;
    let has_bottom = y1 < fh;
    let has_left = x0 > 0;
    let has_right = x1 < fw;
    if !has_top && !has_bottom && !has_left && !has_right {
        return;
    }

    let rw = (x1 - x0) as u32;
    let rh = (y1 - y0) as u32;
    let top_row = if has_top { y0 - 1 } else { 0 };
    let bottom_row = if has_bottom { y1 } else { 0 };
    let left_col = if has_left { x0 - 1 } else { 0 };
    let right_col = if has_right { x1 } else { 0 };

    // Read only from clean border pixels outside [x0..x1, y0..y1], so mutating pixels inside
    // [x0..x1, y0..y1] in-place never feeds back into the interpolation.
    for py in y0..y1 {
        let dy = (py - y0) as u32;
        let wt = if has_top { (rh - dy) * rw } else { 0 };
        let wb = if has_bottom { (dy + 1) * rw } else { 0 };
        let left_idx = (py * fw + left_col) * 4;
        let right_idx = (py * fw + right_col) * 4;

        for px in x0..x1 {
            let dx = (px - x0) as u32;
            let wl = if has_left { (rw - dx) * rh } else { 0 };
            let wr = if has_right { (dx + 1) * rh } else { 0 };
            let w_sum = wt + wb + wl + wr;
            if w_sum == 0 {
                continue;
            }

            let top_idx = (top_row * fw + px) * 4;
            let bottom_idx = (bottom_row * fw + px) * 4;
            let dst_idx = (py * fw + px) * 4;

            for c in 0..4 {
                let mut acc = 0_u32;
                if has_top {
                    acc += u32::from(rgba[top_idx + c]) * wt;
                }
                if has_bottom {
                    acc += u32::from(rgba[bottom_idx + c]) * wb;
                }
                if has_left {
                    acc += u32::from(rgba[left_idx + c]) * wl;
                }
                if has_right {
                    acc += u32::from(rgba[right_idx + c]) * wr;
                }
                rgba[dst_idx + c] = ((acc + w_sum / 2) / w_sum) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ManualClock;
    use crate::{CaptureSurfaceInfo, TelemetryTrack};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn captured_frame(timestamp: f64) -> CapturedFrame {
        CapturedFrame {
            timestamp,
            kind: AssetKind::Screen,
            width: 2,
            height: 2,
            rgba: vec![0; 16],
        }
    }

    #[test]
    fn bounded_channel_drops_video_frames_under_backpressure() {
        // A channel that nobody drains: the first CAPACITY frames queue and
        // every further frame must be dropped and counted, never buffered.
        let (tx, rx) = sync_channel::<MediaMessage>(MEDIA_CHANNEL_CAPACITY);
        let dropped = AtomicU64::new(0);
        let last_warn = Mutex::new(std::time::Instant::now() - DROP_WARN_INTERVAL);

        let capacity = MEDIA_CHANNEL_CAPACITY;
        for index in 0..capacity {
            assert!(try_send_video_frame(
                &tx,
                captured_frame(index as f64),
                &dropped,
                &last_warn
            ));
        }
        for index in 0..7 {
            assert!(!try_send_video_frame(
                &tx,
                captured_frame((capacity + index) as f64),
                &dropped,
                &last_warn
            ));
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 7);

        // Draining one slot lets the next frame in without dropping.
        let drained = rx.recv().expect("queued frame");
        assert!(matches!(drained, MediaMessage::Video(_)));
        assert!(try_send_video_frame(
            &tx,
            captured_frame(99.0),
            &dropped,
            &last_warn
        ));
        assert_eq!(dropped.load(Ordering::Relaxed), 7);

        // A disconnected worker reports failure without counting a drop.
        drop(rx);
        assert!(!try_send_video_frame(
            &tx,
            captured_frame(100.0),
            &dropped,
            &last_warn
        ));
        assert_eq!(dropped.load(Ordering::Relaxed), 7);
    }

    struct FakeBackend {
        started: Arc<AtomicBool>,
        prepared: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        sink: Arc<Mutex<Option<FrameSink>>>,
        audio: Arc<Mutex<Option<AudioSink>>>,
        fail: bool,
        cancel_prepare: bool,
    }

    impl CaptureBackend for FakeBackend {
        fn surfaces(&self) -> Result<Vec<CaptureSurfaceInfo>, CaptureError> {
            Ok(Vec::new())
        }

        fn prepare(&mut self, _request: &CaptureRequest) -> Result<(), CaptureError> {
            if self.cancel_prepare {
                return Err(CaptureError::Cancelled);
            }
            self.prepared.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn start(
            &mut self,
            _request: &CaptureRequest,
            sink: FrameSink,
        ) -> Result<(), CaptureError> {
            if self.fail {
                return Err(CaptureError::Permission {
                    message: "screen recording was blocked.".to_owned(),
                });
            }
            self.started.store(true, Ordering::SeqCst);
            if let Ok(mut slot) = self.sink.lock() {
                *slot = Some(sink);
            }
            Ok(())
        }

        fn stop(&mut self) -> Result<(), CaptureError> {
            self.stopped.store(true, Ordering::SeqCst);
            if let Ok(mut slot) = self.sink.lock() {
                *slot = None;
            }
            if let Ok(mut slot) = self.audio.lock() {
                *slot = None;
            }
            Ok(())
        }

        fn start_audio(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
            if let Ok(mut slot) = self.audio.lock() {
                *slot = Some(sink);
            }
            Ok(())
        }
    }

    struct FakeEncoder {
        spec: VideoSpec,
    }

    impl VideoEncoder for FakeEncoder {
        fn spec(&self) -> &VideoSpec {
            &self.spec
        }

        fn encode(
            &mut self,
            frame: &CapturedFrame,
            pts: f64,
        ) -> Result<Vec<EncodedSample>, CaptureError> {
            Ok(vec![EncodedSample {
                timestamp: pts,
                duration: 1.0 / 30.0,
                keyframe: true,
                data: frame.rgba.iter().take(4).copied().collect(),
            }])
        }
    }

    struct FakeEncoderFactory;

    impl EncoderFactory for FakeEncoderFactory {
        fn video(
            &self,
            _kind: AssetKind,
            width: u32,
            height: u32,
            frame_rate: f64,
        ) -> Result<Box<dyn VideoEncoder>, CaptureError> {
            Ok(Box::new(FakeEncoder {
                spec: VideoSpec::new(
                    width.max(2),
                    height.max(2),
                    frame_rate,
                    vec![1, 0x42, 0, 0x1E, 0xFF, 0xE1, 0, 0],
                )
                .map_err(|error| CaptureError::Start {
                    message: error.to_string(),
                })?,
            }))
        }
    }

    struct FakeProvider {
        started: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        active: Arc<AtomicBool>,
        start_error: bool,
    }

    impl TelemetryProvider for FakeProvider {
        fn start(
            &mut self,
            _context: &crate::TelemetryProviderContext,
        ) -> Result<(), CaptureError> {
            if self.start_error {
                return Err(CaptureError::Permission {
                    message: "input monitoring is blocked.".to_owned(),
                });
            }
            self.started.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn set_active(&mut self, active: bool) {
            self.active.store(active, Ordering::SeqCst);
        }

        fn stop(&mut self) -> Result<Option<TelemetryTrack>, CaptureError> {
            self.stopped.store(true, Ordering::SeqCst);
            let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1920, 1080);
            track.events.push(ezdit_core::TelemetryEvent::Move {
                t: 0.5,
                x: 0.25,
                y: 0.75,
            });
            Ok(Some(track))
        }
    }

    struct Env {
        dir: PathBuf,
        clock: Arc<ManualClock>,
        started: Arc<AtomicBool>,
        prepared: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        sink: Arc<Mutex<Option<FrameSink>>>,
        provider_started: Arc<AtomicBool>,
        provider_stopped: Arc<AtomicBool>,
        provider_active: Arc<AtomicBool>,
    }

    fn env(label: &str) -> Env {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("ezdit-session-{label}-{stamp}"));
        let clock = Arc::new(ManualClock::new(100.0));
        Env {
            dir,
            clock,
            started: Arc::new(AtomicBool::new(false)),
            prepared: Arc::new(AtomicBool::new(false)),
            stopped: Arc::new(AtomicBool::new(false)),
            sink: Arc::new(Mutex::new(None)),
            provider_started: Arc::new(AtomicBool::new(false)),
            provider_stopped: Arc::new(AtomicBool::new(false)),
            provider_active: Arc::new(AtomicBool::new(true)),
        }
    }

    fn session(env: &Env, fail_backend: bool, telemetry_error: bool) -> RecordingSession {
        session_with_picker(env, fail_backend, telemetry_error, false)
    }

    fn session_with_picker(
        env: &Env,
        fail_backend: bool,
        telemetry_error: bool,
        cancel_prepare: bool,
    ) -> RecordingSession {
        let backend = FakeBackend {
            started: Arc::clone(&env.started),
            prepared: Arc::clone(&env.prepared),
            stopped: Arc::clone(&env.stopped),
            sink: Arc::clone(&env.sink),
            audio: Arc::new(Mutex::new(None)),
            fail: fail_backend,
            cancel_prepare,
        };
        let provider = FakeProvider {
            started: Arc::clone(&env.provider_started),
            stopped: Arc::clone(&env.provider_stopped),
            active: Arc::clone(&env.provider_active),
            start_error: telemetry_error,
        };
        let config = SessionConfig::new(&env.dir)
            .with_session_id("rec-test")
            .with_clock(Arc::clone(&env.clock) as Arc<dyn Clock>)
            .with_encoder(Arc::new(FakeEncoderFactory))
            .with_telemetry(Box::new(provider));
        RecordingSession::new(Box::new(backend), config)
    }

    fn options() -> RecordingOptions {
        RecordingOptions {
            webcam: false,
            mic: false,
            system_audio: false,
            countdown_seconds: Some(3.0),
            floating_panel: Some(false),
            ..RecordingOptions::default()
        }
    }

    #[test]
    fn session_starts_idle() {
        let env = env("idle");
        let session = session(&env, false, false);
        assert_eq!(session.snapshot().phase, RecorderPhase::Idle);
    }

    #[test]
    fn countdown_then_recording_then_paused_then_stopped() {
        let env = env("states");
        let mut session = session(&env, false, false);
        session.start(&options()).expect("start");
        assert_eq!(session.snapshot().phase, RecorderPhase::Countdown);
        assert_eq!(session.snapshot().countdown, 3);

        env.clock.advance(3.1);
        session.tick().expect("tick");
        assert_eq!(session.snapshot().phase, RecorderPhase::Recording);
        assert!(env.started.load(Ordering::SeqCst));
        // Telemetry starts when the start gate opens (first frame), not at arm time.
        assert!(!env.provider_started.load(Ordering::SeqCst));
        if let Some(sink) = env.sink.lock().expect("sink").as_mut() {
            sink(CapturedFrame {
                timestamp: env.clock.now(),
                width: 64,
                height: 36,
                kind: AssetKind::Screen,
                rgba: vec![1, 2, 3, 4],
            });
        }
        session.tick().expect("tick");
        assert!(env.provider_started.load(Ordering::SeqCst));

        env.clock.advance(2.0);
        assert!(session.toggle_pause());
        assert_eq!(session.snapshot().phase, RecorderPhase::Paused);
        assert!(!env.provider_active.load(Ordering::SeqCst));

        env.clock.advance(10.0);
        session.resume();
        assert_eq!(session.snapshot().phase, RecorderPhase::Recording);
        assert!(env.provider_active.load(Ordering::SeqCst));
        env.clock.advance(1.0);
        session.tick().expect("tick");
        assert!((session.snapshot().elapsed - 3.0).abs() < 1e-6);

        session.cancel().expect("cancel");
        assert_eq!(session.snapshot().phase, RecorderPhase::Cancelled);
        assert!(env.stopped.load(Ordering::SeqCst));
        assert!(env.provider_stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn stop_writes_assets_telemetry_and_hud_rects() {
        let env = env("take");
        let mut session = session(&env, false, false);
        let options = RecordingOptions {
            countdown_seconds: Some(0.0),
            ..options()
        };
        session.start(&options).expect("start");
        assert_eq!(session.snapshot().phase, RecorderPhase::Recording);

        // Push frames through the backend sink, as a real capture thread would.
        for index in 0..3_u8 {
            let mut guard = env.sink.lock().expect("sink lock");
            if let Some(sink) = guard.as_mut() {
                sink(CapturedFrame {
                    timestamp: env.clock.now(),
                    width: 64,
                    height: 36,
                    kind: AssetKind::Screen,
                    rgba: vec![index, 2, 3, 4],
                });
            }
        }
        session.sample_hud(HudRect {
            t: 0.0,
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 44.0,
            space: crate::telemetry_recorder::HudRectSpace::Screen,
            collapsed: true,
        });
        env.clock.advance(2.0);
        let result = session.stop().expect("stop").expect("take");
        assert_eq!(session.snapshot().phase, RecorderPhase::Stopped);
        assert!(result.duration > 1.9);
        assert_eq!(result.id, "rec-test");
        assert_eq!(result.telemetry.events.len(), 1);
        assert!(result.telemetry.hud_rects.is_some());
        assert_eq!(
            result.telemetry_file.as_deref(),
            Some("rec-test-telemetry.json")
        );
        assert!(env.dir.join("rec-test-telemetry.json").exists());
        let _ = std::fs::remove_dir_all(&env.dir);
    }

    #[test]
    fn canonical_telemetry_path_requires_the_bundle_media_layout() {
        let bundle = PathBuf::from("/tmp/Project.ezdit");
        assert_eq!(
            canonical_telemetry_path(&bundle.join("media"), "rec-1-screen"),
            Some(bundle.join("telemetry").join("rec-1-screen.json"))
        );
        assert_eq!(
            canonical_telemetry_path(&bundle.join("elsewhere"), "rec-1-screen"),
            None
        );
        assert_eq!(
            canonical_telemetry_path(PathBuf::from("media").as_path(), "x"),
            Some(PathBuf::from("telemetry").join("x.json"))
        );
    }

    #[test]
    fn capture_is_prepared_before_the_countdown_starts() {
        let env = env("prepare-first");
        let mut session = session(&env, false, false);
        session.start(&options()).expect("start");
        assert!(
            env.prepared.load(Ordering::SeqCst),
            "the backend picker/stream is ready before the countdown"
        );
        assert!(!env.started.load(Ordering::SeqCst), "capture waits for GO");
        assert_eq!(session.snapshot().phase, RecorderPhase::Countdown);
        assert_eq!(session.snapshot().countdown, 3);
        let _ = std::fs::remove_dir_all(&env.dir);
    }

    #[test]
    fn a_dismissed_picker_returns_to_idle_without_an_error() {
        let env = env("picker-cancel");
        let mut session = session_with_picker(&env, false, false, true);
        let error = session.start(&options()).expect_err("picker cancelled");
        assert!(matches!(error, CaptureError::Cancelled));
        assert_eq!(session.snapshot().phase, RecorderPhase::Idle);
        assert!(!env.started.load(Ordering::SeqCst));
        let _ = std::fs::remove_dir_all(&env.dir);
    }

    #[test]
    fn backend_permission_failure_cancels_the_take() {
        let env = env("denied");
        let mut session = session(&env, true, false);
        let options = RecordingOptions {
            countdown_seconds: Some(0.0),
            ..options()
        };
        let error = session.start(&options).expect_err("start fails");
        assert!(matches!(error, CaptureError::Permission { .. }));
        assert_eq!(session.snapshot().phase, RecorderPhase::Cancelled);
        assert!(env.stopped.load(Ordering::SeqCst));
        let _ = std::fs::remove_dir_all(&env.dir);
    }

    #[test]
    fn telemetry_failure_never_fails_the_take() {
        let env = env("telemetry");
        let mut session = session(&env, false, true);
        let options = RecordingOptions {
            countdown_seconds: Some(0.0),
            ..options()
        };
        session.start(&options).expect("start");
        assert_eq!(session.snapshot().phase, RecorderPhase::Recording);
        // Telemetry starts when the start gate opens on the first captured frame (or its
        // timeout), not when the take is armed: deliver the screen frame that opens it.
        if let Some(sink) = env.sink.lock().expect("sink").as_mut() {
            sink(CapturedFrame {
                timestamp: env.clock.now(),
                width: 64,
                height: 36,
                kind: AssetKind::Screen,
                rgba: vec![1, 2, 3, 4],
            });
        }
        session.tick().expect("tick");
        assert_eq!(
            session.snapshot().phase,
            RecorderPhase::Recording,
            "a telemetry failure never cancels the take"
        );
        // Linux input capture often lacks group/evdev access; that degradation stays quiet so a
        // take is never interrupted by a permission nag. Other platforms keep the warning.
        if cfg!(target_os = "linux") {
            assert!(
                !session
                    .snapshot()
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("telemetry")),
                "Linux input telemetry degrades without a warning"
            );
        } else {
            assert!(
                session
                    .snapshot()
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("telemetry")),
                "the telemetry failure is surfaced as a warning"
            );
        }
        session.cancel().expect("cancel");
        let _ = std::fs::remove_dir_all(&env.dir);
    }

    #[test]
    fn encoder_factory_is_prewarmed_before_any_source_starts() {
        // Regression for the first-take gap: a factory whose first `video`
        // call probes synchronously must be warmed before the backend (and
        // thus the take clock / mic) starts, not on the first forwarded
        // frame while audio is already recording.
        struct PrewarmFactory {
            inner: FakeEncoderFactory,
            backend_started: Arc<AtomicBool>,
            started_at_prewarm: Arc<Mutex<Vec<bool>>>,
        }

        impl EncoderFactory for PrewarmFactory {
            fn prewarm(&self) {
                self.started_at_prewarm
                    .lock()
                    .expect("prewarm log")
                    .push(self.backend_started.load(Ordering::SeqCst));
            }

            fn video(
                &self,
                kind: AssetKind,
                width: u32,
                height: u32,
                frame_rate: f64,
            ) -> Result<Box<dyn VideoEncoder>, CaptureError> {
                self.inner.video(kind, width, height, frame_rate)
            }
        }

        let env = env("prewarm");
        let started_at_prewarm = Arc::new(Mutex::new(Vec::new()));
        let backend = FakeBackend {
            started: Arc::clone(&env.started),
            prepared: Arc::clone(&env.prepared),
            stopped: Arc::clone(&env.stopped),
            sink: Arc::clone(&env.sink),
            audio: Arc::new(Mutex::new(None)),
            fail: false,
            cancel_prepare: false,
        };
        let config = SessionConfig::new(&env.dir)
            .with_session_id("rec-prewarm")
            .with_clock(Arc::clone(&env.clock) as Arc<dyn Clock>)
            .with_encoder(Arc::new(PrewarmFactory {
                inner: FakeEncoderFactory,
                backend_started: Arc::clone(&env.started),
                started_at_prewarm: Arc::clone(&started_at_prewarm),
            }));
        let mut session = RecordingSession::new(Box::new(backend), config);
        let options = RecordingOptions {
            countdown_seconds: Some(0.0),
            ..options()
        };
        session.start(&options).expect("start");

        assert_eq!(
            started_at_prewarm.lock().expect("prewarm log").as_slice(),
            [false],
            "prewarm ran exactly once, before the backend started"
        );
        assert!(env.started.load(Ordering::SeqCst), "backend started after");
        session.cancel().expect("cancel");
        let _ = std::fs::remove_dir_all(&env.dir);
    }

    #[test]
    fn mask_hud_rect_inpaints_pill_without_touching_surroundings() {
        let (w, h) = (640_u32, 360_u32);
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        // Clean desktop background: teal (20, 120, 160, 255).
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[20, 120, 160, 255]);
        }
        // Paint a bright red HUD pill at bottom-right (316..616, 292..336).
        let (rx, ry, rw, rh) = (316_usize, 292_usize, 300_usize, 44_usize);
        for py in ry..(ry + rh) {
            for px in rx..(rx + rw) {
                let idx = (py * w as usize + px) * 4;
                rgba[idx..idx + 4].copy_from_slice(&[240, 20, 20, 255]);
            }
        }

        mask_hud_rect_rgba(&mut rgba, w, h, rx as f64, ry as f64, rw as f64, rh as f64);

        // Every pixel inside the HUD rect now matches the clean teal background.
        for py in ry..(ry + rh) {
            for px in rx..(rx + rw) {
                let idx = (py * w as usize + px) * 4;
                assert_eq!(&rgba[idx..idx + 4], &[20, 120, 160, 255]);
            }
        }
        // Pixels outside remain untouched.
        let outside = ((ry - 1) * w as usize + rx) * 4;
        assert_eq!(&rgba[outside..outside + 4], &[20, 120, 160, 255]);
    }

    #[test]
    fn unstamped_audio_chunks_are_stamped_at_their_first_sample() {
        // The cpal microphone delivers a 0.0 placeholder; the session must stamp the block
        // at receipt minus its own duration, not at receipt time.
        let chunk = CapturedAudio {
            timestamp: 0.0,
            sample_rate: 48_000,
            channels: 1,
            samples: vec![0.0; 480], // 10 ms block
        };
        let source = resolve_audio_source_timestamp(&chunk, 10.0);
        assert!((source - 9.99).abs() < 1e-9, "first-sample stamp {source}");
        // A device-stamped chunk (system audio's sample-count clock) is preserved as-is.
        let stamped = CapturedAudio {
            timestamp: 12.5,
            ..CapturedAudio {
                timestamp: 0.0,
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.0; 4],
            }
        };
        assert_eq!(resolve_audio_source_timestamp(&stamped, 99.0), 12.5);
    }

    #[test]
    fn erase_native_cursor_removes_a_bright_arrow_without_artifacts() {
        let (w, h) = (320_u32, 240_u32);
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[20, 120, 160, 255]);
        }
        // A crisp horizontal stroke (a text underline / list border) crossing the cursor
        // area, then a bright native arrow with a dark outline on top, tip at (100, 80).
        let (tx, ty) = (100_usize, 80_usize);
        for px in (tx - 20)..(tx + 60) {
            let idx = ((ty + 10) * w as usize + px) * 4;
            rgba[idx..idx + 4].copy_from_slice(&[240, 30, 30, 255]);
        }
        let glyph = ezdit_telemetry::build_cursor_mask(ezdit_core::CursorShape::Arrow, 28);
        let mut glyph_pixels = Vec::new();
        for gy in 0..28_usize {
            for gx in 0..28_usize {
                let value = glyph[gy * 28 + gx];
                if value == 0 {
                    continue;
                }
                glyph_pixels.push((tx + gx, ty + gy));
                let idx = ((ty + gy) * w as usize + tx + gx) * 4;
                rgba[idx..idx + 4].copy_from_slice(if value > 128 {
                    &[250, 250, 250, 255]
                } else {
                    &[0, 0, 0, 255]
                });
            }
        }
        let before = rgba.clone();
        erase_native_cursor_rgba(&mut rgba, w, h, tx as f64, ty as f64);
        // Every glyph pixel away from the stroke is back to the clean background, with
        // no bright or black residue.
        for (px, py) in &glyph_pixels {
            let idx = (*py * w as usize + *px) * 4;
            let got = &rgba[idx..idx + 4];
            assert!(
                got != [250, 250, 250, 255] && got != [0, 0, 0, 255],
                "pixel ({px}, {py}) still shows the native cursor: {got:?}"
            );
            if *py < ty + 8 {
                // Above the stroke the diffusion must land back on the exact
                // background; below it, a whisper of the stroke colour inside the
                // glyph is legitimate (the temporal path restores those exactly).
                let near_bg = got
                    .iter()
                    .zip([20_u8, 120, 160, 255])
                    .all(|(got, want)| got.abs_diff(want) <= 8);
                assert!(
                    near_bg,
                    "pixel ({px}, {py}) is not clean background: {got:?}"
                );
            }
        }
        // The stroke survives pixel-exact wherever it lies outside the erasure
        // silhouette (the 32 px arrow mask at the default hotspot, dilated by 2):
        // the old whole-box smear rewrote this entire row segment.
        let erase_mask = ezdit_telemetry::build_cursor_mask(ezdit_core::CursorShape::Arrow, 32);
        let in_silhouette = |px: usize, py: usize| {
            (0..32_usize).any(|my| {
                (0..32_usize).any(|mx| {
                    erase_mask[my * 32 + mx] > 0
                        && (99 + mx).abs_diff(px) <= 2
                        && (79 + my).abs_diff(py) <= 2
                })
            })
        };
        for px in (tx - 20)..(tx + 60) {
            if in_silhouette(px, ty + 10) {
                continue;
            }
            let idx = ((ty + 10) * w as usize + px) * 4;
            assert_eq!(
                &rgba[idx..idx + 4],
                &[240, 30, 30, 255],
                "stroke pixel {px} was smeared by the erase"
            );
        }
        // Pixels beyond the patch box are untouched.
        let far = ((ty + 40) * w as usize + tx) * 4;
        assert_eq!(&rgba[far..far + 4], &before[far..far + 4]);
    }

    #[test]
    fn masked_erase_temporal_restores_the_exact_clean_background() {
        let (w, h) = (320_u32, 240_u32);
        let mut clean = vec![0_u8; (w * h * 4) as usize];
        for pixel in clean.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[20, 120, 160, 255]);
        }
        // A vertical stroke passing under where the cursor will sit.
        for py in 70..140_usize {
            let idx = (py * w as usize + 112) * 4;
            clean[idx..idx + 4].copy_from_slice(&[240, 30, 30, 255]);
        }
        let mut rgba = clean.clone();
        let glyph = ezdit_telemetry::build_cursor_mask(ezdit_core::CursorShape::Arrow, 28);
        for gy in 0..28_usize {
            for gx in 0..28_usize {
                if glyph[gy * 28 + gx] == 0 {
                    continue;
                }
                let idx = ((80 + gy) * w as usize + 100 + gx) * 4;
                rgba[idx..idx + 4].copy_from_slice(&[250, 250, 250, 255]);
            }
        }
        erase_native_cursor_masked_temporal(
            &mut rgba,
            Some(&clean),
            w,
            h,
            100.0,
            80.0,
            ezdit_core::CursorShape::Arrow,
            0.04,
            0.04,
            32.0,
        );
        // The red stroke under the silhouette is restored exactly from the previous
        // erased frame (diffusion alone would have faded it inside the glyph).
        for py in 84..104_usize {
            let idx = (py * w as usize + 112) * 4;
            assert_eq!(
                &rgba[idx..idx + 4],
                &[240, 30, 30, 255],
                "stroke pixel at row {py} was not restored exactly"
            );
        }
        // And a scene change around the cursor rejects the temporal copy: the stale
        // stroke must not ghost through the diffused fill.
        let mut changed = clean.clone();
        for pixel in changed.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[10, 10, 200, 255]);
        }
        // Current frame is the changed scene (blue) with the arrow on top; the previous
        // frame still shows the old scene, so the ring check must fail and diffusion
        // from the blue surround must win over the stale red stroke.
        let mut current = changed.clone();
        for gy in 0..28_usize {
            for gx in 0..28_usize {
                if glyph[gy * 28 + gx] == 0 {
                    continue;
                }
                let idx = ((80 + gy) * w as usize + 100 + gx) * 4;
                current[idx..idx + 4].copy_from_slice(&[250, 250, 250, 255]);
            }
        }
        erase_native_cursor_masked_temporal(
            &mut current,
            Some(&clean),
            w,
            h,
            100.0,
            80.0,
            ezdit_core::CursorShape::Arrow,
            0.04,
            0.04,
            32.0,
        );
        let idx = (90 * w as usize + 112) * 4;
        assert_eq!(
            &current[idx..idx + 4],
            &[10, 10, 200, 255],
            "stale temporal pixel ghosted through after a scene change"
        );
    }

    #[test]
    fn session_masks_hud_rect_only_when_not_capture_excluded() {
        struct CaptureInspectorEncoder {
            spec: VideoSpec,
            last_frame: Arc<Mutex<Option<Vec<u8>>>>,
        }

        impl VideoEncoder for CaptureInspectorEncoder {
            fn spec(&self) -> &VideoSpec {
                &self.spec
            }

            fn encode(
                &mut self,
                frame: &CapturedFrame,
                pts: f64,
            ) -> Result<Vec<EncodedSample>, CaptureError> {
                if let Ok(mut slot) = self.last_frame.lock() {
                    *slot = Some(frame.rgba.clone());
                }
                Ok(vec![EncodedSample {
                    timestamp: pts,
                    duration: 1.0 / 30.0,
                    keyframe: true,
                    data: vec![0, 0, 0, 1],
                }])
            }
        }

        struct CaptureInspectorFactory {
            last_frame: Arc<Mutex<Option<Vec<u8>>>>,
        }

        impl EncoderFactory for CaptureInspectorFactory {
            fn video(
                &self,
                _kind: AssetKind,
                width: u32,
                height: u32,
                frame_rate: f64,
            ) -> Result<Box<dyn VideoEncoder>, CaptureError> {
                Ok(Box::new(CaptureInspectorEncoder {
                    spec: VideoSpec::new(
                        width.max(2),
                        height.max(2),
                        frame_rate,
                        vec![1, 0x42, 0, 0x1E, 0xFF, 0xE1, 0, 0],
                    )
                    .expect("spec"),
                    last_frame: Arc::clone(&self.last_frame),
                }))
            }
        }

        let (fw, fh) = (640_u32, 360_u32);
        let mut frame_rgba = vec![0_u8; (fw * fh * 4) as usize];
        for pixel in frame_rgba.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[30, 80, 140, 255]);
        }
        // Bottom-right default HUD pill: x = 640 - HUD_WIDTH - 24, y = 360 - HUD_HEIGHT - 24.
        let pill_x = (f64::from(fw) - HUD_WIDTH - 24.0) as usize;
        let pill_y = (f64::from(fh) - HUD_HEIGHT - 24.0) as usize;
        let pill_center = ((pill_y + 18) * fw as usize + pill_x + (HUD_WIDTH / 2.0) as usize) * 4;
        for py in pill_y..pill_y + HUD_HEIGHT as usize {
            for px in pill_x..pill_x + HUD_WIDTH as usize {
                let idx = (py * fw as usize + px) * 4;
                frame_rgba[idx..idx + 4].copy_from_slice(&[250, 10, 10, 255]);
            }
        }

        // Case 1: Linux (!capture_excluded) -> HUD rect is masked and recorded in telemetry.
        let env_linux = env("hud-mask-linux");
        let encoded_linux = Arc::new(Mutex::new(None));
        let mut session_linux = RecordingSession::new(
            Box::new(FakeBackend {
                started: Arc::clone(&env_linux.started),
                prepared: Arc::clone(&env_linux.prepared),
                stopped: Arc::clone(&env_linux.stopped),
                sink: Arc::clone(&env_linux.sink),
                audio: Arc::new(Mutex::new(None)),
                fail: false,
                cancel_prepare: false,
            }),
            SessionConfig::new(&env_linux.dir)
                .with_clock(Arc::clone(&env_linux.clock) as Arc<dyn Clock>)
                .with_encoder(Arc::new(CaptureInspectorFactory {
                    last_frame: Arc::clone(&encoded_linux),
                })),
        );
        let linux_options = RecordingOptions {
            countdown_seconds: Some(0.0),
            prefer_surface: Some(CaptureSurface::Monitor),
            floating_panel: Some(true),
            hud_capture_excluded: Some(false),
            ..options()
        };
        session_linux.start(&linux_options).expect("start");
        env_linux.sink.lock().expect("sink").as_mut().expect("sink")(CapturedFrame {
            timestamp: 0.02,
            kind: AssetKind::Screen,
            width: fw,
            height: fh,
            rgba: frame_rgba.clone(),
        });
        let result_linux = session_linux.stop().expect("stop").expect("result");
        let encoded_pixels = encoded_linux
            .lock()
            .expect("frame")
            .clone()
            .expect("encoded");
        assert_eq!(
            &encoded_pixels[pill_center..pill_center + 4],
            &[30, 80, 140, 255],
            "HUD pill must be masked out on Linux when !capture_excluded"
        );
        assert!(
            result_linux.telemetry.hud_rects.is_some(),
            "HUD rect must be recorded in telemetry"
        );
        let _ = std::fs::remove_dir_all(&env_linux.dir);

        // Case 2: Windows/macOS (capture_excluded = true) -> frame is left untouched.
        let env_win = env("hud-mask-win");
        let encoded_win = Arc::new(Mutex::new(None));
        let mut session_win = RecordingSession::new(
            Box::new(FakeBackend {
                started: Arc::clone(&env_win.started),
                prepared: Arc::clone(&env_win.prepared),
                stopped: Arc::clone(&env_win.stopped),
                sink: Arc::clone(&env_win.sink),
                audio: Arc::new(Mutex::new(None)),
                fail: false,
                cancel_prepare: false,
            }),
            SessionConfig::new(&env_win.dir)
                .with_clock(Arc::clone(&env_win.clock) as Arc<dyn Clock>)
                .with_encoder(Arc::new(CaptureInspectorFactory {
                    last_frame: Arc::clone(&encoded_win),
                })),
        );
        let win_options = RecordingOptions {
            countdown_seconds: Some(0.0),
            prefer_surface: Some(CaptureSurface::Monitor),
            floating_panel: Some(true),
            hud_capture_excluded: Some(true),
            ..options()
        };
        session_win.start(&win_options).expect("start");
        env_win.sink.lock().expect("sink").as_mut().expect("sink")(CapturedFrame {
            timestamp: 0.02,
            kind: AssetKind::Screen,
            width: fw,
            height: fh,
            rgba: frame_rgba,
        });
        let _ = session_win.stop().expect("stop").expect("result");
        let encoded_win_pixels = encoded_win.lock().expect("frame").clone().expect("encoded");
        assert_eq!(
            &encoded_win_pixels[pill_center..pill_center + 4],
            &[250, 10, 10, 255],
            "Native capture-excluded platforms must not alter frame pixels"
        );
        let _ = std::fs::remove_dir_all(&env_win.dir);
    }

    #[test]
    fn start_gate_drops_warmup_frames_and_rebases_to_the_last_first_frame() {
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(10.0));
        let mut timeline = Timeline::new(10.0, clock, vec![AssetKind::Screen, AssetKind::Webcam]);
        // The screen is ready immediately, the webcam 0.9 s later: until then nothing flows.
        assert!(!timeline.gate_observe(AssetKind::Screen, 10.1));
        assert!(!timeline.gate_observe(AssetKind::Screen, 10.2));
        assert!(timeline.gate_observe(AssetKind::Webcam, 10.9));
        assert_eq!(timeline.gate_opened_at(), Some(10.9));
        assert!((timeline.adjust(10.9)).abs() < 1e-9);
        assert!((timeline.adjust(11.9) - 1.0).abs() < 1e-9);
        // Once open, every frame flows.
        assert!(timeline.gate_observe(AssetKind::Screen, 11.0));
    }

    #[test]
    fn start_gate_timeout_opens_without_the_missing_source() {
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(10.0));
        let mut timeline = Timeline::new(10.0, clock, vec![AssetKind::Screen, AssetKind::Webcam]);
        assert!(!timeline.gate_observe(AssetKind::Screen, 10.1));
        // Before the deadline the gate stays shut; after it, the take proceeds screen-only.
        assert_eq!(timeline.gate_open_timeout(12.9), None);
        assert_eq!(timeline.gate_open_timeout(13.05), Some(10.1));
        assert_eq!(timeline.gate_missing(), vec![AssetKind::Webcam]);
        assert!(timeline.adjust(10.1).abs() < 1e-9);
    }

    #[test]
    fn start_gate_disarm_opens_with_the_remaining_sources() {
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(10.0));
        let mut timeline = Timeline::new(10.0, clock, vec![AssetKind::Screen, AssetKind::Mic]);
        assert!(!timeline.gate_observe(AssetKind::Screen, 10.1));
        timeline.gate_disarm(AssetKind::Mic);
        assert_eq!(timeline.gate_opened_at(), Some(10.1));
    }

    /// The installed Bibata-Modern-Ice arrow (24 px, thick black outline, hotspot `(5, 1)`)
    /// that the niri capture actually burns into the frames.
    const BIBATA_24: [&str; 24] = [
        "........................",
        ".....XX.................",
        "....XXXXX...............",
        "....X##XXX..............",
        "...XX####XX.............",
        "...XX#####XX............",
        "...XX######XX...........",
        "...XX#######XX..........",
        "...XX########XXX........",
        "...XX#########XXX.......",
        "...XX##########XXX......",
        "...XX###########XXX.....",
        "...XX#############XX....",
        "...XX##############X....",
        "...XX##############XX...",
        "...XX##############X....",
        "...XX########XXXXXXX....",
        "...XX######XXXXXXXX.....",
        "...XX#####XX............",
        "....X####XX.............",
        "....XX##XX..............",
        ".....XXXX...............",
        "......XX................",
        "........................",
    ];

    #[test]
    fn erase_native_cursor_removes_the_installed_bibata_arrow() {
        let (w, h) = (320_u32, 240_u32);
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[24, 18, 36, 255]);
        }
        let (left, top) = (100_usize, 80_usize);
        for (row, line) in BIBATA_24.iter().enumerate() {
            for (col, glyph_pixel) in line.bytes().enumerate() {
                let value = match glyph_pixel {
                    b'#' => [255_u8, 255, 255, 255],
                    b'X' => [0, 0, 0, 255],
                    _ => continue,
                };
                let index = ((top + row) * w as usize + left + col) * 4;
                rgba[index..index + 4].copy_from_slice(&value);
            }
        }
        // Hotspot (5, 1) in the glyph: tip at (105, 81).
        erase_native_cursor_rgba(&mut rgba, w, h, 105.0, 81.0);
        for (row, line) in BIBATA_24.iter().enumerate() {
            for (col, glyph_pixel) in line.bytes().enumerate() {
                if glyph_pixel == b'.' {
                    continue;
                }
                let index = ((top + row) * w as usize + left + col) * 4;
                assert_eq!(
                    &rgba[index..index + 4],
                    &[24, 18, 36, 255],
                    "Bibata pixel ({col}, {row}) survived the erase"
                );
            }
        }
    }

    /// Bibata-style I-beam at 24 px (white fill, black outline), hotspot (12, 12).
    const IBEAM_24: [&str; 24] = [
        "........................",
        "........XXX..XXX........",
        ".......XXXXXXXXXX.......",
        ".......X###XX###X.......",
        ".......XX######XX.......",
        ".......XXXX##XXXX.......",
        ".........XX##XX.........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        "..........X##X..........",
        ".........XX##XX.........",
        ".......XXXX##XXXX.......",
        ".......XX######XX.......",
        ".......X###XX###X.......",
        ".......XXXXXXXXXX.......",
        "........XXX..XXX........",
    ];

    /// Horizontal double-arrow at 24 px, hotspot (12, 12).
    const H_RESIZE_24: [&str; 24] = [
        "........................",
        "........................",
        "........................",
        "........................",
        "........................",
        "....XXXXX......XXXXX....",
        "...X.....X....X.....X...",
        ".XX.XXXX........XXXX.XX.",
        ".X.XXXXXXXXXXXXXXXXXX.X.",
        "X.XX?##?XXXXXXXX?##?XX.X",
        ".XX?####????????####?XX.",
        ".XX##################XX.",
        ".XX##################XX.",
        ".XX?####????????####?XX.",
        "X.XX?##?XXXXXXXX?##?XX.X",
        ".XX.XXXX........XXXX.XX.",
        "...X.....X....X.....X...",
        "....XXXXX......XXXXX....",
        "........................",
        "........................",
        "........................",
        "........................",
        "........................",
        "........................",
    ];

    fn mask_from_art24(art: &[&str; 24]) -> Vec<u8> {
        let mut mask = vec![0_u8; 24 * 24];
        for (row, line) in art.iter().enumerate() {
            for (col, pixel) in line.bytes().enumerate() {
                if pixel != b'.' {
                    mask[row * 24 + col] = 255;
                }
            }
        }
        mask
    }

    fn draw_art24(rgba: &mut [u8], w: u32, art: &[&str; 24], left: usize, top: usize) {
        for (row, line) in art.iter().enumerate() {
            for (col, pixel) in line.bytes().enumerate() {
                let value = match pixel {
                    b'#' | b'?' => [250_u8, 250, 250, 255],
                    b'X' => [0, 0, 0, 255],
                    _ => continue,
                };
                let idx = ((top + row) * w as usize + left + col) * 4;
                rgba[idx..idx + 4].copy_from_slice(&value);
            }
        }
    }

    #[test]
    fn exact_mask_erase_removes_ibeam_and_resize_without_touching_clean_frame() {
        for art in [&IBEAM_24, &H_RESIZE_24] {
            let (w, h) = (320_u32, 240_u32);
            let mut rgba = vec![0_u8; (w * h * 4) as usize];
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&[24, 18, 36, 255]);
            }
            // No false erase: a clean frame is byte-identical after an erase pass.
            let clean = rgba.clone();
            let mask = mask_from_art24(art);
            erase_native_cursor_with_mask_temporal(
                &mut rgba, None, w, h, 112.0, 92.0, &mask, 24, 24, 0.5, 0.5, 24.0, 24.0,
            );
            assert_eq!(rgba, clean, "clean frame must not be altered");

            draw_art24(&mut rgba, w, art, 100, 80);
            erase_native_cursor_with_mask_temporal(
                &mut rgba, None, w, h, 112.0, 92.0, &mask, 24, 24, 0.5, 0.5, 24.0, 24.0,
            );
            for (row, line) in art.iter().enumerate() {
                for (col, pixel) in line.bytes().enumerate() {
                    if pixel == b'.' {
                        continue;
                    }
                    let idx = ((80 + row) * w as usize + 100 + col) * 4;
                    assert_eq!(
                        &rgba[idx..idx + 4],
                        &[24, 18, 36, 255],
                        "glyph pixel ({col}, {row}) survived exact-mask erase"
                    );
                }
            }
        }
    }

    #[test]
    fn synchronized_start_discards_webcam_warmup_and_aligns_all_streams() {
        struct RecordingEncoder {
            spec: VideoSpec,
            seen: Arc<Mutex<Vec<(AssetKind, f64)>>>,
        }

        impl VideoEncoder for RecordingEncoder {
            fn spec(&self) -> &VideoSpec {
                &self.spec
            }

            fn encode(
                &mut self,
                frame: &CapturedFrame,
                pts: f64,
            ) -> Result<Vec<EncodedSample>, CaptureError> {
                self.seen.lock().expect("seen lock").push((frame.kind, pts));
                Ok(vec![EncodedSample {
                    timestamp: pts,
                    duration: 1.0 / 30.0,
                    keyframe: true,
                    data: vec![0, 0, 0, 1],
                }])
            }
        }

        struct RecordingFactory {
            seen: Arc<Mutex<Vec<(AssetKind, f64)>>>,
        }

        impl EncoderFactory for RecordingFactory {
            fn video(
                &self,
                _kind: AssetKind,
                width: u32,
                height: u32,
                frame_rate: f64,
            ) -> Result<Box<dyn VideoEncoder>, CaptureError> {
                Ok(Box::new(RecordingEncoder {
                    spec: VideoSpec::new(
                        width.max(2),
                        height.max(2),
                        frame_rate,
                        vec![1, 0x42, 0, 0x1E, 0xFF, 0xE1, 0, 0],
                    )
                    .map_err(|error| CaptureError::Start {
                        message: error.to_string(),
                    })?,
                    seen: Arc::clone(&self.seen),
                }))
            }
        }

        struct FakeMic {
            slot: Arc<Mutex<Option<AudioSink>>>,
        }

        impl AudioCapture for FakeMic {
            fn start(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
                *self.slot.lock().expect("mic lock") = Some(sink);
                Ok(())
            }

            fn stop(&mut self) -> Result<(), CaptureError> {
                *self.slot.lock().expect("mic lock") = None;
                Ok(())
            }
        }

        let env = env("sync-start");
        let audio_slot: Arc<Mutex<Option<AudioSink>>> = Arc::new(Mutex::new(None));
        let mic_slot: Arc<Mutex<Option<AudioSink>>> = Arc::new(Mutex::new(None));
        let seen: Arc<Mutex<Vec<(AssetKind, f64)>>> = Arc::new(Mutex::new(Vec::new()));
        let mut session = RecordingSession::new(
            Box::new(FakeBackend {
                started: Arc::clone(&env.started),
                prepared: Arc::clone(&env.prepared),
                stopped: Arc::clone(&env.stopped),
                sink: Arc::clone(&env.sink),
                audio: Arc::clone(&audio_slot),
                fail: false,
                cancel_prepare: false,
            }),
            SessionConfig::new(&env.dir)
                .with_session_id("rec-sync")
                .with_clock(Arc::clone(&env.clock) as Arc<dyn Clock>)
                .with_encoder(Arc::new(RecordingFactory {
                    seen: Arc::clone(&seen),
                }))
                .with_mic(Box::new(FakeMic {
                    slot: Arc::clone(&mic_slot),
                })),
        );
        let sync_options = RecordingOptions {
            webcam: true,
            mic: true,
            system_audio: true,
            countdown_seconds: Some(0.0),
            floating_panel: Some(false),
            ..RecordingOptions::default()
        };
        session.start(&sync_options).expect("start");

        let push_frame = |kind: AssetKind, at: f64| {
            let mut guard = env.sink.lock().expect("sink lock");
            if let Some(sink) = guard.as_mut() {
                sink(CapturedFrame {
                    timestamp: at,
                    width: 64,
                    height: 36,
                    kind,
                    rgba: vec![1, 2, 3, 4],
                });
            }
        };
        let push_audio = |slot: &Arc<Mutex<Option<AudioSink>>>, at: f64| {
            let mut guard = slot.lock().expect("audio lock");
            if let Some(sink) = guard.as_mut() {
                sink(CapturedAudio {
                    timestamp: at,
                    sample_rate: 48_000,
                    channels: 1,
                    samples: vec![0.1; 4800],
                });
            }
        };
        let push_all = |at: f64| {
            push_frame(AssetKind::Screen, at);
            push_frame(AssetKind::Webcam, at);
            push_audio(&audio_slot, at);
            push_audio(&mic_slot, at);
        };

        // Warm-up: the screen delivers for 0.8 s and both audio sources start, but the
        // webcam only produces its first frame at t = +0.9 s. Everything before that must
        // be discarded rather than written as junk lead-in.
        for _ in 0..7 {
            env.clock.advance(0.1);
            let now = env.clock.now();
            push_frame(AssetKind::Screen, now);
        }
        env.clock.advance(0.1);
        let now = env.clock.now();
        push_audio(&audio_slot, now);
        push_audio(&mic_slot, now);
        push_frame(AssetKind::Screen, now);
        env.clock.advance(0.1);
        let opened_at = env.clock.now();
        // The webcam's first frame completes the gate here; it is written at t = 0, along
        // with the screen frame and audio blocks the still-running sources deliver next.
        push_frame(AssetKind::Webcam, opened_at);
        push_frame(AssetKind::Screen, opened_at);
        push_audio(&audio_slot, opened_at);
        push_audio(&mic_slot, opened_at);
        for _ in 0..19 {
            env.clock.advance(0.1);
            let now = env.clock.now();
            push_all(now);
            // Pace the synthetic bursts like real-time capture: pushing all
            // rounds instantly would outrun the encoder worker and the
            // bounded channel would (correctly) drop video frames.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        env.clock.advance(0.1);
        session.tick().expect("tick");
        let result = session.stop().expect("stop").expect("take");

        let seen = seen.lock().expect("seen lock");
        let pts_of = |kind: AssetKind| -> Vec<f64> {
            seen.iter()
                .filter(|(seen_kind, _)| *seen_kind == kind)
                .map(|(_, pts)| *pts)
                .collect()
        };
        for kind in [AssetKind::Screen, AssetKind::Webcam] {
            let pts = pts_of(kind);
            assert_eq!(pts.len(), 20, "{kind:?} kept only post-gate frames");
            assert!(pts[0].abs() < 1e-9, "{kind:?} first pts {}", pts[0]);
            assert!(
                (pts[19] - 1.9).abs() < 1e-6,
                "{kind:?} last pts {}",
                pts[19]
            );
            assert!(
                pts.iter().all(|pts| *pts >= 0.0),
                "{kind:?} pts must never go negative"
            );
        }
        assert!(result.screen.start_offset.abs() < 1e-9);
        let webcam = result.webcam.expect("webcam asset");
        assert!(webcam.start_offset.abs() < 1e-9);
        let mic = result.mic.expect("mic asset");
        let system = result.system_audio.expect("system audio asset");
        assert_eq!(mic.start_offset, 0.0);
        assert_eq!(system.start_offset, 0.0);
        for asset in [&result.screen, &webcam, &mic, &system] {
            assert!(
                (asset.duration - 2.0).abs() < 0.02,
                "{:?} duration {}",
                asset.kind,
                asset.duration
            );
        }
        assert!(
            (result.duration - 2.0).abs() < 0.01,
            "take duration {}",
            result.duration
        );
        drop(seen);
        let _ = std::fs::remove_dir_all(&env.dir);
    }
}
