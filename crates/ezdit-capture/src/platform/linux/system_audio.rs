//! Linux system-audio capture from the default sink's monitor.
//!
//! `cpal` on Linux only sees ALSA devices, so it never lists the PipeWire/PulseAudio
//! `.monitor` sources that carry desktop audio. This module reads the monitor directly through
//! `parec` (`@DEFAULT_MONITOR@`) or `pw-record` (`@DEFAULT_AUDIO_SINK@`), so system audio works
//! out of the box on Bluetooth headphones, speakers, HDMI and USB sinks with no `pactl` setup.
//!
//! The child process runs on its own reader thread that frames raw stereo `f32le` PCM at 48 kHz
//! into 20 ms [`CapturedAudio`] blocks timestamped from the shared session clock. `stop` kills
//! and reaps the child so a finished take never leaves a capture stream behind.

use crate::devices::{CpalMicCapture, list_devices, preferred_system_audio};
use crate::{AudioCapture, AudioSink, CaptureError, CapturedAudio, Clock};
use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::thread::JoinHandle;
use tracing::{debug, warn};

/// Sample rate the monitor stream is negotiated at.
const SAMPLE_RATE: u32 = 48_000;
/// Channel count of the monitor stream (stereo).
const CHANNELS: u16 = 2;
/// Bytes in one little-endian `f32` sample.
const SAMPLE_BYTES: usize = 4;
/// Bytes in one interleaved stereo frame.
const FRAME_BYTES: usize = SAMPLE_BYTES * CHANNELS as usize;
/// Frames in one 20 ms chunk at [`SAMPLE_RATE`] (48 kHz / 50).
const CHUNK_FRAMES: usize = 960;
/// Bytes in one 20 ms chunk.
const CHUNK_BYTES: usize = CHUNK_FRAMES * FRAME_BYTES;
/// Read buffer; a multiple of the chunk size keeps each read aligned to whole chunks.
const READ_BYTES: usize = CHUNK_BYTES * 4;

/// Streams the system monitor into an [`AudioSink`].
pub(crate) struct SystemAudioCapture {
    inner: Inner,
}

enum Inner {
    Monitor(MonitorProcess),
    Cpal(CpalMicCapture),
}

impl SystemAudioCapture {
    /// Opens the default monitor (`parec`, then `pw-record`, then a cpal loopback).
    ///
    /// `requested` is an explicit monitor device chosen in settings; `None` (or blank) means the
    /// system default monitor, so Bluetooth and HDMI sinks are followed automatically.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when neither a monitor process nor a cpal loopback input
    /// is available.
    pub(crate) fn open(
        requested: Option<&str>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, CaptureError> {
        let requested = requested.map(str::trim).filter(|value| !value.is_empty());
        if let Some(process) = MonitorProcess::spawn(requested, clock) {
            return Ok(Self {
                inner: Inner::Monitor(process),
            });
        }

        // Last resort: a cpal input whose label looks like a monitor. This never triggers the
        // old always-failing path on PipeWire because the monitor processes above normally win.
        if let Some(device) = fallback_cpal_device(requested) {
            debug!(
                device = %device.id,
                label = %device.label,
                "system audio falling back to a cpal loopback input"
            );
            return Ok(Self {
                inner: Inner::Cpal(CpalMicCapture::new(Some(device.id))),
            });
        }

        Err(CaptureError::Start {
            message: "no system-audio monitor is available; install PulseAudio/PipeWire tools \
                      (`parec` or `pw-record`) or pick a loopback input under System audio source."
                .to_owned(),
        })
    }
}

impl AudioCapture for SystemAudioCapture {
    fn start(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
        match &mut self.inner {
            Inner::Monitor(process) => process.start(sink),
            Inner::Cpal(capture) => capture.start(sink),
        }
    }

    fn stop(&mut self) -> Result<(), CaptureError> {
        match &mut self.inner {
            Inner::Monitor(process) => {
                process.stop();
                Ok(())
            }
            Inner::Cpal(capture) => capture.stop(),
        }
    }
}

/// One `parec` / `pw-record` child and its reader thread.
struct MonitorProcess {
    child: Option<Child>,
    reader: Option<JoinHandle<()>>,
    clock: Arc<dyn Clock>,
    program: &'static str,
}

impl MonitorProcess {
    /// Spawns the first available monitor tool; `None` when neither can be started.
    fn spawn(requested: Option<&str>, clock: Arc<dyn Clock>) -> Option<Self> {
        match spawn_parec(requested).and_then(probe_running) {
            Ok(child) => {
                debug!("system audio capture via parec");
                return Some(Self {
                    child: Some(child),
                    reader: None,
                    clock,
                    program: "parec",
                });
            }
            Err(error) => debug!(%error, "parec is unavailable for system audio"),
        }
        match spawn_pw_record().and_then(probe_running) {
            Ok(child) => {
                debug!("system audio capture via pw-record");
                Some(Self {
                    child: Some(child),
                    reader: None,
                    clock,
                    program: "pw-record",
                })
            }
            Err(error) => {
                debug!(%error, "pw-record is unavailable for system audio");
                None
            }
        }
    }

