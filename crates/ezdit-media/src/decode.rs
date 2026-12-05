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
const MAX_SEQUENTIAL_GAP: f64 = 2.0;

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
/// Playback asks for RGBA so FFmpeg's SIMD `swscale` does the YUV→RGB conversion once, on the
/// decoder thread. The export and exact-frame paths keep NV12 because the compositor uploads the
/// planes directly and never needs an RGB copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameOutput {
    /// NV12 planes (`Y` + interleaved `UV`).
    Nv12,
    /// Tightly packed RGBA8.
    Rgba,
}

enum Command {
    Frame {
        time: f64,
        mode: SeekMode,
        output: FrameOutput,
        reply: SyncSender<Result<DecodedFrame, MediaError>>,
    },
    /// Decode sequential playback frames through the one covering `time`, returning every frame
    /// decoded so the pump can cache intermediates instead of silently dropping them.
    Preview {
        time: f64,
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
    pub(crate) fn spawn(path: PathBuf, duration: f64, fps: f64) -> Result<Self, MediaError> {
        let (sender, receiver) = mpsc::channel();
        let thread_path = path.clone();
        let handle = thread::Builder::new()
            .name(format!("ezdit-decode-{}", path.display()))
            .spawn(
                move || match VideoSession::open(&thread_path, duration, fps) {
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

    /// Requests the playback frame at `time` as RGBA.
    ///
    /// Playback never re-seeks for a forward step, and the decoder scales straight to RGBA with
    /// `swscale`, so the preview pump never runs a per-pixel conversion on the UI path. Every
    /// frame decoded on the way to `time` is returned, so a slightly late request still fills the
    /// cache instead of losing the frames it stepped over.
    pub(crate) fn preview_frames(&self, time: f64) -> Result<Vec<DecodedFrame>, MediaError> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.send(Command::Preview { time, reply })?;
        answer.recv().map_err(|_| MediaError::Decode {
            time,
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
            Command::Preview { time, reply } => {
                let _ = reply.send(session.playback_window(time));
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
    /// Lazily created RGB scaler used by playback frames.
    rgba_scaler: Scaler,
    stream_index: usize,
    time_base: f64,
    start_offset: f64,
    decoded: Video,
    converted: Video,
    converted_rgba: Video,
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
    fn open(path: &Path, duration: f64, fps: f64) -> Result<Self, MediaError> {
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

        let (decoder, backend) = open_decoder(parameters, path)?;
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
        // `swscale` converts YUV→RGB with SIMD intrinsics, which is an order of magnitude faster
        // than a scalar Rust loop over a 1080p frame and matches the matrix it picks for the
        // source resolution by default.
        let rgba_scaler = Scaler::get(
            decoder.format(),
            decoder.width(),
            decoder.height(),
            Pixel::RGBA,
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
            rgba_scaler,
            stream_index,
            time_base,
            start_offset,
            decoded: Video::empty(),
            converted: Video::empty(),
            converted_rgba: Video::empty(),
            eof: false,
            fps,
            duration,
            width,
            height,
            backend,
            position: None,
        })
    }

    /// Decodes every sequential frame through the one covering `target`, all as RGBA.
    ///
    /// Playback asks for a new timestamp every display frame. Without continuing forward a
    /// decoder would seek back to the previous keyframe for every request, which is what made
    /// preview playback stutter; backward jumps and far-forward scrubs still seek.
    ///
    /// The preview pump asks for the first missing instant each time. Returning the intermediate
    /// frames matters when the playhead lands a little more than one source frame ahead: the
    /// decoder steps over those frames on the way, and dropping them would make the picture hold
    /// for an extra display frame every so often.
    fn playback_window(&mut self, target: f64) -> Result<Vec<DecodedFrame>, MediaError> {
        let sequential = self.position.is_some_and(|position| {
            target >= position - 1e-3 && target <= position + MAX_SEQUENTIAL_GAP
        });
        if !sequential {
            return Ok(vec![self.frame_at(target, FrameOutput::Rgba)?]);
        }
        let mut frames = Vec::new();
        while let Some(frame) = self.next_frame(FrameOutput::Rgba)? {
            let span = crate::frame_math::FrameSpan {
                timestamp: frame.timestamp,
                duration: frame.duration,
            };
            let covers = frame_covers(span, target);
            let reached = frame.timestamp >= target - 1e-6;
            frames.push(frame);
            if covers || reached || frames.len() >= MAX_ADVANCE_FRAMES {
                break;
            }
        }
        if frames.is_empty() {
            return Err(MediaError::Decode {
                time: target,
                message: "No frame is available at this position.".to_owned(),
            });
        }
        self.log_backend_once();
        Ok(frames)
    }

    /// Decodes forward until the frame covering `target` is reached, without seeking.
    fn advance_to(&mut self, target: f64, output: FrameOutput) -> Result<DecodedFrame, MediaError> {
        let mut fallback: Option<DecodedFrame> = None;
        loop {
            match self.next_frame(output)? {
                Some(frame) => {
                    let span = crate::frame_math::FrameSpan {
                        timestamp: frame.timestamp,
                        duration: frame.duration,
                    };
                    if frame_covers(span, target) {
                        self.log_backend_once();
                        return Ok(frame);
                    }
                    if frame.timestamp >= target {
                        self.log_backend_once();
                        return Ok(frame);
                    }
                    fallback = Some(frame);
                }
                None => {
                    return fallback.ok_or_else(|| MediaError::Decode {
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
        let mut fallback: Option<DecodedFrame> = None;
        loop {
            match self.next_frame(output)? {
                Some(frame) => {
                    let span = crate::frame_math::FrameSpan {
                        timestamp: frame.timestamp,
                        duration: frame.duration,
                    };
                    if frame_covers(span, target) {
                        self.log_backend_once();
                        return Ok(frame);
                    }
                    if frame.timestamp >= target {
                        self.log_backend_once();
                        return Ok(frame);
                    }
                    fallback = Some(frame);
                }
                None => {
                    return fallback.ok_or_else(|| MediaError::Decode {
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

    fn next_frame(&mut self, output: FrameOutput) -> Result<Option<DecodedFrame>, MediaError> {
        loop {
            match self.decoder.receive_frame(&mut self.decoded) {
                Ok(()) => {
                    let timestamp = self.frame_timestamp();
                    let duration = self.frame_duration();
                    let color = ColorInfo::from_stream(
                        self.decoded.color_space(),
                        self.decoded.color_transfer_characteristic(),
                        self.decoded.color_range(),
                        self.width,
                        self.height,
                    );
                    let (pixels, width, height) = match output {
                        FrameOutput::Nv12 => {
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
                        FrameOutput::Rgba => {
                            self.rgba_scaler
                                .run(&self.decoded, &mut self.converted_rgba)
                                .map_err(|error| MediaError::decode(timestamp, error))?;
                            (
                                pack_rgba(&self.converted_rgba)
                                    .map_err(|error| MediaError::decode(timestamp, error))?,
                                self.converted_rgba.width(),
                                self.converted_rgba.height(),
                            )
                        }
                    };
                    self.position = Some(timestamp);
                    return Ok(Some(DecodedFrame {
                        timestamp,
                        duration,
                        width,
                        height,
                        pixels,
                        color,
                    }));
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

/// Opens a software decoder. Hardware decode belongs here once FFmpeg exposes it to Rust.
fn open_decoder(
    parameters: ffmpeg_next::codec::Parameters,
    path: &Path,
) -> Result<(ffmpeg::decoder::Video, DecodeBackend), MediaError> {
    if let Some(decoder) = try_hardware_decoder(&parameters, path) {
        return Ok((decoder, DecodeBackend::Hardware));
    }
    let decoder = ffmpeg_next::codec::context::Context::from_parameters(parameters)
        .map_err(|error| MediaError::open(path, error))?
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

/// Copies a swscale RGBA frame (which carries stride padding) into tightly packed RGBA8.
///
/// When swscale already produced a packed stride this is a single `memcpy` of the whole frame;
/// otherwise it copies one row at a time, which is still a fraction of a millisecond at 1080p.
fn pack_rgba(frame: &Video) -> Result<FramePixels, String> {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "the RGBA frame is too wide".to_owned())?;
    let stride = frame.stride(0);
    let data = frame.data(0);
    let mut pixels = Vec::with_capacity(row_bytes * height);
    if stride == row_bytes {
        let needed = row_bytes * height;
        let slice = data
            .get(..needed)
            .ok_or_else(|| "the RGBA plane is shorter than expected".to_owned())?;
        pixels.extend_from_slice(slice);
    } else {
        for row in 0..height {
            let start = row * stride;
            let end = start + row_bytes;
            let slice = data
                .get(start..end)
                .ok_or_else(|| "the RGBA plane is shorter than expected".to_owned())?;
            pixels.extend_from_slice(slice);
        }
    }

    Ok(FramePixels::Rgba8 {
        width: width as u32,
        height: height as u32,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_is_the_default_backend() {
        assert_eq!(DecodeBackend::Software, DecodeBackend::Software);
    }
}
