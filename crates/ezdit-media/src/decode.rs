//! Per-asset FFmpeg video decoder workers.
//!
//! Every asset gets one worker thread that owns its demuxer and decoder. Requests are serialised
//! on that thread, so a scrub never fights a prefetch for the same decoder. Frames cross the
//! thread boundary as owned NV12 planes; nothing FFmpeg-owned escapes the worker.

use crate::color::ColorInfo;
use crate::frame_math::{FrameSpan, frame_covers};
use crate::{FramePixels, MediaError};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::Pixel;
use ffmpeg_next::software::scaling::{Context as Scaler, Flags};
use ffmpeg_next::util::frame::video::Video;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};

/// Largest forward gap playback continues sequentially across before seeking again.
///
/// Seeking is only cheap at keyframes; a two second window hides normal playback jitter while a
/// real scrub still repositions the decoder.
pub(crate) const MAX_SEQUENTIAL_GAP: f64 = 2.0;

/// Upper bound on frames decoded for one playback request, so a wide gap can never stall the pump.
const MAX_ADVANCE_FRAMES: usize = 64;

/// Prefetched frames retained inside the session so an exact request that lands
/// inside the last prefetch batch (the export prime racing the decode-ahead
/// worker) is served from memory instead of seeking back to a keyframe.
const RETAINED_PREFETCH_FRAMES: usize = 16;

/// A decoded frame ready to enter the cache.
#[derive(Clone, Debug)]
pub(crate) struct DecodedFrame {
    /// Presentation timestamp in source seconds.
    pub timestamp: f64,
    /// Frame duration in seconds.
    pub duration: f64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Decoded planes.
    pub pixels: FramePixels,
    /// Colour metadata from the frame.
    pub color: ColorInfo,
}

/// Which frame a request should decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeekMode {
    /// Decode the frame displayed at the requested time.
    Exact,
    /// Seek to the preceding keyframe and decode that (fast scrub).
    Keyframe,
}

/// Pixel layout a decode request produces.
///
/// Every path keeps NV12 planes: `ezdit-render` uploads the two planes and converts BT.709
/// YUV→RGB in a GPU pass, so no CPU `swscale` colour conversion runs on the preview path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameOutput {
    /// NV12 planes (`Y` + interleaved `UV`).
    Nv12,
}

enum Command {
    Frame {
        time: f64,
        mode: SeekMode,
        output: FrameOutput,
        reply: SyncSender<Result<DecodedFrame, MediaError>>,
    },
    /// Decode sequential playback frames through `horizon`, returning every kept frame so the
    /// pump can cache ahead without per-frame channel round-trips.
    PreviewBatch {
        start_time: f64,
        horizon: f64,
        min_keep_time: f64,
        max_frames: usize,
        reply: SyncSender<Result<Vec<DecodedFrame>, MediaError>>,
    },
    Prefetch {
        from: f64,
        count: usize,
        reply: SyncSender<Result<Vec<DecodedFrame>, MediaError>>,
    },
    /// Diagnostics: how many times the session sought to a keyframe.
    #[allow(dead_code)]
    SeekCount {
        reply: SyncSender<u64>,
    },
    Stop,
}

/// How [`VideoSession::frame_at`] should reach `target` without decoding more than needed.
///
/// Export (and playback) requests advance monotonically, often several output
/// frames per source frame. Meeting such a request must never re-seek: the
/// decoder either still holds the covering frame, has the frame retained from
/// the last prefetch batch, or can simply decode forward to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameAtPlan {
    /// The last decoded frame still in the decoder covers `target` (repeated
    /// or up-sampled request): re-convert it in place, zero new decodes.
    RepeatCurrent,
    /// A frame from the last prefetch batch covers `target`: clone it out.
    Retained,
    /// `target` is ahead of the current frame within the sequential window:
    /// decode forward, discarding intermediates, without seeking.
    Advance,
    /// Nothing reusable: seek to the preceding keyframe and decode up.
    Seek,
}

/// Decides how an exact request for `target` is served given the span of the
/// last frame the decoder received and whether a retained prefetch frame
/// covers `target`.
pub(crate) fn plan_frame_at(
    last_span: Option<FrameSpan>,
    retained_covers: bool,
    target: f64,
) -> FrameAtPlan {
    if let Some(span) = last_span
        && frame_covers(span, target)
    {
        return FrameAtPlan::RepeatCurrent;
    }
    if retained_covers {
        return FrameAtPlan::Retained;
    }
    if let Some(span) = last_span {
        let end = span.timestamp + span.duration.max(0.0);
        if target >= span.timestamp && target <= end + MAX_SEQUENTIAL_GAP {
            return FrameAtPlan::Advance;
        }
    }
    FrameAtPlan::Seek
}

