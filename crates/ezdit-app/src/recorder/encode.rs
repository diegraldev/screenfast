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

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;

use ezdit_capture::{
    AssetKind, CaptureError, CapturedFrame, EncodedSample, EncoderFactory,
    VideoEncoder as CaptureVideoEncoder, VideoSpec,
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
/// installed), then the LGPL `libopenh264` shipped with the Windows build,
/// then platform/hardware encoders. Each candidate is verified with a
/// one-frame probe encode before it is trusted.
const H264_ENCODER_CANDIDATES: &[&str] = &[
    "libx264",
    "libopenh264",
    "h264_mf",
    "h264_videotoolbox",
    "h264_nvenc",
    "h264_qsv",
    "h264_amf",
];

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
    pending_pts: VecDeque<f64>,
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
            pending_pts: VecDeque::new(),
            finished: false,
        })
    }

    fn drain(&mut self) -> Vec<(Vec<u8>, f64, bool)> {
        let mut completed = Vec::new();
        while let Ok(chunk) = self.chunks.try_recv() {
            completed.extend(self.parser.push(&chunk));
        }
        completed
            .into_iter()
            .map(|(data, keyframe)| {
                let pts = self.pending_pts.pop_front().unwrap_or(0.0);
                (data, pts, keyframe)
            })
            .collect()
    }

    fn to_samples(&self, frames: Vec<(Vec<u8>, f64, bool)>) -> Vec<EncodedSample> {
        let duration = if self.frame_rate > 0.0 {
            1.0 / self.frame_rate
        } else {
            0.0
        };
        frames
            .into_iter()
            .map(|(data, pts, keyframe)| EncodedSample {
                timestamp: pts,
                duration,
                keyframe,
                data,
            })
            .collect()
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
        self.pending_pts.push_back(pts);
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
        let frames = frames
            .into_iter()
            .map(|(data, keyframe)| {
                let pts = self.pending_pts.pop_front().unwrap_or(0.0);
                (data, pts, keyframe)
            })
            .collect::<Vec<_>>();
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
/// Encoders are tried in [`H264_ENCODER_CANDIDATES`] order; the first whose
/// one-frame encode succeeds and reports SPS/PPS wins. This is what lets a
/// fresh Windows install (LGPL FFmpeg, no GPL `libx264`) fall through to
/// `libopenh264` or a platform encoder instead of failing outright.
fn probe_extradata(
    width: u32,
    height: u32,
    frame_rate: f64,
    preset: &str,
) -> Result<(Vec<u8>, &'static str), CaptureError> {
    let mut start_error: Option<String> = None;
    for &name in H264_ENCODER_CANDIDATES {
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
            return Ok((avcc_from(&sps, &pps), name));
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
#[derive(Default)]
struct AnnexBParser {
    buffer: Vec<u8>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    current: Vec<u8>,
    current_keyframe: bool,
    has_slice: bool,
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

    /// Emits the access unit accumulated so far, if it holds a slice.
    fn flush_current(&mut self, completed: &mut Vec<(Vec<u8>, bool)>) {
        if self.has_slice {
            completed.push((
                std::mem::take(&mut self.current),
                std::mem::take(&mut self.current_keyframe),
            ));
            self.has_slice = false;
        }
    }

    fn process(&mut self, nal: Vec<u8>, completed: &mut Vec<(Vec<u8>, bool)>) {
        if nal.is_empty() {
            return;
        }
        match nal[0] & 0x1F {
            9 => {
                // Access unit delimiter: everything before it is a frame.
                self.flush_current(completed);
            }
            7 => {
                // A fresh SPS after a slice starts the next picture on
                // encoder streams that repeat parameter sets per IDR and
                // emit no AUDs.
                self.flush_current(completed);
                self.sps = Some(nal);
            }
            8 => {
                self.flush_current(completed);
                self.pps = Some(nal);
            }
            5 | 1 | 19 | 20 | 21 | 22 => {
                // A slice after a slice starts a new picture when the
                // encoder emits no AUDs (libopenh264, MediaFoundation and
                // the hardware encoders). Recording encoders emit a single
                // slice per frame, so this boundary is unambiguous here.
                self.flush_current(completed);
                let len = u32::try_from(nal.len()).unwrap_or(u32::MAX);
                self.current.extend_from_slice(&len.to_be_bytes());
                self.current.extend_from_slice(&nal);
                if (nal[0] & 0x1F) == 5 {
                    self.current_keyframe = true;
                }
                self.has_slice = true;
            }
            6 => {
                // SEI belongs to the access unit it precedes; keep it only
                // once a slice has opened the unit.
                if self.has_slice {
                    let len = u32::try_from(nal.len()).unwrap_or(u32::MAX);
                    self.current.extend_from_slice(&len.to_be_bytes());
                    self.current.extend_from_slice(&nal);
                }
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
        // a new slice (or the SPS/PPS repeated before an IDR) must flush
        // the previous access unit, and `finish` flushes the last one.
        let mut stream = Vec::new();
        stream.extend(nal(0x67, &[0x42, 0x00, 0x1E, 1])); // SPS 1
        stream.extend(nal(0x68, &[0xCE])); // PPS
        stream.extend(nal(0x65, &[1])); // IDR slice, frame 1
        stream.extend(nal(0x41, &[2])); // non-IDR slice, frame 2
        stream.extend(nal(0x67, &[0x42, 0x00, 0x1E, 9])); // SPS 2 opens frame 3
        stream.extend(nal(0x68, &[0xCE]));
        stream.extend(nal(0x65, &[3])); // IDR slice, frame 3

        let mut parser = AnnexBParser::default();
        let mut completed = parser.push(&stream);
        completed.extend(parser.finish());

        assert_eq!(
            parser.sps.as_deref(),
            Some(&[0x67, 0x42, 0x00, 0x1E, 9][..]),
            "the second SPS replaces the first"
        );
        assert_eq!(completed.len(), 3, "three access units");
        assert!(completed[0].1, "frame 1 is a keyframe");
        assert!(!completed[1].1, "frame 2 is not");
        assert!(completed[2].1, "frame 3 is a keyframe");
        assert_eq!(completed[0].0, vec![0, 0, 0, 2, 0x65, 1]);
        assert_eq!(completed[1].0, vec![0, 0, 0, 2, 0x41, 2]);
        assert_eq!(completed[2].0, vec![0, 0, 0, 2, 0x65, 3]);
    }

    #[test]
    fn encoder_fallback_prefers_libx264_then_lgpl_friendly_encoders() {
        assert_eq!(H264_ENCODER_CANDIDATES[0], "libx264");
        assert_eq!(H264_ENCODER_CANDIDATES[1], "libopenh264");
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
