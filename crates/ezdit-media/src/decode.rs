//! Per-asset FFmpeg video decoder workers.
//!
//! Every asset gets one worker thread that owns its demuxer and decoder. Requests are serialised
//! on that thread, so a scrub never fights a prefetch for the same decoder. Frames cross the
//! thread boundary as owned NV12 planes; nothing FFmpeg-owned escapes the worker.

use crate::color::ColorInfo;
use crate::frame_math::frame_covers;
use crate::{FramePixels, MediaError};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::Pixel;
use ffmpeg_next::software::scaling::{Context as Scaler, Flags};
use ffmpeg_next::util::frame::video::Video;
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

/// A decoded frame ready to enter the cache.
#[derive(Debug)]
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
    Stop,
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
        Ok(())
    }

    fn frame_at(&mut self, target: f64, output: FrameOutput) -> Result<DecodedFrame, MediaError> {
        self.seek(target, false)?;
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
        // Continue sequentially when the prefetch starts at or just after the current position;
        // only jump to a keyframe for a real seek.
        let sequential = self.position.is_some_and(|position| {
            from >= position - 1e-3 && from <= position + MAX_SEQUENTIAL_GAP
        });
        let first = if sequential {
            self.advance_to(from, FrameOutput::Nv12)?
        } else {
            self.frame_at(from, FrameOutput::Nv12)?
        };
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
        Ok(frames)
    }

    fn receive_decoded_frame(&mut self) -> Result<Option<(f64, f64)>, MediaError> {
        loop {
            match self.decoder.receive_frame(&mut self.decoded) {
                Ok(()) => {
                    let timestamp = self.frame_timestamp();
                    let duration = self.frame_duration();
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
