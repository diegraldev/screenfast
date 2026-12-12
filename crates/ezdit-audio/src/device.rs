//! cpal output device setup.
//!
//! The device is opened once when the engine starts, using its default output format. The mixer
//! resamples from each decoded buffer's rate, so the project never has to match the hardware.
//! All allocation happens here, before the stream starts; the data callback only converts the
//! mixer's f32 block into the device sample format.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, SupportedStreamConfig};
use tracing::{debug, error, warn};

use crate::AudioError;

/// Frames the staging buffer can hold before the callback has to leave the tail silent.
const MAX_STAGING_FRAMES: usize = 65_536;
/// Preferred device buffer size in frames; keeps callback latency around 10 ms at 48 kHz.
const PREFERRED_BUFFER_FRAMES: u32 = 512;
/// How long to wait for the backend while building the stream.
const STREAM_TIMEOUT: Duration = Duration::from_secs(2);

/// The negotiated output format.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// An open output stream. Dropping it stops playback.
pub struct OutputDevice {
    _stream: cpal::Stream,
    format: OutputFormat,
}

impl OutputDevice {
    /// Returns the negotiated format.
    #[must_use]
    pub fn format(&self) -> OutputFormat {
        self.format
    }
}

/// Picks the default output device and its preferred configuration.
///
/// Returns [`AudioError::NoOutputDevice`] when the host has no speakers, so callers can show a
/// status line instead of crashing.
pub fn default_output() -> Result<(cpal::Device, SupportedStreamConfig), AudioError> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or(AudioError::NoOutputDevice)?;
    let supported = device
        .default_output_config()
        .map_err(|error| AudioError::Start {
            message: format!("could not query the default output format: {error}"),
        })?;
    Ok((device, supported))
}

/// Builds and starts an output stream that calls `fill` with an interleaved f32 block.
///
/// `fill` must write exactly the samples it is given and must be real-time safe.
pub fn open_stream(
    device: &cpal::Device,
    supported: SupportedStreamConfig,
    fill: impl FnMut(&mut [f32]) + Send + 'static,
) -> Result<OutputDevice, AudioError> {
    let format = OutputFormat {
        sample_rate: supported.sample_rate(),
        channels: supported.channels(),
    };
    let mut config: cpal::StreamConfig = supported.config();
    config.buffer_size = preferred_buffer_size(&supported);
    let sample_format = supported.sample_format();
    let channels = usize::from(format.channels.max(1));

    let error_callback = |error: cpal::Error| {
        error!(%error, "audio output stream error");
        warn!("Audio output stopped unexpectedly; playback may be silent.");
    };

    let stream = match sample_format {
        SampleFormat::F32 => build::<f32>(device, &config, channels, fill, error_callback),
        SampleFormat::I16 => build::<i16>(device, &config, channels, fill, error_callback),
        SampleFormat::U16 => build::<u16>(device, &config, channels, fill, error_callback),
        SampleFormat::I32 => build::<i32>(device, &config, channels, fill, error_callback),
        other => {
            return Err(AudioError::Start {
                message: format!(
                    "the output device uses an unsupported sample format ({other:?}); choose a device with 16-bit or float audio."
                ),
            });
        }
    }?;

    stream.play().map_err(|error| AudioError::Start {
        message: format!("the output stream could not start: {error}"),
    })?;

    Ok(OutputDevice {
        _stream: stream,
        format,
    })
}

/// Plays mono `samples` at `sample_rate` once, on a short-lived background
/// thread, and returns immediately.
///
/// This is the countdown-cue path: it must never block the UI thread and
/// never surface an error, so a machine with no output device (or a failed
/// stream) simply logs at debug level and stays silent. The callback copies
/// from the pre-decoded samples behind an atomic cursor only — no
/// allocation, locking or decoding on the audio thread.
pub fn spawn_one_shot(samples: Arc<[f32]>, sample_rate: u32) {
    if samples.is_empty() || sample_rate == 0 {
        debug!("one-shot sound skipped: no samples to play");
        return;
    }
    if let Err(error) = std::thread::Builder::new()
        .name("ezdit-sfx-one-shot".to_owned())
        .spawn(move || play_one_shot_blocking(samples, sample_rate))
    {
        debug!("one-shot sound skipped: player thread could not start: {error}");
    }
}