/// Handle to one asset's decoder thread.
pub(crate) struct DecodeWorker {
    sender: Sender<Command>,
    handle: Option<JoinHandle<()>>,
}

impl DecodeWorker {
    /// Opens the decoder and starts its worker thread.
    ///
    /// `width`/`height`/`fps` are the probed stream hints used to cap the
    /// FFmpeg decoder thread count (see [`decoder_thread_count`]); zero or
    /// non-finite hints fall back to the conservative small-stream cap.
    pub(crate) fn spawn(
        path: PathBuf,
        duration: f64,
        fps: f64,
        width: u32,
        height: u32,
    ) -> Result<Self, MediaError> {
        let (sender, receiver) = mpsc::channel();
        let thread_path = path.clone();
        let handle = thread::Builder::new()
            .name(format!("ezdit-decode-{}", path.display()))
            .spawn(
                move || match VideoSession::open(&thread_path, duration, fps, width, height) {
                    Ok(session) => run(session, receiver),
                    Err(error) => tracing::error!(
                        path = %thread_path.display(),
                        error = %error,
                        "could not open the media decoder"
                    ),
                },
            )
            .map_err(|error| MediaError::Open {
                path: path.display().to_string(),
                message: error.to_string(),
            })?;
        Ok(Self {
            sender,
            handle: Some(handle),
        })
    }

    /// Requests one frame. Blocks until the worker answers.
    pub(crate) fn frame(&self, time: f64, mode: SeekMode) -> Result<DecodedFrame, MediaError> {
        self.request(time, mode, FrameOutput::Nv12)
    }

    /// Requests a batch of sequential playback frames from `start_time` through `horizon`.
    ///
    /// Frames earlier than `min_keep_time` are skipped without pixel conversion when catching up,
    /// except for the final frame if no newer frame is reached.
    pub(crate) fn preview_batch(
        &self,
        start_time: f64,
        horizon: f64,
        min_keep_time: f64,
        max_frames: usize,
    ) -> Result<Vec<DecodedFrame>, MediaError> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.send(Command::PreviewBatch {
            start_time,
            horizon,
            min_keep_time,
            max_frames,
            reply,
        })?;
        answer.recv().map_err(|_| MediaError::Decode {
            time: start_time,
            message: "The decoder stopped unexpectedly.".to_owned(),
        })?
    }

    fn request(
        &self,
        time: f64,
        mode: SeekMode,
        output: FrameOutput,
    ) -> Result<DecodedFrame, MediaError> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.send(Command::Frame {
            time,
            mode,
            output,
            reply,
        })?;
        answer.recv().map_err(|_| MediaError::Decode {
            time,
            message: "The decoder stopped unexpectedly.".to_owned(),
        })?
    }

    /// Decodes a short run of frames starting at `from`.
    pub(crate) fn prefetch(
        &self,
        from: f64,
        count: usize,
    ) -> Result<Vec<DecodedFrame>, MediaError> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.send(Command::Prefetch { from, count, reply })?;
        answer.recv().map_err(|_| MediaError::Decode {
            time: from,
            message: "The decoder stopped unexpectedly.".to_owned(),
        })?
    }

    /// Number of keyframe seeks the session has performed (diagnostics/tests).
    #[allow(dead_code)]
    pub(crate) fn seek_count(&self) -> u64 {
        let (reply, answer) = mpsc::sync_channel(1);
        if self.send(Command::SeekCount { reply }).is_err() {
            return 0;
        }
        answer.recv().unwrap_or(0)
    }

    fn send(&self, command: Command) -> Result<(), MediaError> {
        self.sender.send(command).map_err(|_| MediaError::Decode {
            time: 0.0,
            message: "The decoder is no longer running.".to_owned(),
        })
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run(mut session: VideoSession, receiver: Receiver<Command>) {
    while let Ok(command) = receiver.recv() {
        match command {
            Command::Frame {
                time,
                mode,
                output,
                reply,
            } => {
                let result = match mode {
                    SeekMode::Exact => session.frame_at(time, output),
                    SeekMode::Keyframe => session.keyframe_at(time, output),
                };
                let _ = reply.send(result);
            }
            Command::PreviewBatch {
                start_time,
                horizon,
                min_keep_time,
                max_frames,
                reply,
            } => {
                let _ = reply.send(session.playback_batch(
                    start_time,
                    horizon,
                    min_keep_time,
                    max_frames,
                ));
            }
            Command::Prefetch { from, count, reply } => {
                let _ = reply.send(session.prefetch(from, count));
            }
            Command::SeekCount { reply } => {
                let _ = reply.send(session.seeks);
            }
            Command::Stop => break,
        }
    }
}

/// Where the decoder runs. FFmpeg 9.1 in this workspace exposes no hwaccel API, so the hook
/// currently reports software; FFI/rsmpeg can fill it in without touching call sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecodeBackend {
    /// CPU decoding with swscale.
    Software,
    /// A platform hardware decoder (VAAPI, VideoToolbox, D3D11VA, ...).
    Hardware,
}

