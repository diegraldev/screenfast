//! Software H.264 encoding for recording takes.
//!
//! The capture session needs a [`VideoEncoder`] that turns RGBA frames into
//! AVCC samples for its fragmented-MP4 writer. There is no platform encoder
//! factory in the workspace yet, so this module drives `ffmpeg` (the bundled
//! executable next to the app first, then the one on `PATH`): raw RGBA in on
//! stdin, Annex-B H.264 out on stdout, converted to length-prefixed AVCC
//! samples with access-unit boundaries detected from AUDs when the encoder
//! emits them and from new-picture NALs otherwise.
//!
//! SPS/PPS are probed once per stream size with a one-frame black encode,
//! trying H.264 encoders in fallback order until one succeeds (the shipped
//! LGPL FFmpeg has no GPL `libx264`, so `libopenh264` and platform encoders
//! must be able to take over). The winning encoder's SPS/PPS are what make
//! the `avcC` in [`VideoSpec`] valid before the first real frame arrives.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;

use ezdit_capture::{
    AssetKind, CaptureError, CapturedFrame, EncodedSample, EncoderFactory, RecordedAsset,
    RecordingResult, VideoEncoder as CaptureVideoEncoder, VideoSpec, sample_duration_from_gap,
};

/// The bundled `ffmpeg` executable next to the running binary, if present
/// in `dir` (`ffmpeg.exe` on Windows, `ffmpeg` elsewhere). Fresh installs
/// ship it beside the app executable and have no FFmpeg on `PATH`.
fn bundled_ffmpeg_in(dir: &std::path::Path) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let name = "ffmpeg.exe";
    #[cfg(not(target_os = "windows"))]
    let name = "ffmpeg";
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

/// Resolves the `ffmpeg` executable: bundled next to the current executable
/// first, then `ffmpeg` on `PATH`.
fn ffmpeg_executable() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && let Some(bundled) = bundled_ffmpeg_in(dir)
    {
        return bundled;
    }
    #[cfg(target_os = "windows")]
    return PathBuf::from("ffmpeg.exe");
    #[cfg(not(target_os = "windows"))]
    PathBuf::from("ffmpeg")
}

/// Builds an `ffmpeg` command, hidden on Windows (`CREATE_NO_WINDOW`) so it
/// never flashes a console window.
fn ffmpeg_command() -> Command {
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut command = Command::new(ffmpeg_executable());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

/// H.264 encoders tried, in order, when configuring a recording take.
///
/// `libx264` first (best quality/latency trade-off where a GPL build is
/// installed), then the LGPL `libopenh264`, then platform/hardware encoders.
/// Each candidate is verified with a one-frame probe encode before it is
/// trusted.
///
/// On Windows the bundled LGPL FFmpeg has no `libx264`, and spawning it just
/// to fail costs seconds of recording-start latency (the first seconds of a
/// take were lost while the probe loop walked the list), so the LGPL and
/// Media Foundation encoders head the list there instead.
#[cfg(target_os = "windows")]
const H264_ENCODER_CANDIDATES: &[&str] = &[
    "libopenh264",
    "h264_mf",
    "libx264",
    "h264_videotoolbox",
    "h264_nvenc",
    "h264_qsv",
    "h264_amf",
];
#[cfg(not(target_os = "windows"))]
const H264_ENCODER_CANDIDATES: &[&str] = &[
    "libx264",
    "libopenh264",
    "h264_mf",
    "h264_videotoolbox",
    "h264_nvenc",
    "h264_qsv",
    "h264_amf",
];

/// The encoder that won the last successful probe, process-wide.
///
/// Encoder availability does not change between takes, so caching the winner
/// lets later probes skip the failed candidates (and their slow process
/// spawns) instead of re-walking the whole fallback list on every take. A
/// `Mutex` (rather than `OnceLock`) so a winner that suddenly stops working
/// can be replaced by the next successful probe.
static WINNING_ENCODER: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

fn cached_encoder() -> Option<&'static str> {
    WINNING_ENCODER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .to_owned()
}

fn remember_encoder(name: &'static str) {
    *WINNING_ENCODER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(name);
}

