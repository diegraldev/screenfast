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
use crate::state::{
    Clock, RecorderClock, SystemClock, assert_transition, begin_clock, countdown_remaining,
    elapsed_seconds, freeze_clock, pause_clock, resume_clock,
};
use crate::telemetry_recorder::{
    HudRect, HudRectMapping, TelemetryRecorder, hud_position, is_plausible_hud_rect,
    is_tiled_hud_size,
};
use crate::writer::{ChunkBacklog, EncodedSample, Mp4AssetWriter, VideoSpec, WavAssetWriter};
use crate::{
    AssetKind, AudioSink, CaptureBackend, CaptureError, CaptureRequest, CaptureSurface,
    CapturedAudio, CapturedFrame, FrameSink, PanelMode, RecordedAsset, RecorderPhase,
    RecordingController, RecordingOptions, RecordingResult, RecordingSnapshot, TelemetryProvider,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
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
        }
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

struct Timeline {
    start: f64,
    paused_total: f64,
    pause_started: Option<f64>,
    active: bool,
    clock: Arc<dyn Clock>,
}

impl Timeline {
    fn new(start: f64, clock: Arc<dyn Clock>) -> Self {
        Self {
            start,
            paused_total: 0.0,
            pause_started: None,
            active: true,
            clock,
        }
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
    tx: Sender<MediaMessage>,
    join: Option<std::thread::JoinHandle<()>>,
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
    screen_size: Arc<Mutex<Option<(u32, u32)>>>,
    snapshot: RecordingSnapshot,
    listeners: Vec<SnapshotListener>,
}

type SnapshotListener = Box<dyn FnMut(&RecordingSnapshot) + Send>;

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
            screen_size: Arc::new(Mutex::new(None)),
            snapshot: RecordingSnapshot::default(),
            listeners: Vec::new(),
        }
    }

    /// Returns the session id used for asset file names.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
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
    fn capture_request(&self) -> CaptureRequest {
        CaptureRequest {
            surface_id: self.options.surface_id.clone(),
            include_webcam: self.options.webcam,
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

    /// Records one HUD rectangle for the editor's mask.
    ///
    /// A zero timestamp is filled with the current take time.
    pub fn sample_hud(&mut self, mut rect: HudRect) {
        if rect.t <= 0.0 {
            rect.t = elapsed_seconds(self.clock, self.config.clock.now());
        }
        if let Some(telemetry) = self.telemetry.as_mut() {
            telemetry.sample_hud(rect);
        }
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
        let (clock, duration) = freeze_clock(self.clock, self.config.clock.now());
        self.clock = clock;
        self.set_timeline_active(false);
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

        let pip_rects = if self.panel_mode == PanelMode::Pip {
            self.telemetry
                .as_ref()
                .map(TelemetryRecorder::pip_rects)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let telemetry = self.finish_telemetry();
        let telemetry_file = self.write_telemetry(&telemetry);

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
        let now = self.config.clock.now();
        self.clock = begin_clock(now);
        self.started_at_epoch = epoch_millis();
        self.timeline = Some(Arc::new(Mutex::new(Timeline::new(
            now,
            Arc::clone(&self.config.clock),
        ))));

        let Some(encoder) = self.config.encoder.clone() else {
            self.phase = RecorderPhase::Cancelled;
            self.emit();
            return Err(CaptureError::Start {
                message: "video encoding is unavailable. Install the platform capture backend and try again.".to_owned(),
            });
        };

        let media_dir = self.config.media_dir.clone();
        let session_id = self.session_id.clone();
        let warnings = Arc::clone(&self.warnings);
        let screen_size = Arc::clone(&self.screen_size);
        let frame_rate = self.frame_rate();
        let (tx, rx) = channel::<MediaMessage>();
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
        let mut telemetry = TelemetryRecorder::new(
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
        if self.options.telemetry
            && let Err(error) = telemetry.start(self.started_at_epoch)
        {
            // Linux input capture needs group membership or evdev access that a sandboxed or
            // Wayland desktop may not grant. That is a normal degradation, not something to
            // interrupt a take for: the video and audio still record cleanly.
            if cfg!(target_os = "linux") {
                tracing::debug!(%error, "global input telemetry unavailable; recording without it");
            } else {
                self.warn(format!(
                    "Global input telemetry could not start: {error}. Clicks and keystrokes will be missing from this take."
                ));
            }
        }
        telemetry.set_phase(RecorderPhase::Recording);
        self.telemetry = Some(telemetry);

        let timeline = self.timeline.clone();
        let sink: FrameSink = Box::new(move |frame| {
            let Some(timeline) = timeline.as_ref() else {
                return;
            };
            let Ok(timeline) = timeline.lock() else {
                return;
            };
            if !timeline.active {
                return;
            }
            let mut frame = frame;
            frame.timestamp = timeline.adjust(frame.timestamp);
            let _ = tx.send(MediaMessage::Video(frame));
        });

        let request = self.capture_request();
        if let Err(error) = self.backend.start(&request, sink) {
            self.warn(format!("Screen capture could not start: {error}"));
            self.fail_start();
            return Err(error);
        }

        if self.options.system_audio {
            let audio_sink = self.audio_sink(AssetKind::SystemAudio);
            if let Err(error) = self.backend.start_audio(audio_sink) {
                self.warn(format!(
                    "System audio could not be recorded: {error}. The video keeps recording without it."
                ));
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
                    }
                }
            } else {
                self.warn("Microphone capture is unavailable. The take records the screen only.");
            }
        }

        self.emit();
        Ok(())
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
            let Ok(timeline) = timeline.lock() else {
                return;
            };
            if !timeline.active {
                return;
            }
            chunk.timestamp = timeline.adjust(clock.now());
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

    fn write_telemetry(&self, track: &crate::TelemetryTrack) -> Option<String> {
        let file_name = format!("{}-telemetry.json", self.session_id);
        let path = self.config.media_dir.join(&file_name);
        match serde_json::to_vec(track) {
            Ok(bytes) => match std::fs::write(&path, bytes) {
                Ok(()) => Some(file_name),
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

    fn fail_start(&mut self) {
        self.phase = RecorderPhase::Cancelled;
        self.set_timeline_active(false);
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

#[allow(clippy::map_entry)]
fn worker_loop(
    rx: Receiver<MediaMessage>,
    encoder: Arc<dyn EncoderFactory>,
    media_dir: PathBuf,
    session_id: String,
    frame_rate: f64,
    warnings: Arc<Mutex<Vec<String>>>,
    screen_size: Arc<Mutex<Option<(u32, u32)>>>,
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
            Ok(MediaMessage::Video(frame)) => {
                let kind = frame.kind;
                if kind == AssetKind::Screen
                    && let Ok(mut size) = screen_size.lock()
                {
                    *size = Some((frame.width, frame.height));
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
                    if let Err(error) = writer.write(&chunk.samples) {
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
                                width: written.width,
                                height: written.height,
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
                                width: None,
                                height: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ManualClock;
    use crate::{CaptureSurfaceInfo, TelemetryTrack};
    use std::sync::atomic::{AtomicBool, Ordering};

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
        // Linux input capture often lacks group/evdev access; that degradation stays quiet so a
        // take is never interrupted by a permission nag. Other platforms keep the warning.
        if cfg!(not(target_os = "linux")) {
            assert!(
                session
                    .snapshot()
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("telemetry"))
            );
        }
        session.cancel().expect("cancel");
        let _ = std::fs::remove_dir_all(&env.dir);
    }
}