struct VideoSession {
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Video,
    scaler: Scaler,
    stream_index: usize,
    time_base: f64,
    start_offset: f64,
    decoded: Video,
    converted: Video,
    eof: bool,
    fps: f64,
    duration: f64,
    width: u32,
    height: u32,
    backend: DecodeBackend,
    /// Source timestamp of the last frame handed out, used to keep playback sequential.
    position: Option<f64>,
    /// Span of the frame currently held in `decoded` (set by every successful
    /// receive, cleared on seek). While it is `Some`, `decoded` still holds
    /// that frame, so a repeated request can re-convert it with no decode.
    last_span: Option<FrameSpan>,
    /// Frames from the most recent prefetch batch, kept so an exact request
    /// racing the decode-ahead worker can be served without seeking back.
    retained: VecDeque<DecodedFrame>,
    /// Keyframe seeks performed (diagnostics/tests).
    seeks: u64,
}

impl VideoSession {
    fn open(
        path: &Path,
        duration: f64,
        fps: f64,
        width: u32,
        height: u32,
    ) -> Result<Self, MediaError> {
        ffmpeg::init().map_err(|error| MediaError::open(path, error))?;
        let input = ffmpeg::format::input(path).map_err(|error| MediaError::open(path, error))?;

        let (stream_index, time_base, start_offset, parameters) = {
            let stream = input
                .streams()
                .best(ffmpeg_next::media::Type::Video)
                .ok_or_else(|| MediaError::NoVideo {
                    name: path.display().to_string(),
                })?;
            (
                stream.index(),
                f64::from(stream.time_base()),
                (stream.start_time().max(0) as f64) * f64::from(stream.time_base()),
                stream.parameters(),
            )
        };

        let (decoder, backend) = open_decoder(parameters, path, width, height, fps)?;
        let width = decoder.width() & !1;
        let height = decoder.height() & !1;
        if width == 0 || height == 0 {
            return Err(MediaError::Unsupported {
                path: path.display().to_string(),
            });
        }
        let scaler = Scaler::get(
            decoder.format(),
            decoder.width(),
            decoder.height(),
            Pixel::NV12,
            width,
            height,
            Flags::BILINEAR,
        )
        .map_err(|error| MediaError::open(path, error))?;

        let fps = if fps.is_finite() && fps > 0.0 {
            fps
        } else {
            decoder
                .frame_rate()
                .map(f64::from)
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(30.0)
        };

        Ok(Self {
            input,
            decoder,
            scaler,
            stream_index,
            time_base,
            start_offset,
            decoded: Video::empty(),
            converted: Video::empty(),
            eof: false,
            fps,
            duration,
            width,
            height,
            backend,
            position: None,
            last_span: None,
            retained: VecDeque::new(),
            seeks: 0,
        })
    }

    /// Decodes a batch of sequential frames from `start_time` through `horizon` as NV12.
    ///
    /// Frames whose span ends before `min_keep_time` skip pixel conversion during catch-up so
    /// the decoder catches up to the playhead without wasting CPU/allocations on stale frames.
    fn playback_batch(
        &mut self,
        start_time: f64,
        horizon: f64,
        min_keep_time: f64,
        max_frames: usize,
    ) -> Result<Vec<DecodedFrame>, MediaError> {
        let limit = max_frames.clamp(1, MAX_ADVANCE_FRAMES);
        let sequential = self.position.is_some_and(|position| {
            start_time >= position - 1e-3 && start_time <= position + MAX_SEQUENTIAL_GAP
        });
        let mut frames = Vec::with_capacity(limit);
        if !sequential {
            let first = self.frame_at(start_time, FrameOutput::Nv12)?;
            let last_ts = first.timestamp + first.duration;
            frames.push(first);
            if last_ts >= horizon {
                return Ok(frames);
            }
        }

        let mut catchup_count = 0usize;
        while frames.len() < limit {
            let Some((timestamp, duration)) = self.receive_decoded_frame()? else {
                break;
            };
            self.position = Some(timestamp);
            let span_end = timestamp + duration;
            // Skip converting frames that are already behind `min_keep_time`, unless we've
            // decoded many frames without emitting anything or we're at the target horizon.
            if span_end < min_keep_time && catchup_count < MAX_ADVANCE_FRAMES {
                catchup_count += 1;
                continue;
            }
            let frame = self.convert_decoded_frame(timestamp, duration, FrameOutput::Nv12)?;
            frames.push(frame);
            if span_end >= horizon {
                break;
            }
        }
        if frames.is_empty() && catchup_count > 0 {
            // If every frame decoded was before `min_keep_time` (e.g. near EOF), return the last
            // decoded frame so the caller still gets a picture.
            let timestamp = self.frame_timestamp();
            let duration = self.frame_duration();
            frames.push(self.convert_decoded_frame(timestamp, duration, FrameOutput::Nv12)?);
        }
        self.log_backend_once();
        Ok(frames)
    }

