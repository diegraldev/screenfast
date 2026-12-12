//! End-to-end recording session test with a fake backend, fake encoder and fake microphone.
//!
//! This exercises the public API exactly as the shell does: arm, countdown, frames from the
//! platform sink, a paused interval, HUD samples, stop and a finished `RecordingResult` whose four
//! assets are on disk in the bundle's `media/` folder.

use ezdit_capture::{
    AssetKind, AudioCapture, AudioSink, CaptureBackend, CaptureError, CaptureRequest,
    CaptureSurface, CaptureSurfaceInfo, CapturedAudio, CapturedFrame, Clock, EncodedSample,
    EncoderFactory, FrameSink, HudRect, HudRectSpace, ManualClock, RecordedAsset, RecordingOptions,
    RecordingSession, SessionConfig, TelemetryProvider, TelemetryProviderContext, VideoEncoder,
    VideoSpec,
};
use ezdit_core::{TelemetryEvent, TelemetrySource, TelemetryTrack};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

struct FakeBackend {
    sink: Arc<Mutex<Option<FrameSink>>>,
    audio: Arc<Mutex<Option<AudioSink>>>,
    started: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl CaptureBackend for FakeBackend {
    fn surfaces(&self) -> Result<Vec<CaptureSurfaceInfo>, CaptureError> {
        Ok(vec![CaptureSurfaceInfo {
            id: "monitor-1".to_owned(),
            name: "Built-in Display".to_owned(),
            kind: CaptureSurface::Monitor,
            width: 1920,
            height: 1080,
        }])
    }

    fn start(&mut self, _request: &CaptureRequest, sink: FrameSink) -> Result<(), CaptureError> {
        self.started.store(true, Ordering::SeqCst);
        *guard(&self.sink) = Some(sink);
        Ok(())
    }

    fn start_audio(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
        *guard(&self.audio) = Some(sink);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CaptureError> {
        self.stopped.store(true, Ordering::SeqCst);
        *guard(&self.sink) = None;
        *guard(&self.audio) = None;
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
            data: frame.rgba.iter().take(8).copied().collect(),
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
        let spec = VideoSpec::new(
            width,
            height,
            frame_rate,
            vec![1, 0x42, 0x00, 0x1E, 0xFF, 0xE1, 0x00, 0x00],
        )?;
        Ok(Box::new(FakeEncoder { spec }))
    }
}

struct FakeTelemetry {
    active: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl TelemetryProvider for FakeTelemetry {
    fn start(&mut self, context: &TelemetryProviderContext) -> Result<(), CaptureError> {
        assert_eq!(context.width, 1920);
        assert_eq!(context.height, 1080);
        Ok(())
    }

    fn set_active(&mut self, active: bool) {
        self.active.store(active, Ordering::SeqCst);
    }

    fn stop(&mut self) -> Result<Option<TelemetryTrack>, CaptureError> {
        self.stopped.store(true, Ordering::SeqCst);
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events = vec![
            TelemetryEvent::Move {
                t: 0.1,
                x: 0.2,
                y: 0.3,
            },
            TelemetryEvent::Move {
                t: 0.4,
                x: 0.5,
                y: 0.6,
            },
        ];
        Ok(Some(track))
    }
}

fn guard<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("ezdit-capture-it-{label}-{stamp}"))
}

fn frame(kind: AssetKind, timestamp: f64) -> CapturedFrame {
    CapturedFrame {
        timestamp,
        kind,
        width: if kind == AssetKind::Webcam {
            1280
        } else {
            1920
        },
        height: if kind == AssetKind::Webcam { 720 } else { 1080 },
        rgba: vec![9, 8, 7, 6, 5, 4, 3, 2],
    }
}

#[test]
fn fake_backend_take_produces_every_asset() {
    let dir = temp_dir("full");
    let clock = Arc::new(ManualClock::new(50.0));
    let sink = Arc::new(Mutex::new(None));
    let audio = Arc::new(Mutex::new(None));
    let started = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicBool::new(false));
    let telemetry_stopped = Arc::new(AtomicBool::new(false));