fn play_one_shot_blocking(samples: Arc<[f32]>, sample_rate: u32) {
    let (device, supported) = match default_output() {
        Ok(found) => found,
        Err(error) => {
            debug!("one-shot sound skipped: {error}");
            return;
        }
    };
    let device_rate = supported.sample_rate();
    let channels = usize::from(supported.channels().max(1));
    let frames = resample_mono(&samples, sample_rate, device_rate);
    let total = frames.len();
    let frames_arc: Arc<[f32]> = Arc::from(frames);
    let position = Arc::new(AtomicUsize::new(0));
    let cursor = Arc::clone(&position);
    let stream = match open_stream(&device, supported, move |block| {
        let start = cursor.load(Ordering::Relaxed);
        let block_frames = block.len() / channels.max(1);
        for index in 0..block_frames {
            let value = frames_arc.get(start + index).copied().unwrap_or(0.0);
            for channel in 0..channels {
                if let Some(destination) = block.get_mut(index * channels + channel) {
                    *destination = value;
                }
            }
        }
        cursor.store((start + block_frames).min(total), Ordering::Relaxed);
    }) {
        Ok(stream) => stream,
        Err(error) => {
            debug!("one-shot sound skipped: {error}");
            return;
        }
    };
    // Wait out the sound on this worker thread, plus a short tail so the
    // final callback block finishes before the stream is dropped.
    let budget_seconds = (total as u64) / u64::from(device_rate.max(1)) + 3;
    let budget = Duration::from_secs(budget_seconds);
    let deadline = std::time::Instant::now() + budget;
    while position.load(Ordering::Relaxed) < total && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    drop(stream);
}

/// Linear-interpolates mono samples from `from_rate` to `to_rate`.
fn resample_mono(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || samples.is_empty() {
        return samples.to_vec();
    }
    let out_len =
        ((samples.len() as f64 * f64::from(to_rate) / f64::from(from_rate.max(1))).round()
            as usize)
            .max(1);
    let mut out = Vec::with_capacity(out_len);
    for index in 0..out_len {
        let position = index as f64 * f64::from(from_rate) / f64::from(to_rate.max(1));
        let first = position.floor() as usize;
        let second = (first + 1).min(samples.len() - 1);
        let fraction = (position - first as f64) as f32;
        let a = samples[first.min(samples.len() - 1)];
        let b = samples[second];
        out.push(a + (b - a) * fraction);
    }
    out
}

fn preferred_buffer_size(supported: &SupportedStreamConfig) -> cpal::BufferSize {
    if let cpal::SupportedBufferSize::Range { min, max } = supported.buffer_size() {
        return cpal::BufferSize::Fixed(PREFERRED_BUFFER_FRAMES.clamp(*min, *max));
    }
    cpal::BufferSize::Default
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    mut fill: impl FnMut(&mut [f32]) + Send + 'static,
    error_callback: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    let mut staging = vec![0.0_f32; MAX_STAGING_FRAMES * channels.max(1)];
    let data_callback = move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
        let length = data.len().min(staging.len());
        let block = &mut staging[..length];
        fill(block);
        for (target, source) in data.iter_mut().zip(block.iter()) {
            *target = T::from_sample(*source);
        }
        for target in data.iter_mut().skip(length) {
            *target = T::EQUILIBRIUM;
        }
    };

    device
        .build_output_stream(*config, data_callback, error_callback, Some(STREAM_TIMEOUT))
        .map_err(|error| AudioError::Start {
            message: format!("the output stream could not be opened: {error}"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_size_is_clamped_to_the_device_range() {
        let supported = SupportedStreamConfig::new(
            2,
            48_000,
            cpal::SupportedBufferSize::Range { min: 64, max: 256 },
            SampleFormat::F32,
        );
        assert_eq!(
            preferred_buffer_size(&supported),
            cpal::BufferSize::Fixed(256)
        );
    }

    #[test]
    fn unknown_buffer_size_uses_the_backend_default() {
        let supported = SupportedStreamConfig::new(
            2,
            48_000,
            cpal::SupportedBufferSize::Unknown,
            SampleFormat::F32,
        );
        assert_eq!(preferred_buffer_size(&supported), cpal::BufferSize::Default);
    }
}