/// One probed configuration: stream size, frame-rate bits and x264 preset.
/// SPS/PPS depend on all of these, so the extradata cache is keyed by the
/// full tuple rather than by encoder name alone.
type ProbeKey = (u32, u32, u64, &'static str);

fn probe_key(width: u32, height: u32, frame_rate: f64, preset: &'static str) -> ProbeKey {
    (width, height, frame_rate.to_bits(), preset)
}

/// Extradata (avcC payloads) already probed, process-wide, keyed by
/// [`ProbeKey`].
///
/// Probing spawns `ffmpeg` synchronously, so re-probing the same size on
/// every take is pure recording-start latency. Caching the payload lets a
/// repeat take (or a [`prewarm_encoder_for`] call from recorder setup)
/// construct its encoder with no probe spawn at all.
/// One cached probe result: the `avcC` payload and the encoder that made it.
type ProbedExtradata = (Vec<u8>, &'static str);

static PROBED_EXTRADATA: std::sync::LazyLock<std::sync::Mutex<HashMap<ProbeKey, ProbedExtradata>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn cached_extradata(key: ProbeKey) -> Option<ProbedExtradata> {
    PROBED_EXTRADATA
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned()
}

fn remember_extradata(key: ProbeKey, extradata: &[u8], name: &'static str) {
    PROBED_EXTRADATA
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, (extradata.to_vec(), name));
}

/// Tiny probe frame used by [`prewarm_encoder`]: large enough for every
/// H.264 encoder to accept, small enough that the probe encode is
/// negligible next to a full-resolution frame.
const PREWARM_WIDTH: u32 = 64;
const PREWARM_HEIGHT: u32 = 64;
const PREWARM_FRAME_RATE: f64 = 30.0;

/// Warms the encoder cache before any recording source starts.
///
/// On the first take of a session, [`FfmpegEncoder::new`] otherwise walks
/// the whole fallback list on the encoder worker — after the recording
/// clock and the microphone are already running — and each dead candidate
/// costs a synchronous `ffmpeg` spawn. That cold walk blocked the worker
/// for seconds while audio kept recording, so the first take's video came
/// up ~2.8 s short of its mic track (repeat takes were unaffected: the
/// winner was cached by then).
///
/// This probes once at a tiny [`PREWARM_WIDTH`]×[`PREWARM_HEIGHT`] frame
/// purely to learn (and cache) the winning encoder. The SPS/PPS from the
/// tiny probe are discarded — they are size-specific — but with the winner
/// known, the real per-size probe in [`FfmpegEncoder::new`] tries exactly
/// one candidate and succeeds immediately.
///
/// Best-effort and idempotent: a no-op once a winner is cached, and a
/// failure only logs (the take-start probe reports the real error then).
/// Call it from recorder setup / the session worker, before
/// `RecordingSession::start`, never from a capture callback.
pub fn prewarm_encoder() -> bool {
    if cached_encoder().is_some() {
        return true;
    }
    let started = std::time::Instant::now();
    match probe_extradata(
        PREWARM_WIDTH,
        PREWARM_HEIGHT,
        PREWARM_FRAME_RATE,
        preset_for(PREWARM_WIDTH, PREWARM_HEIGHT, PREWARM_FRAME_RATE),
    ) {
        Ok((_, name)) => {
            tracing::info!(
                encoder = name,
                elapsed_ms = started.elapsed().as_millis(),
                "recorder encoder prewarmed"
            );
            true
        }
        Err(error) => {
            tracing::warn!(%error, "recorder encoder prewarm failed; the take will retry");
            false
        }
    }
}

/// Warms the extradata cache for one real stream size.
///
/// [`prewarm_encoder`] learns the winning encoder at a tiny size; this goes
/// one step further and probes (and caches) the SPS/PPS for this exact
/// `width`×`height`/`frame_rate`, so a later [`FfmpegEncoder::new`] at the
/// same shape needs no probe spawn at all. Recorder setup calls it for the
/// reported monitor sizes while the user is still picking sources.
///
/// Best-effort and idempotent, like [`prewarm_encoder`].
pub fn prewarm_encoder_for(width: u32, height: u32, frame_rate: f64) -> bool {
    let even_width = (width.max(2) / 2) * 2;
    let even_height = (height.max(2) / 2) * 2;
    let preset = preset_for(even_width, even_height, frame_rate);
    if cached_extradata(probe_key(even_width, even_height, frame_rate, preset)).is_some() {
        return true;
    }
    // Learn the winner at tiny size first so the full-size probe below tries
    // one candidate instead of walking the fallback list at full resolution.
    if cached_encoder().is_none() {
        prewarm_encoder();
    }
    let started = std::time::Instant::now();
    match probe_extradata(even_width, even_height, frame_rate, preset) {
        Ok((_, name)) => {
            tracing::info!(
                encoder = name,
                width = even_width,
                height = even_height,
                frame_rate,
                elapsed_ms = started.elapsed().as_millis(),
                "recorder encoder size prewarmed"
            );
            true
        }
        Err(error) => {
            tracing::warn!(%error, width = even_width, height = even_height, "recorder encoder size prewarm failed; the take will retry");
            false
        }
    }
}

/// Probe arguments for one encoder candidate (one-frame black encode).
fn probe_video_args(name: &str, preset: &str) -> Vec<String> {
    if name == "libx264" {
        [
            "-c:v",
            "libx264",
            "-preset",
            preset,
            "-tune",
            "zerolatency",
            "-crf",
            "20",
            "-x264-params",
            "aud=1",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect()
    } else {
        ["-c:v", name, "-b:v", "8M"]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect()
    }
}

/// Encode arguments for the winning encoder. Only `libx264` takes the
/// preset/crf/tune/`aud=1` knobs; every other encoder runs at a flat 8M.
fn encode_video_args(name: &str, preset: &str, gop: u32) -> Vec<String> {
    let gop = gop.to_string();
    if name == "libx264" {
        let mut args = probe_video_args(name, preset);
        args.extend(
            ["-pix_fmt", "yuv420p", "-g", &gop, "-threads", "0"]
                .into_iter()
                .map(ToOwned::to_owned),
        );
        args
    } else {
        [
            "-c:v", name, "-b:v", "8M", "-pix_fmt", "yuv420p", "-g", &gop,
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect()
    }
}

/// Encoder factory backed by `ffmpeg` (bundled next to the app, else `PATH`).
pub struct FfmpegEncoderFactory;

impl EncoderFactory for FfmpegEncoderFactory {
    fn prewarm(&self) {
        prewarm_encoder();
    }

    fn video(
        &self,
        _kind: AssetKind,
        width: u32,
        height: u32,
        frame_rate: f64,
    ) -> Result<Box<dyn CaptureVideoEncoder>, CaptureError> {
        FfmpegEncoder::new(width, height, frame_rate)
            .map(|encoder| Box::new(encoder) as Box<dyn CaptureVideoEncoder>)
            .map_err(|error| {
                tracing::error!(%error, "recorder encoder failed to start");
                error
            })
    }
}

/// FIFO of capture timestamps waiting for their encoded access unit.
///
/// The queue is strictly 1:1 with the frames fed to ffmpeg (`-fps_mode passthrough`:
/// nothing is
/// dropped or duplicated in between). The old `pop_front().unwrap_or(0.0)` underflow was a
/// desync factory: whenever the parser emitted one extra access unit (multi-slice frames,
/// a duplicated frame), the bogus sample got timestamp `0.0` and the *next* real frame's
/// gap to it stretched across the whole take so far. Popping an empty queue now synthesises
/// the next monotonic timestamp (`last + nominal`, warned about) instead of rewinding to 0,
/// and a queued timestamp that would go backwards is nudged forward for the same reason.
#[derive(Default)]
struct PendingPts {
    queue: VecDeque<f64>,
    last: Option<f64>,
}

impl PendingPts {
    fn push(&mut self, pts: f64) {
        self.queue.push_back(pts);
    }

    fn len(&self) -> usize {
        self.queue.len()
    }

    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The timestamp for the next completed access unit.
    fn pop(&mut self, nominal: f64) -> f64 {
        let step = if nominal.is_finite() && nominal > 0.0 {
            nominal
        } else {
            1.0 / 60.0
        };
        let pts = match self.queue.pop_front() {
            Some(pts) if pts.is_finite() => pts,
            _ => {
                tracing::warn!(
                    "recorder encoder emitted a sample with no capture timestamp; \
                     synthesising the next monotonic PTS"
                );
                self.last.map_or(0.0, |last| last + step)
            }
        };
        let pts = match self.last {
            Some(last) if pts <= last => {
                tracing::warn!(
                    queued_pts = pts,
                    last_pts = last,
                    "recorder encoder PTS went backwards; nudging forward"
                );
                last + ezdit_capture::MIN_SAMPLE_DURATION_SECS
            }
            _ => pts,
        };
        self.last = Some(pts);
        pts
    }
}

struct FfmpegEncoder {
    spec: VideoSpec,
    width: u32,
    height: u32,
    frame_rate: f64,
    stdin: Option<ChildStdin>,
    child: Option<Child>,
    reader: Option<JoinHandle<()>>,
    chunks: Receiver<Vec<u8>>,
    parser: AnnexBParser,
    pending_pts: PendingPts,
    finished: bool,
}

impl FfmpegEncoder {
    fn new(width: u32, height: u32, frame_rate: f64) -> Result<Self, CaptureError> {
        let even_width = (width.max(2) / 2) * 2;
        let even_height = (height.max(2) / 2) * 2;
        let preset = preset_for(width, height, frame_rate);
        let (extradata, encoder_name) =
            probe_extradata(even_width, even_height, frame_rate, preset)?;
        let spec = VideoSpec::new(even_width, even_height, frame_rate, extradata)?;

        let gop = frame_rate.ceil().max(1.0) as u32;
        let mut child = ffmpeg_command()
            .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
            .args(["-f", "rawvideo", "-pix_fmt", "rgba"])
            .args(["-s", &format!("{width}x{height}")])
            .args(["-framerate", &frame_rate.to_string()])
            .args(["-i", "pipe:0"])
            .args(["-an"])
            .args(["-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2"])
            .args(encode_video_args(encoder_name, preset, gop))
            // Passthrough sync (`-fps_mode passthrough`; the bundled master FFmpeg has
            // dropped the old `-vsync 0` spelling): ffmpeg must never drop or duplicate a
            // frame to chase the synthetic `-framerate` timestamps. Every input frame
            // yields exactly one access unit, which keeps `pending_pts` in strict 1:1
            // correspondence with the samples coming back (a silently duplicated/dropped
            // frame used to shift every later timestamp and desync the track by seconds).
            .args(["-fps_mode", "passthrough"])
            .args(["-f", "h264", "pipe:1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| CaptureError::Start {
                message: format!(
                    "ffmpeg could not start ({error}); install FFmpeg to record video."
                ),
            })?;
        let stdin = child.stdin.take().ok_or_else(|| CaptureError::Start {
            message: "the recorder encoder did not expose stdin.".to_owned(),
        })?;
        let mut stdout = child.stdout.take().ok_or_else(|| CaptureError::Start {
            message: "the recorder encoder did not expose stdout.".to_owned(),
        })?;
        let (tx, chunks) = channel::<Vec<u8>>();
        let reader = std::thread::Builder::new()
            .name("ezdit-record-encode".to_owned())
            .spawn(move || {
                let mut buffer = [0_u8; 16 * 1024];
                loop {
                    match stdout.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            if tx.send(buffer[..read].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|error| CaptureError::Start {
                message: format!("the encoder reader thread could not start: {error}"),
            })?;

        tracing::info!(
            encoder = encoder_name,
            width,
            height,
            "recorder encoder ready"
        );
        Ok(Self {
            spec,
            width,
            height,
            frame_rate,
            stdin: Some(stdin),
            child: Some(child),
            reader: Some(reader),
            chunks,
            parser: AnnexBParser::default(),
            pending_pts: PendingPts::default(),
            finished: false,
        })
    }

    fn drain(&mut self) -> Vec<(Vec<u8>, f64, bool)> {
        let mut completed = Vec::new();
        while let Ok(chunk) = self.chunks.try_recv() {
            completed.extend(self.parser.push(&chunk));
        }
        let nominal = self.nominal_duration();
        completed
            .into_iter()
            .map(|(data, keyframe)| {
                let pts = self.pending_pts.pop(nominal);
                (data, pts, keyframe)
            })
            .collect()
    }

    /// The nominal frame duration at the configured target rate (`1 / frame_rate`).
    fn nominal_duration(&self) -> f64 {
        if self.frame_rate.is_finite() && self.frame_rate > 0.0 {
            1.0 / self.frame_rate
        } else {
            1.0 / 60.0
        }
    }

    fn to_samples(&self, frames: Vec<(Vec<u8>, f64, bool)>) -> Vec<EncodedSample> {
        Self::samples_from(frames, self.nominal_duration())
    }

    /// Stamps durations from the real PTS deltas, never the constant nominal rate.
    ///
    /// A 30 fps webcam (or a 15 fps VFR screen) encoded against a 60 fps target must keep
    /// its real cadence: sample `i` lasts until sample `i + 1` (clamped by
    /// [`sample_duration_from_gap`]); the last sample of a batch reuses the preceding gap,
    /// or the nominal duration when it is the only one. The MP4 writer recomputes the same
    /// gaps across batch boundaries, so the two agree on the total span.
    fn samples_from(frames: Vec<(Vec<u8>, f64, bool)>, nominal: f64) -> Vec<EncodedSample> {
        let mut samples = Vec::with_capacity(frames.len());
        let mut last_gap: Option<f64> = None;
        let mut iter = frames.into_iter().peekable();
        while let Some((data, pts, keyframe)) = iter.next() {
            let duration = match iter.peek() {
                Some((_, next_pts, _)) => {
                    let gap = sample_duration_from_gap(pts, *next_pts, nominal);
                    last_gap = Some(gap);
                    gap
                }
                None => last_gap.unwrap_or(nominal),
            };
            samples.push(EncodedSample {
                timestamp: pts,
                duration,
                keyframe,
                data,
            });
        }
        samples
    }
}

impl CaptureVideoEncoder for FfmpegEncoder {
    fn spec(&self) -> &VideoSpec {
        &self.spec
    }

    fn encode(
        &mut self,
        frame: &CapturedFrame,
        pts: f64,
    ) -> Result<Vec<EncodedSample>, CaptureError> {
        if self.finished {
            return Err(CaptureError::Start {
                message: "the recorder encoder was already flushed.".to_owned(),
            });
        }
        let expected = (self.width as usize) * (self.height as usize) * 4;
        if frame.width != self.width || frame.height != self.height || frame.rgba.len() < expected {
            return Err(CaptureError::Start {
                message: format!(
                    "the capture frame is {}x{} but the encoder expects {}x{}; restart the take.",
                    frame.width, frame.height, self.width, self.height
                ),
            });
        }
        let stdin = self.stdin.as_mut().ok_or_else(|| CaptureError::Start {
            message: "the recorder encoder stdin is closed.".to_owned(),
        })?;
        stdin
            .write_all(&frame.rgba[..expected])
            .map_err(|error| CaptureError::Start {
                message: format!("ffmpeg stopped reading recording frames: {error}"),
            })?;
        self.pending_pts.push(pts);
        let frames = self.drain();
        Ok(self.to_samples(frames))
    }

    fn flush(&mut self) -> Result<Vec<EncodedSample>, CaptureError> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        // Closing stdin makes ffmpeg flush its delayed frames and exit. Wait for the reader to see
        // EOF before draining so the final access units are never raced against a timeout.
        drop(self.stdin.take());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let mut frames = Vec::new();
        while let Ok(chunk) = self.chunks.try_recv() {
            frames.extend(self.parser.push(&chunk));
        }
        frames.extend(self.parser.finish());
        let nominal = self.nominal_duration();
        let frames = frames
            .into_iter()
            .map(|(data, keyframe)| {
                let pts = self.pending_pts.pop(nominal);
                (data, pts, keyframe)
            })
            .collect::<Vec<_>>();
        if !self.pending_pts.is_empty() {
            // Frames ffmpeg never emitted (dropped in the encoder). Their PTS simply never
            // appear; the writer stretches the preceding frame over the hole, which is the
            // correct VFR behaviour — but surface it instead of shifting silently.
            tracing::warn!(
                dropped = self.pending_pts.len(),
                "recorder encoder dropped frames at flush; writer will stretch over the gap"
            );
            self.pending_pts = PendingPts::default();
        }
        if let Some(mut child) = self.child.take()
            && let Err(error) = child.wait()
        {
            return Err(CaptureError::Start {
                message: format!("the recorder encoder did not finish cleanly: {error}"),
            });
        }
        Ok(self.to_samples(frames))
    }
}

impl Drop for FfmpegEncoder {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// What finalisation managed to embed into the video files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MuxOutcome {
    /// System audio was muxed into the screen clip.
    pub screen_embedded: bool,
    /// Microphone audio was muxed into the webcam clip.
    pub webcam_embedded: bool,
}

/// Muxes a finished take's audio into its video files so the timeline carries two clips
/// (screen + system audio, webcam + mic) instead of four.
///
/// System audio goes into the screen file and mic audio into the webcam file (video copied,
/// audio re-encoded to AAC). When there is no webcam the mic stays a separate audio asset —
/// a voice-only screen recording must not lose its narration. Any failure leaves the
/// separate WAV untouched and the take falls back to the four-clip placement.
pub fn mux_take_audio(result: &mut RecordingResult, media_dir: &std::path::Path) -> MuxOutcome {
    let mut outcome = MuxOutcome::default();
    if let Some(system_audio) = result.system_audio.clone()
        && mux_audio_into_video(media_dir, &mut result.screen, &system_audio)
    {
        result.system_audio = None;
        outcome.screen_embedded = true;
    }
    if let (Some(mut webcam), Some(mic)) = (result.webcam.clone(), result.mic.clone())
        && mux_audio_into_video(media_dir, &mut webcam, &mic)
    {
        result.webcam = Some(webcam);
        result.mic = None;
        outcome.webcam_embedded = true;
    }
    outcome
}

/// Muxes one WAV into one MP4 (video stream copied) and atomically replaces the MP4.
///
/// The audio is trimmed by the video's `start_offset` first: the WAV runs on the shared take
/// timeline while the video file's content time zero is its first frame, so trimming keeps
/// lip-sync inside the combined file. Returns `false` (keeping both files as they were) on
/// any failure.
pub fn mux_audio_into_video(
    media_dir: &std::path::Path,
    video: &mut RecordedAsset,
    audio: &RecordedAsset,
) -> bool {
    let video_path = media_dir.join(&video.file_name);
    let audio_path = media_dir.join(&audio.file_name);
    if !video_path.is_file() || !audio_path.is_file() {
        tracing::warn!(
            video = %video_path.display(),
            audio = %audio_path.display(),
            "cannot embed recording audio: a source file is missing; keeping separate tracks"
        );
        return false;
    }
    let temp_path = media_dir.join(format!("{}.mux-tmp.mp4", video.file_name));
    let args = mux_args(&video_path, &audio_path, &temp_path, video.start_offset);
    let output = match ffmpeg_command().args(&args).output() {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!(%error, "ffmpeg could not start to embed recording audio; keeping separate tracks");
            let _ = std::fs::remove_file(&temp_path);
            return false;
        }
    };
    let temp_bytes = std::fs::metadata(&temp_path).map_or(0, |meta| meta.len());
    if !output.status.success() || temp_bytes == 0 {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail.trim();
        tracing::warn!("embedding recording audio failed ({detail}); keeping separate tracks");
        let _ = std::fs::remove_file(&temp_path);
        return false;
    }
    if let Err(error) = std::fs::rename(&temp_path, &video_path) {
        tracing::warn!(%error, "could not replace the video file with the audio-embedded version; keeping separate tracks");
        let _ = std::fs::remove_file(&temp_path);
        return false;
    }
    video.bytes = temp_bytes;
    video.has_audio = true;
    let audio_content = (audio.duration - video.start_offset.max(0.0)).max(0.0);
    if audio_content > video.duration {
        video.duration = audio_content;
    }
    true
}

/// The ffmpeg argument list for [`mux_audio_into_video`] (pure, unit-tested).
///
/// Video is stream-copied, audio becomes AAC 192k, and `+faststart` moves the `moov` box to
/// the front. A positive `start_offset` trims that much from the audio head so the combined
/// file stays in sync (see [`mux_audio_into_video`]).
fn mux_args(
    video_path: &std::path::Path,
    audio_path: &std::path::Path,
    output_path: &std::path::Path,
    start_offset: f64,
) -> Vec<String> {
    let mut args: Vec<String> = ["-y", "-hide_banner", "-loglevel", "error", "-nostats", "-i"]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    args.push(video_path.to_string_lossy().into_owned());
    args.push("-i".to_owned());
    args.push(audio_path.to_string_lossy().into_owned());
    args.extend(
        [
            "-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k",
        ]
        .into_iter()
        .map(ToOwned::to_owned),
    );
    if start_offset.is_finite() && start_offset > 0.001 {
        args.push("-af".to_owned());
        args.push(format!(
            "atrim=start={start_offset:.6},asetpts=PTS-STARTPTS"
        ));
    }
    args.push("-movflags".to_owned());
    args.push("+faststart".to_owned());
    args.push(output_path.to_string_lossy().into_owned());
    args
}

/// Picks the x264 speed preset for a stream shape.
///
/// `veryfast` is the quality/perf sweet spot through 1080p60. Above that (4K, high-refresh
/// displays) the encoder switches to `ultrafast` so real-time capture never queues frames; CRF 20
/// keeps the larger bitrate honest instead of trading quality for speed twice.
#[must_use]
fn preset_for(width: u32, height: u32, frame_rate: f64) -> &'static str {
    let rate = if frame_rate.is_finite() && frame_rate > 0.0 {
        frame_rate
    } else {
        60.0
    };
    let pixels_per_second = f64::from(width.max(2)) * f64::from(height.max(2)) * rate;
    if pixels_per_second > 160_000_000.0 {
        "ultrafast"
    } else {
        "veryfast"
    }
}

/// Encodes one black frame at the stream size and builds the `avcC` payload
/// from the SPS/PPS the winning encoder emits.
///
/// Encoders are tried in [`H264_ENCODER_CANDIDATES`] order (with the cached
/// winner from an earlier probe first, so repeat takes skip the failed
/// candidates immediately); the first whose one-frame encode succeeds and
/// reports SPS/PPS wins and is cached (winner and payload, so an identical
/// later probe spawns nothing). This is what lets a fresh Windows
/// install (LGPL FFmpeg, no GPL `libx264`) fall through to `libopenh264` or
/// a platform encoder instead of failing outright.
fn probe_extradata(
    width: u32,
    height: u32,
    frame_rate: f64,
    preset: &'static str,
) -> Result<(Vec<u8>, &'static str), CaptureError> {
    // A previous probe (take start or recorder-setup prewarm) for this exact
    // shape already produced these SPS/PPS: spawning `ffmpeg` again here
    // would only add recording-start latency.
    let key = probe_key(width, height, frame_rate, preset);
    if let Some(cached) = cached_extradata(key) {
        return Ok(cached);
    }
    // Cached winner first (deduplicated), then the platform fallback order.
    let mut candidates: Vec<&'static str> = Vec::with_capacity(H264_ENCODER_CANDIDATES.len() + 1);
    if let Some(cached) = cached_encoder() {
        candidates.push(cached);
    }
    for &name in H264_ENCODER_CANDIDATES {
        if !candidates.contains(&name) {
            candidates.push(name);
        }
    }

    let mut start_error: Option<String> = None;
    for &name in &candidates {
        let output = match ffmpeg_command()
            .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
            .args(["-f", "lavfi"])
            .args([
                "-i",
                &format!("color=c=black:s={width}x{height}:r={frame_rate}"),
            ])
            .args(["-frames:v", "1"])
            .args(["-an"])
            .args(probe_video_args(name, preset))
            .args(["-pix_fmt", "yuv420p", "-f", "h264", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
            Ok(output) => output,
            Err(error) => {
                start_error = Some(error.to_string());
                continue;
            }
        };
        if !output.status.success() {
            continue;
        }
        let mut parser = AnnexBParser::default();
        let _ = parser.push(&output.stdout);
        let _ = parser.finish();
        let (Some(sps), Some(pps)) = (parser.sps.clone(), parser.pps.clone()) else {
            continue;
        };
        if sps.len() >= 4 && !pps.is_empty() {
            remember_encoder(name);
            let avcc = avcc_from(&sps, &pps);
            remember_extradata(key, &avcc, name);
            return Ok((avcc, name));
        }
    }
    if let Some(error) = start_error {
        return Err(CaptureError::Start {
            message: format!("ffmpeg could not start ({error}); install FFmpeg to record video."),
        });
    }
    Err(CaptureError::Start {
        message: format!(
            "ffmpeg could not configure the H.264 recorder encoder (tried {}).",
            H264_ENCODER_CANDIDATES.join(", ")
        ),
    })
}

fn avcc_from(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    out.extend_from_slice(&(u16::try_from(sps.len()).unwrap_or(u16::MAX)).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(u16::try_from(pps.len()).unwrap_or(u16::MAX)).to_be_bytes());
    out.extend_from_slice(pps);
    out
}

/// Incremental Annex-B → AVCC access-unit parser (pure, unit-tested).
///
/// Access-unit boundaries come from AUD NALs (type 9) once the stream has
/// shown it emits them — `libx264 -threads 0` emits many slices per frame,
/// so splitting on every slice chops one frame into corrupt fragments.
/// Streams without AUDs (`libopenh264`, `h264_mf`, hardware encoders) split
/// only before a slice that starts a new picture (`first_mb_in_slice == 0`).
#[derive(Default)]
struct AnnexBParser {
    buffer: Vec<u8>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    current: Vec<u8>,
    current_keyframe: bool,
    has_vcl: bool,
    seen_aud: bool,
}

impl AnnexBParser {
    fn push(&mut self, bytes: &[u8]) -> Vec<(Vec<u8>, bool)> {
        self.buffer.extend_from_slice(bytes);
        let mut completed = Vec::new();
        while let Some((nal, consumed)) = take_nal(&self.buffer, false) {
            self.buffer.drain(..consumed);
            self.process(nal, &mut completed);
        }
        completed
    }

    fn finish(&mut self) -> Vec<(Vec<u8>, bool)> {
        let mut completed = Vec::new();
        while let Some((nal, consumed)) = take_nal(&self.buffer, true) {
            self.buffer.drain(..consumed);
            self.process(nal, &mut completed);
        }
        self.buffer.clear();
        // Flush the final frame: streams without trailing AUDs (everything
        // except libx264 with `aud=1`) end mid-access-unit.
        self.flush_current(&mut completed);
        completed
    }

    /// Emits the access unit accumulated so far, if it holds a VCL slice.
    fn flush_current(&mut self, completed: &mut Vec<(Vec<u8>, bool)>) {
        if self.has_vcl {
            completed.push((
                std::mem::take(&mut self.current),
                std::mem::take(&mut self.current_keyframe),
            ));
            self.has_vcl = false;
        }
    }

    fn process(&mut self, nal: Vec<u8>, completed: &mut Vec<(Vec<u8>, bool)>) {
        if nal.is_empty() {
            return;
        }
        match nal[0] & 0x1F {
            9 => {
                // Access unit delimiter: everything before it is a frame.
                // Once seen, AUDs are the only split points — a frame may
                // hold many slices (libx264 `-threads 0`).
                self.seen_aud = true;
                self.flush_current(completed);
            }
            7 => {
                // A fresh SPS after a slice starts the next picture on
                // encoder streams that repeat parameter sets per IDR and
                // emit no AUDs.
                if self.has_vcl {
                    self.flush_current(completed);
                }
                self.sps = Some(nal);
            }
            8 => {
                if self.has_vcl {
                    self.flush_current(completed);
                }
                self.pps = Some(nal);
            }
            5 | 1 | 19 | 20 | 21 | 22 => {
                // Without AUDs, only a slice that starts a new picture
                // (`first_mb_in_slice == 0`: Exp-Golomb `ue(v)` whose MSB
                // is the first bit after the NAL header, i.e. `nal[1]`
                // `& 0x80`) may flush the previous unit. Continuation
                // slices of the same frame keep the same access unit.
                let starts_new_picture = nal.len() >= 2 && (nal[1] & 0x80) != 0;
                if !self.seen_aud && self.has_vcl && starts_new_picture {
                    self.flush_current(completed);
                }
                let len = u32::try_from(nal.len()).unwrap_or(u32::MAX);
                self.current.extend_from_slice(&len.to_be_bytes());
                self.current.extend_from_slice(&nal);
                if (nal[0] & 0x1F) == 5 {
                    self.current_keyframe = true;
                }
                self.has_vcl = true;
            }
            6 => {
                // SEI belongs to the access unit it precedes: if the
                // previous frame's slices are already buffered, flush them
                // first, then buffer the SEI for the coming slices. It is
                // only emitted together with a slice (`flush_current`
                // requires `has_vcl`), so an SEI-only unit never leaks.
                if self.has_vcl {
                    self.flush_current(completed);
                }
                let len = u32::try_from(nal.len()).unwrap_or(u32::MAX);
                self.current.extend_from_slice(&len.to_be_bytes());
                self.current.extend_from_slice(&nal);
            }
            _ => {}
        }
    }
}

/// Takes the first complete NAL unit (payload without start code) plus the
/// number of buffer bytes it occupied. Returns `None` while the following
/// start code (or the end of stream) has not arrived yet.
fn take_nal(buffer: &[u8], final_: bool) -> Option<(Vec<u8>, usize)> {
    let first = find_start_code(buffer, 0)?;
    let (first_at, first_len) = first;
    match find_start_code(buffer, first_at + first_len) {
        Some((second_at, _)) => {
            // A 4-byte start code keeps its leading zero with the previous
            // NAL's payload scan if we are not careful: the found index of a
            // 4-byte code points at its first zero, so payload ends there.
            let payload = buffer[first_at + first_len..second_at].to_vec();
            Some((payload, second_at))
        }
        None if final_ => {
            if first_at + first_len >= buffer.len() {
                return Some((Vec::new(), buffer.len()));
            }
            let payload = buffer[first_at + first_len..].to_vec();
            Some((payload, buffer.len()))
        }
        None => None,
    }
}

/// Finds the next Annex-B start code at or after `from`, returning its byte
/// offset and length (4 for `00 00 00 01`, 3 for `00 00 01`).
fn find_start_code(buffer: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut index = from;
    while index + 2 < buffer.len() {
        if buffer[index] == 0 && buffer[index + 1] == 0 {
            if index + 3 < buffer.len() && buffer[index + 2] == 0 && buffer[index + 3] == 1 {
                return Some((index, 4));
            }
            if buffer[index + 2] == 1 {
                return Some((index, 3));
            }
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 1, kind];
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn parser_splits_access_units_and_strips_parameter_sets() {
        let mut stream = Vec::new();
        stream.extend(nal(0x67, &[0x42, 0x00, 0x1E, 9, 9])); // SPS
        stream.extend(nal(0x68, &[0xCE])); // PPS
        stream.extend(nal(0x09, &[0xF0])); // AUD frame 1 (IDR)
        stream.extend(nal(0x65, &[1, 2, 3])); // IDR slice
        stream.extend(nal(0x09, &[0xF0])); // AUD frame 2
        stream.extend(nal(0x41, &[4, 5])); // non-IDR slice

        let mut parser = AnnexBParser::default();
        let mut completed = parser.push(&stream);
        completed.extend(parser.finish());

        assert_eq!(
            parser.sps.as_deref(),
            Some(&[0x67, 0x42, 0x00, 0x1E, 9, 9][..])
        );
        assert_eq!(completed.len(), 2, "two access units");
        assert!(completed[0].1, "first unit is a keyframe");
        assert!(!completed[1].1, "second unit is not");
        // AVCC: 4-byte length prefix + NAL payloads (no SPS/PPS/AUD/start codes).
        assert_eq!(completed[0].0, vec![0, 0, 0, 4, 0x65, 1, 2, 3]);
        assert_eq!(completed[1].0, vec![0, 0, 0, 3, 0x41, 4, 5]);
    }

    #[test]
    fn parser_without_auds_splits_on_new_pictures() {
        // libopenh264 / MediaFoundation / hardware encoders emit no AUDs:
        // a slice starting a new picture (`first_mb_in_slice == 0`, MSB of
        // the byte after the header set) or the SPS/PPS repeated before an
        // IDR must flush the previous access unit, and `finish` flushes
        // the last one.
        let mut stream = Vec::new();
        stream.extend(nal(0x67, &[0x42, 0x00, 0x1E, 1])); // SPS 1
        stream.extend(nal(0x68, &[0xCE])); // PPS
        stream.extend(nal(0x65, &[0x81])); // IDR slice, frame 1
        stream.extend(nal(0x41, &[0x82])); // non-IDR slice, frame 2
        stream.extend(nal(0x67, &[0x42, 0x00, 0x1E, 9])); // SPS 2 opens frame 3
        stream.extend(nal(0x68, &[0xCE]));
        stream.extend(nal(0x65, &[0x83])); // IDR slice, frame 3

        let mut parser = AnnexBParser::default();
        let mut completed = parser.push(&stream);
        completed.extend(parser.finish());

        assert!(!parser.seen_aud, "no AUDs in this stream");
        assert_eq!(
            parser.sps.as_deref(),
            Some(&[0x67, 0x42, 0x00, 0x1E, 9][..]),
            "the second SPS replaces the first"
        );
        assert_eq!(completed.len(), 3, "three access units");
        assert!(completed[0].1, "frame 1 is a keyframe");
        assert!(!completed[1].1, "frame 2 is not");
        assert!(completed[2].1, "frame 3 is a keyframe");
        assert_eq!(completed[0].0, vec![0, 0, 0, 2, 0x65, 0x81]);
        assert_eq!(completed[1].0, vec![0, 0, 0, 2, 0x41, 0x82]);
        assert_eq!(completed[2].0, vec![0, 0, 0, 2, 0x65, 0x83]);
    }

    #[test]
    fn parser_with_auds_keeps_multi_slice_frames_intact() {
        // libx264 `-threads 0` emits many slices per frame between AUDs;
        // splitting on every slice chopped each frame into corrupt
        // fragments. With AUDs present only AUDs may split.
        let mut stream = Vec::new();
        stream.extend(nal(0x67, &[0x42, 0x00, 0x1E, 9])); // SPS
        stream.extend(nal(0x68, &[0xCE])); // PPS
        stream.extend(nal(0x09, &[0xF0])); // AUD frame 1
        stream.extend(nal(0x65, &[0x88, 1])); // IDR slice 1 (first_mb == 0)
        stream.extend(nal(0x65, &[0x40, 2])); // IDR slice 2 (continuation)
        stream.extend(nal(0x09, &[0xF0])); // AUD frame 2
        stream.extend(nal(0x41, &[0x88, 3])); // slice 1 (first_mb == 0)
        stream.extend(nal(0x41, &[0x40, 4])); // slice 2 (continuation)

        let mut parser = AnnexBParser::default();
        let mut completed = parser.push(&stream);
        completed.extend(parser.finish());

        assert!(parser.seen_aud, "AUDs mark this stream's boundaries");
        assert_eq!(completed.len(), 2, "exactly two intact access units");
        assert!(completed[0].1, "frame 1 is a keyframe");
        assert!(!completed[1].1, "frame 2 is not");
        assert_eq!(
            completed[0].0,
            vec![0, 0, 0, 3, 0x65, 0x88, 1, 0, 0, 0, 3, 0x65, 0x40, 2]
        );
        assert_eq!(
            completed[1].0,
            vec![0, 0, 0, 3, 0x41, 0x88, 3, 0, 0, 0, 3, 0x41, 0x40, 4]
        );
    }

    #[test]
    fn parser_without_auds_keeps_continuation_slices_in_the_frame() {
        // No AUDs: `first_mb_in_slice == 0` (`nal[1] & 0x80`, e.g. 0x88)
        // starts a new picture, a continuation slice (0x40) stays with
        // the frame already buffered.
        let mut stream = Vec::new();
        stream.extend(nal(0x67, &[0x42, 0x00, 0x1E, 9])); // SPS
        stream.extend(nal(0x68, &[0xCE])); // PPS
        stream.extend(nal(0x65, &[0x88, 1])); // frame 1 slice 1: new picture
        stream.extend(nal(0x65, &[0x40, 2])); // frame 1 slice 2: continuation
        stream.extend(nal(0x41, &[0x88, 3])); // frame 2 slice: new picture

        let mut parser = AnnexBParser::default();
        let mut completed = parser.push(&stream);
        completed.extend(parser.finish());

        assert!(!parser.seen_aud, "no AUDs in this stream");
        assert_eq!(completed.len(), 2, "exactly two intact access units");
        assert!(completed[0].1, "frame 1 is a keyframe");
        assert!(!completed[1].1, "frame 2 is not");
        assert_eq!(
            completed[0].0,
            vec![0, 0, 0, 3, 0x65, 0x88, 1, 0, 0, 0, 3, 0x65, 0x40, 2]
        );
        assert_eq!(completed[1].0, vec![0, 0, 0, 3, 0x41, 0x88, 3]);
    }

    #[test]
    fn encoder_fallback_prefers_libx264_then_lgpl_friendly_encoders() {
        // The bundled Windows FFmpeg has no GPL libx264: trying it first
        // wastes seconds spawning a failing process on every take probe, so
        // Windows heads the list with the LGPL/platform encoders instead.
        #[cfg(target_os = "windows")]
        assert_eq!(H264_ENCODER_CANDIDATES[0], "libopenh264");
        #[cfg(target_os = "windows")]
        assert_eq!(H264_ENCODER_CANDIDATES[1], "h264_mf");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(H264_ENCODER_CANDIDATES[0], "libx264");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(H264_ENCODER_CANDIDATES[1], "libopenh264");
        assert!(H264_ENCODER_CANDIDATES.contains(&"libx264"));
        assert!(H264_ENCODER_CANDIDATES.contains(&"libopenh264"));
        assert!(H264_ENCODER_CANDIDATES.contains(&"h264_mf"));
        assert!(H264_ENCODER_CANDIDATES.contains(&"h264_videotoolbox"));
        assert!(H264_ENCODER_CANDIDATES.contains(&"h264_nvenc"));
        assert!(H264_ENCODER_CANDIDATES.contains(&"h264_qsv"));
        assert!(H264_ENCODER_CANDIDATES.contains(&"h264_amf"));

        let x264 = encode_video_args("libx264", "veryfast", 60);
        assert!(x264.contains(&"libx264".to_owned()));
        assert!(x264.contains(&"aud=1".to_owned()));
        let openh264 = encode_video_args("libopenh264", "veryfast", 60);
        assert!(openh264.contains(&"libopenh264".to_owned()));
        assert!(openh264.contains(&"8M".to_owned()));
        assert!(!openh264.contains(&"-preset".to_owned()));
        assert_eq!(
            probe_video_args("h264_mf", "veryfast"),
            vec![
                "-c:v".to_owned(),
                "h264_mf".to_owned(),
                "-b:v".to_owned(),
                "8M".to_owned()
            ]
        );
    }

    #[test]
    fn parser_waits_for_incomplete_nals() {
        let mut parser = AnnexBParser::default();
        assert!(parser.push(&nal(0x09, &[0xF0])).is_empty());
        assert!(
            parser.push(&nal(0x41, &[7])).is_empty(),
            "no following AUD yet"
        );
        let done = parser.finish();
        assert_eq!(done.len(), 1);
    }

    #[test]
    fn preset_scales_with_the_frame_budget() {
        assert_eq!(preset_for(1920, 1080, 60.0), "veryfast");
        assert_eq!(preset_for(2560, 1440, 60.0), "ultrafast");
        assert_eq!(preset_for(3840, 2160, 60.0), "ultrafast");
        assert_eq!(preset_for(1920, 1080, 240.0), "ultrafast");
        assert_eq!(preset_for(0, 0, f64::NAN), "veryfast");
    }

    #[test]
    fn avcc_builder_writes_the_header() {
        let avcc = avcc_from(&[0x67, 0x42, 0x00, 0x1E], &[0x68, 0xCE]);
        assert_eq!(avcc[0], 1);
        assert_eq!(&avcc[1..4], &[0x42, 0x00, 0x1E]);
        assert_eq!(avcc[4], 0xFF);
        assert_eq!(avcc[5], 0xE1);
    }

    #[test]
    fn bundled_ffmpeg_is_found_next_to_the_executable() {
        let dir = std::env::temp_dir().join(format!("ezdit-bundled-ffmpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        #[cfg(target_os = "windows")]
        let name = "ffmpeg.exe";
        #[cfg(not(target_os = "windows"))]
        let name = "ffmpeg";
        let bundled = dir.join(name);
        assert_eq!(bundled_ffmpeg_in(&dir), None);
        std::fs::write(&bundled, b"fake").expect("write fake ffmpeg");
        assert_eq!(bundled_ffmpeg_in(&dir), Some(bundled));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn frames_at(timestamps: &[f64]) -> Vec<(Vec<u8>, f64, bool)> {
        timestamps
            .iter()
            .enumerate()
            .map(|(index, pts)| (vec![index as u8], *pts, index == 0))
            .collect()
    }

    #[test]
    fn samples_use_real_pts_deltas_not_the_nominal_rate() {
        // The regression behind the 9 s drift: every sample used to be stamped with the
        // constant 1/60 duration while the PTS were the real (slower) capture times, so a
        // 30 fps webcam or 15 fps screen stream played fast and out of sync with audio.
        // Durations must come from consecutive PTS deltas so both cadences span the truth.
        for timestamps in [
            (0..=300)
                .map(|index| index as f64 / 30.0)
                .collect::<Vec<_>>(),
            (0..=150)
                .map(|index| index as f64 / 15.0)
                .collect::<Vec<_>>(),
        ] {
            let samples = FfmpegEncoder::samples_from(frames_at(&timestamps), 1.0 / 60.0);
            assert_eq!(samples.len(), timestamps.len());
            for (sample, (expected_ts, _)) in samples
                .iter()
                .zip(frames_at(&timestamps).iter().map(|(_, pts, _)| (*pts, ())))
            {
                assert!((sample.timestamp - expected_ts).abs() < 1e-12);
            }
            for pair in samples.windows(2) {
                let delta = pair[1].timestamp - pair[0].timestamp;
                assert!(
                    (pair[0].duration - delta).abs() < 1e-9,
                    "duration {} must equal the real gap {delta}",
                    pair[0].duration
                );
            }
            let span: f64 = samples.iter().map(|sample| sample.duration).sum();
            assert!(
                (span - 10.0).abs() <= 0.15,
                "10 s of frames must sum to ~10 s, got {span}"
            );
        }
        // Irregular VFR gaps are preserved exactly (static screen stretches included).
        let samples = FfmpegEncoder::samples_from(frames_at(&[0.0, 0.07, 0.5, 0.56]), 1.0 / 60.0);
        assert!((samples[0].duration - 0.07).abs() < 1e-12);
        assert!((samples[1].duration - 0.43).abs() < 1e-12);
        assert!((samples[2].duration - 0.06).abs() < 1e-12);
        assert!(
            (samples[3].duration - 0.06).abs() < 1e-12,
            "tail reuses the last gap"
        );
    }

    #[test]
    fn pending_pts_never_underflows_to_zero_or_goes_backwards() {
        // An encoder that emits one extra access unit must not rewind the timeline to 0.0:
        // that bogus stamp made the writer stretch the following frame across the whole
        // take so far (the +9 s webcam duration in the field report).
        let mut queue = PendingPts::default();
        queue.push(0.0);
        queue.push(1.0 / 30.0);
        assert_eq!(queue.pop(1.0 / 60.0), 0.0);
        assert!((queue.pop(1.0 / 60.0) - 1.0 / 30.0).abs() < 1e-12);
        let synthesised = queue.pop(1.0 / 60.0);
        assert!(
            (synthesised - (1.0 / 30.0 + 1.0 / 60.0)).abs() < 1e-12,
            "empty queue advances from the last PTS instead of 0.0, got {synthesised}"
        );
        queue.push(0.0);
        let nudged = queue.pop(1.0 / 60.0);
        assert!(
            nudged > synthesised,
            "PTS stay strictly monotonic: {nudged}"
        );
        assert_eq!(queue.len(), 0);
        assert!(queue.is_empty());
    }

    #[test]
    fn mux_args_copy_video_and_encode_aac_with_faststart() {
        let args = mux_args(
            std::path::Path::new("screen.mp4"),
            std::path::Path::new("system-audio.wav"),
            std::path::Path::new("out.mp4"),
            0.0,
        );
        for expected in [
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "+faststart",
            "screen.mp4",
            "system-audio.wav",
            "out.mp4",
        ] {
            assert!(
                args.iter().any(|arg| arg == expected),
                "missing {expected}: {args:?}"
            );
        }
        assert!(
            !args.iter().any(|arg| arg == "-af"),
            "no trim at zero offset"
        );
        let trimmed = mux_args(
            std::path::Path::new("webcam.mp4"),
            std::path::Path::new("mic.wav"),
            std::path::Path::new("out.mp4"),
            0.75,
        );
        assert!(
            trimmed
                .iter()
                .any(|arg| arg.starts_with("atrim=start=0.750000")),
            "late webcam trims the mic head: {trimmed:?}"
        );
    }

    fn recorded_asset(kind: AssetKind, file_name: &str, duration: f64) -> RecordedAsset {
        RecordedAsset {
            id: file_name
                .trim_end_matches(".mp4")
                .trim_end_matches(".wav")
                .to_owned(),
            kind,
            mime_type: if kind == AssetKind::Mic || kind == AssetKind::SystemAudio {
                "audio/wav"
            } else {
                "video/mp4"
            }
            .to_owned(),
            file_name: file_name.to_owned(),
            bytes: 512,
            duration,
            start_offset: 0.0,
            width: Some(64),
            height: Some(48),
            has_audio: false,
        }
    }

    fn take_result() -> RecordingResult {
        RecordingResult {
            id: "rec-mux".to_owned(),
            started_at: 0,
            duration: 1.0,
            surface: ezdit_capture::CaptureSurface::Monitor,
            panel_mode: ezdit_capture::PanelMode::None,
            screen: recorded_asset(AssetKind::Screen, "rec-screen.mp4", 1.0),
            webcam: Some(recorded_asset(AssetKind::Webcam, "rec-webcam.mp4", 1.0)),
            mic: Some(recorded_asset(AssetKind::Mic, "rec-mic.wav", 1.0)),
            system_audio: Some(recorded_asset(
                AssetKind::SystemAudio,
                "rec-system-audio.wav",
                1.0,
            )),
            telemetry: ezdit_core::TelemetryTrack::new(
                ezdit_core::TelemetrySource::Companion,
                64,
                48,
            ),
            telemetry_file: None,
            pip_rects: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn mux_falls_back_to_separate_tracks_when_files_are_missing() {
        // Embed failure must never lose audio: with nothing on disk the take keeps its
        // separate mic/system assets (and the four-clip placement) untouched.
        let dir = std::env::temp_dir().join(format!("ezdit-mux-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut result = take_result();
        let outcome = mux_take_audio(&mut result, &dir);
        assert_eq!(outcome, MuxOutcome::default());
        assert!(result.system_audio.is_some());
        assert!(result.mic.is_some());
        assert!(!result.screen.has_audio);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mux_embeds_audio_into_screen_and_webcam_when_ffmpeg_present() {
        if ffmpeg_command()
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("ezdit-mux-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        // Tiny generated sources: a short silent video and a short sine WAV per pair.
        for (video, audio) in [
            ("rec-screen.mp4", "rec-system-audio.wav"),
            ("rec-webcam.mp4", "rec-mic.wav"),
        ] {
            let video_ok = ffmpeg_command()
                .args(["-y", "-hide_banner", "-loglevel", "error"])
                .args(["-f", "lavfi", "-i", "color=c=black:s=64x48:r=30:d=0.5"])
                .args(["-c:v", "mpeg4", "-f", "mp4"])
                .arg(dir.join(video))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            let audio_ok = ffmpeg_command()
                .args(["-y", "-hide_banner", "-loglevel", "error"])
                .args(["-f", "lavfi", "-i", "sine=frequency=440:d=0.5"])
                .args(["-c:a", "pcm_s16le", "-f", "wav"])
                .arg(dir.join(audio))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            if !video_ok || !audio_ok {
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        }

        let mut result = take_result();
        let outcome = mux_take_audio(&mut result, &dir);
        assert!(outcome.screen_embedded, "system audio embeds into screen");
        assert!(outcome.webcam_embedded, "mic embeds into webcam");
        assert!(
            result.system_audio.is_none(),
            "no separate system clip remains"
        );
        assert!(result.mic.is_none(), "no separate mic clip remains");
        assert!(result.screen.has_audio && result.webcam.as_ref().is_some_and(|cam| cam.has_audio));
        for asset in [
            result.screen.clone(),
            result.webcam.clone().expect("webcam"),
        ] {
            let path = dir.join(&asset.file_name);
            assert_eq!(
                std::fs::metadata(&path).expect("muxed file").len(),
                asset.bytes
            );
            let probe = ffmpeg_command()
                .args(["-hide_banner", "-i"])
                .arg(&path)
                .stdin(Stdio::null())
                .output()
                .expect("probe");
            let info = String::from_utf8_lossy(&probe.stderr);
            assert!(info.contains("Audio:"), "muxed file carries audio: {info}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probed_extradata_is_served_from_the_cache_without_a_new_probe() {
        // Unique shape no other test probes: seeding the cache must make the
        // probe return the seeded payload instead of spawning `ffmpeg`
        // (which also keeps this passing on machines with no FFmpeg).
        let key = probe_key(62, 46, 23.976, "veryfast");
        remember_extradata(
            key,
            &[1, 0x42, 0, 0x1E, 0xFF, 0xE1, 0, 2, 0x68, 0xCE],
            "libx264",
        );

        let (extradata, name) = probe_extradata(62, 46, 23.976, "veryfast").expect("cached probe");
        assert_eq!(name, "libx264");
        assert_eq!(
            extradata,
            vec![1, 0x42, 0, 0x1E, 0xFF, 0xE1, 0, 2, 0x68, 0xCE]
        );

        // The setup-side prewarm for the same shape is likewise a cache hit.
        assert!(prewarm_encoder_for(62, 46, 23.976));
    }

    #[test]
    fn encodes_a_black_frame_through_ffmpeg_when_present() {
        if ffmpeg_command()
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let Ok(mut encoder) = FfmpegEncoder::new(64, 48, 30.0) else {
            return;
        };
        assert!(encoder.spec().extradata.len() >= 7);
        let frame = CapturedFrame {
            timestamp: 0.0,
            kind: AssetKind::Screen,
            width: 64,
            height: 48,
            rgba: vec![0; 64 * 48 * 4],
        };
        let mut samples = encoder.encode(&frame, 0.0).expect("encode");
        samples.extend(encoder.flush().expect("flush"));
        assert!(!samples.is_empty(), "one frame in, at least one sample out");
        assert!(samples.iter().any(|sample| sample.keyframe));
    }
}