    let backend = FakeBackend {
        sink: Arc::clone(&sink),
        audio: Arc::clone(&audio),
        started: Arc::clone(&started),
        stopped: Arc::clone(&stopped),
    };
    let mut session = RecordingSession::new(
        Box::new(backend),
        SessionConfig::new(&dir)
            .with_session_id("it-take")
            .with_clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .with_encoder(Arc::new(FakeEncoderFactory))
            .with_telemetry(Box::new(FakeTelemetry {
                active: Arc::clone(&active),
                stopped: Arc::clone(&telemetry_stopped),
            })),
    );

    let mut snapshots = Vec::new();
    session.subscribe(move |snapshot| snapshots.push(snapshot.phase));

    let options = RecordingOptions {
        webcam: true,
        mic: true,
        system_audio: true,
        telemetry: true,
        countdown_seconds: Some(0.0),
        frame_rate: Some(30.0),
        floating_panel: Some(true),
        ..RecordingOptions::default()
    };
    session.start(&options).expect("start");
    assert_eq!(
        session.snapshot().phase,
        ezdit_capture::RecorderPhase::Recording
    );
    assert!(started.load(Ordering::SeqCst));

    {
        let mut sink_guard = guard(&sink);
        let sink = match sink_guard.as_mut() {
            Some(sink) => sink,
            None => return,
        };
        sink(frame(AssetKind::Screen, 50.0));
        sink(frame(AssetKind::Screen, 50.1));
        sink(frame(AssetKind::Webcam, 50.0));
        sink(frame(AssetKind::Webcam, 50.1));
    }
    {
        let mut audio_guard = guard(&audio);
        let sink = match audio_guard.as_mut() {
            Some(sink) => sink,
            None => return,
        };
        sink(CapturedAudio {
            timestamp: 0.0,
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.0, 0.1, 0.2, 0.3],
        });
    }
    // The audio chunk opened the start gate; continuous sources keep delivering, and the
    // frames from here on are the ones that land in the files (warm-up frames are dropped).
    {
        let mut sink_guard = guard(&sink);
        if let Some(sink) = sink_guard.as_mut() {
            sink(frame(AssetKind::Screen, 50.2));
            sink(frame(AssetKind::Webcam, 50.2));
        }
    }
    session.sample_hud(HudRect {
        t: 0.0,
        x: 100.0,
        y: 200.0,
        w: 300.0,
        h: 44.0,
        space: HudRectSpace::Screen,
        collapsed: true,
    });

    clock.advance(1.0);
    session.tick().expect("tick");
    session.pause();
    assert!(!active.load(Ordering::SeqCst));
    clock.advance(5.0);
    session.resume();
    clock.advance(1.0);
    session.tick().expect("tick");

    let result = session.stop().expect("stop").expect("take");
    assert!(stopped.load(Ordering::SeqCst));
    assert!(telemetry_stopped.load(Ordering::SeqCst));
    assert_eq!(result.id, "it-take");
    assert_eq!(result.surface, CaptureSurface::Unknown);
    assert_eq!(result.panel_mode, ezdit_capture::PanelMode::Pip);
    assert!(result.duration > 1.9 && result.duration < 2.1);
    assert_eq!(result.screen.kind, AssetKind::Screen);
    assert_eq!(result.screen.width, Some(1920));
    assert!(result.screen.bytes > 0);
    assert!(
        result
            .webcam
            .as_ref()
            .is_some_and(|asset| asset.width == Some(1280))
    );
    assert!(
        result
            .system_audio
            .as_ref()
            .is_some_and(|asset| asset.bytes > 44)
    );
    assert_eq!(result.telemetry.events.len(), 2);
    assert_eq!(result.telemetry.hud_rects.as_ref().map(Vec::len), Some(1));
    assert_eq!(result.pip_rects.len(), 1);
    assert!(result.telemetry_file.is_some());

    for asset in [
        Some(result.screen.clone()),
        result.webcam,
        result.system_audio,
    ]
    .into_iter()
    .flatten()
    {
        let path = dir.join(&asset.file_name);
        assert!(path.is_file(), "{} should exist", path.display());
        assert_eq!(
            std::fs::metadata(&path).expect("metadata").len(),
            asset.bytes
        );
    }

    let telemetry_json = std::fs::read(dir.join("it-take-telemetry.json")).expect("telemetry");
    let parsed: TelemetryTrack = serde_json::from_slice(&telemetry_json).expect("parse");
    assert_eq!(parsed.events.len(), 2);
    assert!(parsed.hud_rects.is_some());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn mic_capture_is_written_when_a_provider_is_injected() {
    // A small focused run that proves the mic sink path with an injected fake microphone.
    let dir = temp_dir("mic");
    let clock = Arc::new(ManualClock::new(10.0));
    let sink = Arc::new(Mutex::new(None));
    let backend = FakeBackend {
        sink: Arc::clone(&sink),
        audio: Arc::new(Mutex::new(None)),
        started: Arc::new(AtomicBool::new(false)),
        stopped: Arc::new(AtomicBool::new(false)),
    };
    let mic_sink: Arc<Mutex<Option<AudioSink>>> = Arc::new(Mutex::new(None));
    struct SharedMic(Arc<Mutex<Option<AudioSink>>>);
    impl AudioCapture for SharedMic {
        fn start(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
            *guard(&self.0) = Some(sink);
            Ok(())
        }
        fn stop(&mut self) -> Result<(), CaptureError> {
            *guard(&self.0) = None;
            Ok(())
        }
    }
    let mut session = RecordingSession::new(
        Box::new(backend),
        SessionConfig::new(&dir)
            .with_session_id("it-mic")
            .with_clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .with_encoder(Arc::new(FakeEncoderFactory))
            .with_mic(Box::new(SharedMic(Arc::clone(&mic_sink)))),
    );
    session
        .start(&RecordingOptions {
            mic: true,
            system_audio: false,
            countdown_seconds: Some(0.0),
            ..RecordingOptions::default()
        })
        .expect("start");
    assert!(session.snapshot().mic_enabled);

    {
        let mut sink_guard = guard(&sink);
        if let Some(sink) = sink_guard.as_mut() {
            sink(frame(AssetKind::Screen, 10.0));
        }
    }
    {
        let mut mic_guard = guard(&mic_sink);
        if let Some(sink) = mic_guard.as_mut() {
            sink(CapturedAudio {
                timestamp: 0.0,
                sample_rate: 48_000,
                channels: 1,
                samples: vec![0.25, -0.25, 0.5, -0.5, 1.0, -1.0],
            });
        }
    }
    // The mic chunk opened the start gate; the next screen frame is the first written one.
    {
        let mut sink_guard = guard(&sink);
        if let Some(sink) = sink_guard.as_mut() {
            sink(frame(AssetKind::Screen, 10.1));
        }
    }
    let result = session.stop().expect("stop").expect("take");
    let mic = result.mic.expect("mic asset");
    assert_eq!(mic.mime_type, "audio/wav");
    let path = dir.join(&mic.file_name);
    let bytes = std::fs::read(&path).expect("wav");
    assert_eq!(&bytes[0..4], b"RIFF");
    assert!(mic.bytes > 44);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn assets_are_import_ready() {
    let asset = RecordedAsset {
        start_offset: 0.0,
        id: "take-screen".to_owned(),
        kind: AssetKind::Screen,
        mime_type: "video/mp4".to_owned(),
        file_name: "take-screen.mp4".to_owned(),
        bytes: 1024,
        duration: 2.0,
        width: Some(1920),
        height: Some(1080),
        has_audio: false,
    };
    let json = serde_json::to_value(&asset).expect("serialises");
    assert_eq!(json["fileName"], "take-screen.mp4");
    assert_eq!(json["mimeType"], "video/mp4");
    assert_eq!(json["kind"], "screen");
}