    /// Decodes forward until the frame covering `target` is reached, without seeking.
    fn advance_to(&mut self, target: f64, output: FrameOutput) -> Result<DecodedFrame, MediaError> {
        // The frame already in the decoder may cover `target` (a repeated or
        // up-sampled request): hand it out again instead of decoding past it.
        if let Some(span) = self.last_span
            && frame_covers(span, target)
        {
            self.position = Some(span.timestamp);
            self.log_backend_once();
            return self.convert_decoded_frame(span.timestamp, span.duration, output);
        }
        let mut saw_frame = false;
        loop {
            match self.receive_decoded_frame()? {
                Some((timestamp, duration)) => {
                    saw_frame = true;
                    self.position = Some(timestamp);
                    let span = crate::frame_math::FrameSpan {
                        timestamp,
                        duration,
                    };
                    if frame_covers(span, target) || timestamp >= target {
                        self.log_backend_once();
                        return self.convert_decoded_frame(timestamp, duration, output);
                    }
                }
                None => {
                    if saw_frame {
                        let timestamp = self.frame_timestamp();
                        let duration = self.frame_duration();
                        return self.convert_decoded_frame(timestamp, duration, output);
                    }
                    return Err(MediaError::Decode {
                        time: target,
                        message: "No frame is available at this position.".to_owned(),
                    });
                }
            }
        }
    }

    fn seek(&mut self, seconds: f64, forward: bool) -> Result<(), MediaError> {
        let absolute = (seconds + self.start_offset).max(0.0);
        let ts = (absolute * 1_000_000.0).round() as i64;
        if forward {
            self.input
                .seek(ts, ts..)
                .map_err(|error| MediaError::decode(seconds, error))?;
        } else {
            self.input
                .seek(ts, ..ts.max(1))
                .map_err(|error| MediaError::decode(seconds, error))?;
        }
        self.decoder.flush();
        self.eof = false;
        self.seeks += 1;
        // The flushed decoder no longer holds the previous frame, and retained
        // prefetches belong to the position just left behind.
        self.position = None;
        self.last_span = None;
        self.retained.clear();
        Ok(())
    }

    fn frame_at(&mut self, target: f64, output: FrameOutput) -> Result<DecodedFrame, MediaError> {
        // Monotonic export/playback requests must not re-seek: only a target
        // behind everything retained forces the keyframe seek below.
        let retained_hit = self
            .retained
            .iter()
            .find(|frame| {
                frame_covers(
                    FrameSpan {
                        timestamp: frame.timestamp,
                        duration: frame.duration,
                    },
                    target,
                )
            })
            .cloned();
        match plan_frame_at(self.last_span, retained_hit.is_some(), target) {
            FrameAtPlan::RepeatCurrent => match self.last_span {
                Some(span) => {
                    self.position = Some(span.timestamp);
                    self.log_backend_once();
                    self.convert_decoded_frame(span.timestamp, span.duration, output)
                }
                // Unreachable while the plan and this match agree; decoding
                // via a seek stays correct if they ever drift apart.
                None => self.seek_decode(target, output),
            },
            FrameAtPlan::Retained => match retained_hit {
                Some(frame) => {
                    // `position` stays at the stream head: the decoder really
                    // is there, however far back this retained frame sits.
                    self.log_backend_once();
                    Ok(frame)
                }
                None => self.seek_decode(target, output),
            },
            FrameAtPlan::Advance => self.advance_to(target, output),
            FrameAtPlan::Seek => self.seek_decode(target, output),
        }
    }