    fn start(&mut self, sink: AudioSink) -> Result<(), CaptureError> {
        if self.reader.is_some() {
            return Ok(());
        }
        let Some(mut child) = self.child.take() else {
            return Err(CaptureError::State {
                message: "the system audio capture stream is unavailable.".to_owned(),
            });
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CaptureError::Start {
                message: "the system audio capture produced no stream.".to_owned(),
            });
        };
        let clock = Arc::clone(&self.clock);
        let thread = match std::thread::Builder::new()
            .name("ezdit-system-audio".to_owned())
            .spawn(move || read_monitor(stdout, sink, clock))
        {
            Ok(thread) => thread,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CaptureError::Start {
                    message: format!("the system audio reader could not start: {error}"),
                });
            }
        };
        self.child = Some(child);
        self.reader = Some(thread);
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(thread) = self.reader.take() {
            if let Some(mut child) = self.child.take() {
                if let Err(error) = child.kill() {
                    debug!(program = self.program, %error, "system audio child was already gone");
                }
                let _ = child.wait();
            }
            if thread.join().is_err() {
                warn!(program = self.program, "system audio reader panicked");
            }
        } else if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for MonitorProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Reads raw `f32le` PCM until the child closes the pipe.
fn read_monitor(mut stdout: ChildStdout, mut sink: AudioSink, clock: Arc<dyn Clock>) {
    let started = clock.now();
    let mut framer = PcmFramer::default();
    let mut buffer = vec![0u8; READ_BYTES];
    let mut frames_sent: u64 = 0;
    loop {
        match stdout.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for samples in framer.push(&buffer[..read]) {
                    let frames = (samples.len() / CHANNELS as usize) as u64;
                    let timestamp = started + frames_sent as f64 / f64::from(SAMPLE_RATE);
                    frames_sent += frames;
                    sink(CapturedAudio {
                        timestamp,
                        sample_rate: SAMPLE_RATE,
                        channels: CHANNELS,
                        samples,
                    });
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                debug!(%error, "system audio monitor read stopped");
                break;
            }
        }
    }
}

/// Frames a byte stream into exactly [`CHUNK_BYTES`] blocks of interleaved samples.
#[derive(Default)]
struct PcmFramer {
    pending: Vec<u8>,
}

impl PcmFramer {
    /// Appends `bytes`, returning every complete chunk they finish.
    fn push(&mut self, bytes: &[u8]) -> Vec<Vec<f32>> {
        self.pending.extend_from_slice(bytes);
        let mut chunks = Vec::new();
        while self.pending.len() >= CHUNK_BYTES {
            let rest = self.pending.split_off(CHUNK_BYTES);
            let chunk = std::mem::replace(&mut self.pending, rest);
            chunks.push(decode_f32le(&chunk));
        }
        chunks
    }
}

/// Decodes little-endian `f32` samples; trailing partial samples are ignored.
fn decode_f32le(bytes: &[u8]) -> Vec<f32> {
    let (samples, _remainder) = bytes.as_chunks::<SAMPLE_BYTES>();
    samples
        .iter()
        .map(|sample| f32::from_le_bytes(*sample))
        .collect()
}

/// `parec` arguments for the default monitor or an explicit device.
fn parec_args(device: Option<&str>) -> Vec<String> {
    let target = device
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("@DEFAULT_MONITOR@");
    vec![
        "--device".to_owned(),
        target.to_owned(),
        "--format=float32le".to_owned(),
        format!("--rate={SAMPLE_RATE}"),
        format!("--channels={CHANNELS}"),
        "--raw".to_owned(),
        "--latency-msec=20".to_owned(),
    ]
}

