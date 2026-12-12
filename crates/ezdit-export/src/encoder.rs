//! FFmpeg encode sink: tight NV12 frames on stdin → container on disk.
//!
//! This is the spike S3 design (a writer thread, bounded queues and recycled buffers) extended
//! with audio muxing. Video frames arrive from the GPU readback pool; the writer thread owns the
//! child process and pushes the buffers back for reuse.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

use crate::capabilities::{encoder_args, ffmpeg_command};
use crate::plan::ExportPlan;
use crate::{ExportContainer, ExportError, ProbedCodecPlan};

/// Audio track handed to FFmpeg as a second input.
#[allow(missing_docs)]
pub struct AudioTrack<'a> {
    pub path: &'a Path,
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate: u64,
}

/// Owns the FFmpeg child plus the frame and recycle channels.
pub struct VideoEncoder {
    tx: SyncSender<Vec<u8>>,
    recycle: Receiver<Vec<u8>>,
    join: JoinHandle<Result<(), ExportError>>,
}

impl VideoEncoder {
    /// Spawns FFmpeg and the writer thread. `output` is overwritten.
    pub fn spawn(
        selection: &ProbedCodecPlan,
        plan: &ExportPlan,
        audio: Option<&AudioTrack<'_>>,
        output: &Path,
        key_frame_interval: f64,
    ) -> Result<Self, ExportError> {
        let args = encoder_args(
            &selection.encoder,
            plan.video_bitrate,
            key_frame_interval,
            plan.fps,
        );

        let mut command = ffmpeg_command();
        command.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"]);
        command.args(["-f", "rawvideo", "-pixel_format", "nv12"]);
        command.args([
            "-video_size",
            &format!("{}x{}", plan.width, plan.height),
            "-framerate",
            &format!("{}", plan.fps),
            "-i",
            "pipe:0",
        ]);
        if let Some(audio) = audio {
            command.args([
                "-f",
                "f32le",
                "-ar",
                &audio.sample_rate.to_string(),
                "-ac",
                &audio.channels.to_string(),
                "-i",
            ]);
            command.arg(audio.path);
        }
        command.args(&args.pre_input);
        command.args(&args.args);
        if let Some(audio) = audio {
            match selection.audio_codec.as_deref() {
                Some("opus") => {
                    command.args(["-c:a", "libopus", "-b:a", &audio.bitrate.to_string()]);
                }
                Some("aac") | None => {
                    command.args(["-c:a", "aac", "-b:a", &audio.bitrate.to_string()]);
                }
                Some(_) => {}
            }
            command.arg("-shortest");
        } else {
            command.arg("-an");
        }
        match selection.container {
            ExportContainer::Mp4 => {
                command.args(["-movflags", "+faststart", "-f", "mp4"]);
            }
            ExportContainer::Webm => {
                command.args(["-f", "webm"]);
            }
            ExportContainer::Gif => {
                command.args(["-f", "gif"]);
            }
        }
        command.arg(output);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|error| ExportError::Encode {
            frame: 0,
            message: format!("Could not start FFmpeg: {error}"),
        })?;
        let stdin = child.stdin.take().ok_or_else(|| ExportError::Encode {
            frame: 0,
            message: "FFmpeg stdin was not piped.".to_owned(),
        })?;
        let stderr = child.stderr.take();
        let log = spawn_log_reader(stderr);

        // Bounded 3-frame pool between the GPU readback and FFmpeg's stdin:
        // deep enough that the writer never starves the encoder, shallow
        // enough (3 x ~3 MB at 1080p) to keep export memory flat.
        let (tx, frames) = sync_channel::<Vec<u8>>(3);
        let (recycle_tx, recycle) = sync_channel::<Vec<u8>>(4);
        let join = std::thread::Builder::new()
            .name("ezdit-export-encoder".to_owned())
            .spawn(move || writer_loop(child, stdin, frames, recycle_tx, log))
            .map_err(|error| ExportError::Encode {
                frame: 0,
                message: format!("Could not start the encoder thread: {error}"),
            })?;

        Ok(Self { tx, recycle, join })
    }

    /// Queues one tight NV12 frame, blocking when the encoder is the bottleneck.
    /// `frame_index` is the output frame number, reported when the writer
    /// thread has already died (FFmpeg exited early).
    pub fn send(&self, frame: Vec<u8>, frame_index: u64) -> Result<(), ExportError> {
        self.tx.send(frame).map_err(|_| ExportError::Encode {
            frame: frame_index,
            message: "FFmpeg stopped accepting frames.".to_owned(),
        })
    }

    /// Returns a recycled frame buffer, or `None` when none is available yet.
    #[must_use]
    pub fn try_recv_recycle(&self) -> Option<Vec<u8>> {
        self.recycle.try_recv().ok()
    }

    /// Closes the stream, waits for FFmpeg and reports its exit status.
    pub fn finish(self) -> Result<(), ExportError> {
        drop(self.tx);
        match self.join.join() {
            Ok(result) => result,
            Err(_) => Err(ExportError::Encode {
                frame: 0,
                message: "The encoder thread stopped unexpectedly.".to_owned(),
            }),
        }
    }

    /// Kills FFmpeg and discards pending frames after a failure or cancel.
    pub fn abort(self) {
        drop(self.tx);
        let _ = self.join.join();
    }
}

struct EncoderLog(Option<std::sync::Arc<std::sync::Mutex<String>>>);

fn spawn_log_reader(stderr: Option<std::process::ChildStderr>) -> EncoderLog {
    let Some(mut stderr) = stderr else {
        return EncoderLog(None);
    };
    let shared = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let target = std::sync::Arc::clone(&shared);
    std::thread::Builder::new()
        .name("ezdit-export-ffmpeg-log".to_owned())
        .spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(read) = stderr.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                if let Ok(mut log) = target.lock() {
                    if log.len() > 8 * 1024 {
                        log.clear();
                    }
                    log.push_str(&String::from_utf8_lossy(&buffer[..read]));
                }
            }
        })
        .ok();
    EncoderLog(Some(shared))
}

fn writer_loop(
    mut child: Child,
    mut stdin: impl Write,
    frames: Receiver<Vec<u8>>,
    recycle: SyncSender<Vec<u8>>,
    log: EncoderLog,
) -> Result<(), ExportError> {
    for frame in frames {
        if let Err(error) = stdin.write_all(&frame) {
            let _ = child.kill();
            let detail = log_message(&log);
            return Err(ExportError::Encode {
                frame: 0,
                message: format!("FFmpeg stopped reading frames: {error}.{detail}"),
            });
        }
        // The export loop reuses these buffers; a full recycle queue just drops extras.
        let _ = recycle.try_send(frame);
    }
    drop(stdin);
    let status = child.wait().map_err(|error| ExportError::Encode {
        frame: 0,
        message: format!("Could not wait for FFmpeg: {error}"),
    })?;
    if !status.success() {
        let detail = log_message(&log);
        return Err(ExportError::Encode {
            frame: 0,
            message: format!("FFmpeg exited with {status}.{detail}"),
        });
    }
    Ok(())
}

fn log_message(log: &EncoderLog) -> String {
    let Some(shared) = log.0.as_ref() else {
        return String::new();
    };
    let Ok(guard) = shared.lock() else {
        return String::new();
    };
    let trimmed = guard.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(" {trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_message_is_optional() {
        assert_eq!(log_message(&EncoderLog(None)), "");
    }
}