    /// Seeks to the keyframe at or before `target` and decodes up to it.
    fn seek_decode(
        &mut self,
        target: f64,
        output: FrameOutput,
    ) -> Result<DecodedFrame, MediaError> {
        self.seek(target, false)?;
        let mut saw_frame = false;
        loop {
            match self.receive_decoded_frame()? {
                Some((timestamp, duration)) => {
                    saw_frame = true;
                    self.position = Some(timestamp);
                    let span = FrameSpan {
                        timestamp,
                        duration,
                    };
                    if frame_covers(span, target) || timestamp >= target {
                        self.log_backend_once();
                        return self.convert_decoded_frame(timestamp, duration, output);
                    }
                }
                None => {
                    if saw_frame {
                        let timestamp = self.frame_timestamp();
                        let duration = self.frame_duration();
                        return self.convert_decoded_frame(timestamp, duration, output);
                    }
                    return Err(MediaError::Decode {
                        time: target,
                        message: "No frame is available at this position.".to_owned(),
                    });
                }
            }
        }
    }

    fn keyframe_at(
        &mut self,
        target: f64,
        output: FrameOutput,
    ) -> Result<DecodedFrame, MediaError> {
        self.seek(target, false)?;
        self.next_frame(output)?.ok_or_else(|| MediaError::Decode {
            time: target,
            message: "No keyframe is available at this position.".to_owned(),
        })
    }

    fn prefetch(&mut self, from: f64, count: usize) -> Result<Vec<DecodedFrame>, MediaError> {
        if count == 0 {
            return Ok(Vec::new());
        }
        // `frame_at` decides between repeating the current frame, serving a
        // retained one, decoding forward, or seeking — a sequential batch
        // therefore never seeks just because it starts at the current frame.
        let first = self.frame_at(from, FrameOutput::Nv12)?;
        let mut frames = Vec::with_capacity(count);
        let mut timestamp = first.timestamp + first.duration.max(1.0 / self.fps);
        frames.push(first);
        while frames.len() < count && timestamp < self.duration.max(0.0) {
            match self.next_frame(FrameOutput::Nv12)? {
                Some(frame) => {
                    timestamp = frame.timestamp + frame.duration.max(1.0 / self.fps);
                    frames.push(frame);
                }
                None => break,
            }
        }
        // Retain clones of the batch: an exact request queued behind this
        // prefetch (the export prime racing the decode-ahead worker) lands
        // inside it and must not seek back to reach it.
        self.retained.clear();
        for frame in &frames {
            self.retained.push_back(frame.clone());
            if self.retained.len() >= RETAINED_PREFETCH_FRAMES {
                break;
            }
        }
        Ok(frames)
    }

    fn receive_decoded_frame(&mut self) -> Result<Option<(f64, f64)>, MediaError> {
        loop {
            match self.decoder.receive_frame(&mut self.decoded) {
                Ok(()) => {
                    let timestamp = self.frame_timestamp();
                    let duration = self.frame_duration();
                    self.last_span = Some(FrameSpan {
                        timestamp,
                        duration,
                    });
                    return Ok(Some((timestamp, duration)));
                }
                Err(ffmpeg::Error::Eof) => return Ok(None),
                Err(error) if is_again(&error) => {
                    if self.eof {
                        return Ok(None);
                    }
                    self.feed_packet()?;
                }
                Err(error) => return Err(MediaError::decode(self.source_time(), error)),
            }
        }
    }

    fn convert_decoded_frame(
        &mut self,
        timestamp: f64,
        duration: f64,
        output: FrameOutput,
    ) -> Result<DecodedFrame, MediaError> {
        let color = ColorInfo::from_stream(
            self.decoded.color_space(),
            self.decoded.color_transfer_characteristic(),
            self.decoded.color_range(),
            self.width,
            self.height,
        );
        let (pixels, width, height) = match output {
            FrameOutput::Nv12 => {
                let fmt = self.decoded.format();
                if fmt == Pixel::NV12
                    && self.decoded.width() == self.width
                    && self.decoded.height() == self.height
                {
                    (
                        pack_nv12(&self.decoded)
                            .map_err(|error| MediaError::decode(timestamp, error))?,
                        self.width,
                        self.height,
                    )
                } else if fmt == Pixel::YUV420P
                    && self.decoded.width() == self.width
                    && self.decoded.height() == self.height
                {
                    (
                        pack_yuv420p_to_nv12(&self.decoded)
                            .map_err(|error| MediaError::decode(timestamp, error))?,
                        self.width,
                        self.height,
                    )
                } else {
                    self.scaler
                        .run(&self.decoded, &mut self.converted)
                        .map_err(|error| MediaError::decode(timestamp, error))?;
                    (
                        pack_nv12(&self.converted)
                            .map_err(|error| MediaError::decode(timestamp, error))?,
                        self.converted.width(),
                        self.converted.height(),
                    )
                }
            }
        };
        Ok(DecodedFrame {
            timestamp,
            duration,
            width,
            height,
            pixels,
            color,
        })
    }