/// `pw-record` arguments for the default audio sink.
fn pw_record_args() -> Vec<String> {
    vec![
        "--target".to_owned(),
        "@DEFAULT_AUDIO_SINK@".to_owned(),
        format!("--rate={SAMPLE_RATE}"),
        format!("--channels={CHANNELS}"),
        "--format=f32".to_owned(),
        "--raw".to_owned(),
        "--latency=20ms".to_owned(),
        "-".to_owned(),
    ]
}

fn spawn_parec(requested: Option<&str>) -> std::io::Result<Child> {
    Command::new("parec")
        .args(parec_args(requested))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

fn spawn_pw_record() -> std::io::Result<Child> {
    Command::new("pw-record")
        .args(pw_record_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

/// Rejects a monitor tool that exited immediately (no server, unknown device) so the next
/// backend gets a chance.
fn probe_running(mut child: Child) -> std::io::Result<Child> {
    std::thread::sleep(std::time::Duration::from_millis(40));
    match child.try_wait() {
        Ok(None) => Ok(child),
        Ok(Some(status)) => {
            let _ = child.wait();
            Err(std::io::Error::other(format!(
                "monitor process exited early ({status})"
            )))
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

/// The current PulseAudio/PipeWire default sink name, when `pactl` is available.
fn default_sink_name() -> Option<String> {
    let output = Command::new("pactl")
        .args(["get-default-sink"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// A cpal loopback input matching the default sink, when the catalog exposes one.
fn fallback_cpal_device(requested: Option<&str>) -> Option<crate::DeviceOption> {
    let catalog = list_devices();
    let sink = default_sink_name();
    preferred_system_audio(&catalog, requested, sink.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_is_twenty_milliseconds_of_stereo_f32() {
        assert_eq!(CHUNK_FRAMES, 960);
        assert_eq!(CHUNK_BYTES, 960 * 2 * 4);
    }

    #[test]
    fn parec_defaults_to_the_default_monitor() {
        let args = parec_args(None);
        assert!(args.iter().any(|arg| arg == "@DEFAULT_MONITOR@"));
        assert!(args.iter().any(|arg| arg == "--raw"));
        assert!(args.iter().any(|arg| arg == "--format=float32le"));
        assert!(args.iter().any(|arg| arg == "--rate=48000"));
        assert!(args.iter().any(|arg| arg == "--channels=2"));
        assert!(args.iter().any(|arg| arg == "--latency-msec=20"));
    }

    #[test]
    fn parec_uses_an_explicit_requested_device() {
        let args = parec_args(Some("bluez_output.94_4B.1.monitor"));
        let at = args
            .iter()
            .position(|arg| arg == "bluez_output.94_4B.1.monitor")
            .expect("explicit device is passed");
        assert_eq!(
            args.get(at.wrapping_sub(1)).map(String::as_str),
            Some("--device")
        );
        assert!(!args.iter().any(|arg| arg == "@DEFAULT_MONITOR@"));
    }

    #[test]
    fn blank_request_falls_back_to_the_default_monitor() {
        let args = parec_args(Some("   "));
        assert!(args.iter().any(|arg| arg == "@DEFAULT_MONITOR@"));
    }

    #[test]
    fn pw_record_targets_the_default_sink() {
        let args = pw_record_args();
        let at = args
            .iter()
            .position(|arg| arg == "@DEFAULT_AUDIO_SINK@")
            .expect("default sink is the target");
        assert_eq!(
            args.get(at.wrapping_sub(1)).map(String::as_str),
            Some("--target")
        );
        assert_eq!(args.last().map(String::as_str), Some("-"));
        assert!(args.iter().any(|arg| arg == "--format=f32"));
    }

    #[test]
    fn framer_emits_one_chunk_per_full_block() {
        let mut framer = PcmFramer::default();
        assert!(framer.push(&[0; CHUNK_BYTES / 2]).is_empty());
        let chunks = framer.push(&[0; CHUNK_BYTES / 2]);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), CHUNK_FRAMES * CHANNELS as usize);
    }

    #[test]
    fn framer_keeps_a_trailing_partial_chunk() {
        let mut framer = PcmFramer::default();
        let chunks = framer.push(&[0; CHUNK_BYTES + FRAME_BYTES]);
        assert_eq!(chunks.len(), 1);
        assert_eq!(framer.pending.len(), FRAME_BYTES);
    }

    #[test]
    fn decode_reads_interleaved_little_endian_samples() {
        let mut bytes = Vec::new();
        for sample in [0.25_f32, -0.5, 1.0] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes.extend_from_slice(&[0, 0]); // partial trailing sample
        assert_eq!(decode_f32le(&bytes), vec![0.25, -0.5, 1.0]);
    }
}