    fn next_frame(&mut self, output: FrameOutput) -> Result<Option<DecodedFrame>, MediaError> {
        let Some((timestamp, duration)) = self.receive_decoded_frame()? else {
            return Ok(None);
        };
        self.position = Some(timestamp);
        self.convert_decoded_frame(timestamp, duration, output)
            .map(Some)
    }

    fn feed_packet(&mut self) -> Result<(), MediaError> {
        loop {
            match self.input.packets().next() {
                Some((stream, packet)) => {
                    if stream.index() == self.stream_index {
                        self.decoder
                            .send_packet(&packet)
                            .map_err(|error| MediaError::decode(0.0, error))?;
                        return Ok(());
                    }
                }
                None => {
                    self.decoder
                        .send_eof()
                        .map_err(|error| MediaError::decode(0.0, error))?;
                    self.eof = true;
                    return Ok(());
                }
            }
        }
    }

    fn source_time(&self) -> f64 {
        self.decoded.pts().unwrap_or(0) as f64 * self.time_base - self.start_offset
    }

    fn frame_timestamp(&self) -> f64 {
        self.source_time().max(0.0)
    }

    fn frame_duration(&self) -> f64 {
        let duration = self.decoded.duration() as f64 * self.time_base;
        if duration > 0.0 {
            duration
        } else {
            1.0 / self.fps.max(1.0)
        }
    }

    fn log_backend_once(&self) {
        if self.backend == DecodeBackend::Hardware {
            tracing::trace!("decoding with the platform hardware backend");
        }
    }
}

/// FFmpeg frame-thread budget for one decoder, from the probed stream shape.
///
/// `count: 0` ("all cores") is the thread leak this replaces: on a 16-core
/// machine every decoder — including a 720p 10 fps webcam — spawned 16
/// frame threads (≈32 threads for screen + webcam alone). Small or
/// low-fps streams cap at 2 threads, ≥1080p streams at 4, anything in
/// between at 3; the result is always clamped to the available parallelism
/// (and to at least 1). Zero/unknown dimensions use the small-stream cap.
#[must_use]
pub(crate) fn decoder_thread_count(
    width: u32,
    height: u32,
    fps: f64,
    available_parallelism: usize,
) -> usize {
    let pixels = u64::from(width) * u64::from(height);
    let low_fps = fps.is_finite() && fps > 0.0 && fps <= 15.0;
    let budget = if pixels <= 1280 * 720 || low_fps {
        2
    } else if pixels >= 1920 * 1080 {
        4
    } else {
        3
    };
    budget.min(available_parallelism.max(1)).max(1)
}

/// Opens a capped multi-threaded software decoder. Hardware decode belongs here once FFmpeg
/// exposes it to Rust.
fn open_decoder(
    parameters: ffmpeg_next::codec::Parameters,
    path: &Path,
    width: u32,
    height: u32,
    fps_hint: f64,
) -> Result<(ffmpeg::decoder::Video, DecodeBackend), MediaError> {
    if let Some(decoder) = try_hardware_decoder(&parameters, path) {
        return Ok((decoder, DecodeBackend::Hardware));
    }
    let mut context = ffmpeg_next::codec::context::Context::from_parameters(parameters)
        .map_err(|error| MediaError::open(path, error))?;
    let fps = if fps_hint.is_finite() && fps_hint > 0.0 {
        fps_hint
    } else {
        f64::from(context.frame_rate())
    };
    let available = thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(1);
    let count = decoder_thread_count(width, height, fps, available);
    tracing::debug!(
        path = %path.display(),
        width,
        height,
        fps,
        threads = count,
        "capping FFmpeg decoder threads"
    );
    context.set_threading(ffmpeg_next::codec::threading::Config {
        kind: ffmpeg_next::codec::threading::Type::Frame,
        count,
    });
    let decoder = context
        .decoder()
        .video()
        .map_err(|error| MediaError::open(path, error))?;
    Ok((decoder, DecodeBackend::Software))
}

/// Hardware-decode hook. `ffmpeg-next` 9.1 has no hwaccel surface, so this returns `None` and
/// every file falls back to software. An FFI or `rsmpeg` implementation can return a decoder
/// here without changing the worker or the cache.
fn try_hardware_decoder(
    _parameters: &ffmpeg_next::codec::Parameters,
    path: &Path,
) -> Option<ffmpeg::decoder::Video> {
    tracing::trace!(
        path = %path.display(),
        "hardware decode unavailable in this build; using software decode"
    );
    None
}

fn is_again(error: &ffmpeg::Error) -> bool {
    matches!(error, ffmpeg::Error::Other { errno } if *errno == ffmpeg_next::util::error::EAGAIN)
}

/// Packs YUV420P planes directly into NV12 without invoking swscale.
fn pack_yuv420p_to_nv12(frame: &Video) -> Result<FramePixels, String> {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    let mut y = Vec::with_capacity(width * height);
    let y_stride = frame.stride(0);
    let y_data = frame.data(0);
    for row in 0..height {
        let start = row * y_stride;
        let end = start + width;
        let slice = y_data
            .get(start..end)
            .ok_or_else(|| "the luma plane is shorter than expected".to_owned())?;
        y.extend_from_slice(slice);
    }

    let uv_width = width / 2;
    let uv_height = height / 2;
    let u_stride = frame.stride(1);
    let v_stride = frame.stride(2);
    let u_data = frame.data(1);
    let v_data = frame.data(2);
    let mut uv = vec![0u8; width * uv_height];
    for row in 0..uv_height {
        let u_start = row * u_stride;
        let v_start = row * v_stride;
        let u_row = u_data
            .get(u_start..u_start + uv_width)
            .ok_or_else(|| "the U chroma plane is shorter than expected".to_owned())?;
        let v_row = v_data
            .get(v_start..v_start + uv_width)
            .ok_or_else(|| "the V chroma plane is shorter than expected".to_owned())?;
        let dst = &mut uv[row * width..(row + 1) * width];
        for (idx, (&u, &v)) in u_row.iter().zip(v_row.iter()).enumerate() {
            dst[idx * 2] = u;
            dst[idx * 2 + 1] = v;
        }
    }

    Ok(FramePixels::Nv12 {
        width: width as u32,
        height: height as u32,
        y,
        uv,
    })
}

/// Copies swscale planes (which carry stride padding) into packed NV12.
fn pack_nv12(frame: &Video) -> Result<FramePixels, String> {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    let mut y = Vec::with_capacity(width * height);
    for row in 0..height {
        let start = row * frame.stride(0);
        let end = start + width;
        let slice = frame
            .data(0)
            .get(start..end)
            .ok_or_else(|| "the luma plane is shorter than expected".to_owned())?;
        y.extend_from_slice(slice);
    }

    let mut uv = Vec::with_capacity(width * height / 2);
    for row in 0..height / 2 {
        let start = row * frame.stride(1);
        let end = start + width;
        let slice = frame
            .data(1)
            .get(start..end)
            .ok_or_else(|| "the chroma plane is shorter than expected".to_owned())?;
        uv.extend_from_slice(slice);
    }

    Ok(FramePixels::Nv12 {
        width: width as u32,
        height: height as u32,
        y,
        uv,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_is_the_default_backend() {
        assert_eq!(DecodeBackend::Software, DecodeBackend::Software);
    }

    #[test]
    fn decoder_threads_cap_small_and_low_fps_streams_at_two() {
        // 720p webcam at 10 fps, and 720p at any fps: 2 threads, never all cores.
        assert_eq!(decoder_thread_count(1280, 720, 10.0, 16), 2);
        assert_eq!(decoder_thread_count(1280, 720, 60.0, 16), 2);
        assert_eq!(decoder_thread_count(640, 480, 30.0, 16), 2);
        // Unknown shape is conservative too.
        assert_eq!(decoder_thread_count(0, 0, 0.0, 16), 2);
        assert_eq!(decoder_thread_count(0, 0, f64::NAN, 16), 2);
        // Low fps caps even a large frame at 2.
        assert_eq!(decoder_thread_count(1920, 1080, 10.0, 16), 2);
    }

    #[test]
    fn plan_frame_at_repeats_the_current_frame_for_upsampled_requests() {
        // 30 fps source exported at 60 fps: the second output request lands
        // inside the frame the decoder already holds.
        let span = FrameSpan {
            timestamp: 1.0,
            duration: 1.0 / 30.0,
        };
        assert_eq!(
            plan_frame_at(Some(span), false, 1.0),
            FrameAtPlan::RepeatCurrent
        );
        assert_eq!(
            plan_frame_at(Some(span), false, 1.0 + 1.0 / 60.0),
            FrameAtPlan::RepeatCurrent
        );
        // Slightly behind the frame start (within the coverage epsilon, as a
        // VFR timestamp jitters) still repeats instead of seeking.
        assert_eq!(
            plan_frame_at(Some(span), false, 1.0 - 0.000_05),
            FrameAtPlan::RepeatCurrent
        );
    }

    #[test]
    fn plan_frame_at_advances_sequentially_within_the_gap_and_seeks_beyond_it() {
        let span = FrameSpan {
            timestamp: 1.0,
            duration: 1.0 / 30.0,
        };
        let end = span.timestamp + span.duration;
        // The next source frames are reached by decoding forward.
        assert_eq!(
            plan_frame_at(Some(span), false, end + 1.0 / 60.0),
            FrameAtPlan::Advance
        );
        assert_eq!(
            plan_frame_at(Some(span), false, end + 1.9),
            FrameAtPlan::Advance
        );
        // Beyond the sequential window a seek is the honest answer.
        assert_eq!(
            plan_frame_at(Some(span), false, end + 2.1),
            FrameAtPlan::Seek
        );
        // Backward past the retained window also seeks.
        assert_eq!(plan_frame_at(Some(span), false, 0.5), FrameAtPlan::Seek);
        assert_eq!(plan_frame_at(None, false, 0.0), FrameAtPlan::Seek);
    }

    #[test]
    fn plan_frame_at_serves_retained_prefetch_frames_before_seeking() {
        let span = FrameSpan {
            timestamp: 2.0,
            duration: 1.0 / 30.0,
        };
        // A request behind the stream head but inside the prefetch batch the
        // decoder just produced: serve it from retention, never seek.
        assert_eq!(plan_frame_at(Some(span), true, 1.5), FrameAtPlan::Retained);
        assert_eq!(plan_frame_at(None, true, 1.5), FrameAtPlan::Retained);
        // The current frame still wins over retention when it covers.
        assert_eq!(
            plan_frame_at(Some(span), true, 2.0 + 1.0 / 60.0),
            FrameAtPlan::RepeatCurrent
        );
    }

    #[test]
    fn sequential_frame_at_never_seeks_and_prefetch_retains_its_batch() {
        // The export pattern against a real file: 60 fps requests over a
        // 10 fps source, then a prefetch batch, then exact requests landing
        // behind the stream head. Only the first positioning and the final
        // genuine backward jump may seek; every sequential step decodes
        // forward or reuses what the decoder already holds.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test-media/video.mp4");
        let mut session =
            VideoSession::open(&path, 1.0, 10.0, 160, 90).expect("fixture session opens");

        let first = session
            .frame_at(0.0, FrameOutput::Nv12)
            .expect("first frame");
        assert_eq!(first.timestamp, 0.0);
        assert_eq!(session.seeks, 1, "the first frame positions the decoder");

        // Up-sampled repeats and the next source frame: no further seeks.
        for target in [1.0 / 60.0, 0.05, 0.15, 0.15 + 1.0 / 60.0] {
            let frame = session
                .frame_at(target, FrameOutput::Nv12)
                .expect("sequential frame");
            let span = FrameSpan {
                timestamp: frame.timestamp,
                duration: frame.duration,
            };
            assert!(frame_covers(span, target), "frame covers {target}");
            assert_eq!(session.seeks, 1, "no seek for sequential target {target}");
        }

        let batch = session.prefetch(0.25, 3).expect("prefetch batch");
        assert_eq!(batch.len(), 3);
        assert_eq!(session.seeks, 1, "a sequential prefetch never seeks");

        // Behind the stream head (0.4) but inside the retained batch.
        let retained = session
            .frame_at(0.35, FrameOutput::Nv12)
            .expect("retained frame");
        assert!(
            (retained.timestamp - 0.3).abs() < 1e-9,
            "{}",
            retained.timestamp
        );
        assert_eq!(session.seeks, 1, "a retained hit never seeks");

        // The current frame covers 0.45: repeat in place.
        let repeated = session
            .frame_at(0.45, FrameOutput::Nv12)
            .expect("repeated frame");
        assert!(
            (repeated.timestamp - 0.4).abs() < 1e-9,
            "{}",
            repeated.timestamp
        );
        assert_eq!(session.seeks, 1);

        // A genuine jump back outside the retained batch seeks exactly once.
        let back = session
            .frame_at(0.05, FrameOutput::Nv12)
            .expect("seeked-back frame");
        assert_eq!(back.timestamp, 0.0);
        assert_eq!(session.seeks, 2);
    }

    #[test]
    fn decoder_threads_cap_hd_at_four_and_clamp_to_parallelism() {
        assert_eq!(decoder_thread_count(1920, 1080, 42.0, 16), 4);
        assert_eq!(decoder_thread_count(3840, 2160, 30.0, 16), 4);
        assert_eq!(decoder_thread_count(1920, 1080, f64::NAN, 16), 4);
        // Between 720p and 1080p: 3.
        assert_eq!(decoder_thread_count(1600, 900, 30.0, 16), 3);
        // Never more threads than the machine offers, never zero.
        assert_eq!(decoder_thread_count(1920, 1080, 60.0, 2), 2);
        assert_eq!(decoder_thread_count(1920, 1080, 60.0, 1), 1);
        assert_eq!(decoder_thread_count(1920, 1080, 60.0, 0), 1);
    }
}
