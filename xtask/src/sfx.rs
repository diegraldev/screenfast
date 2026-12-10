//! Validation of the bundled click and typing sounds.
//!
//! The shipped WAVs are **real recordings**, not synthesised tones:
//!
//! - `click.wav` is a genuine computer-mouse click trimmed from
//!   *Computer mouse double click.ogg* (Wikimedia Commons, CC0 1.0, by
//!   Darklanlan): 5 ms pre-roll, the first switch transient, a 120 Hz
//!   high-pass against room rumble and a raised-cosine tail, DC-removed and
//!   peak-normalised to -6 dBFS.
//! - `typing.wav` is a genuine mechanical-keyboard recording trimmed from
//!   *Typing on Keychron V1 Ultra (Red Linear Switch)* (Wikimedia Commons,
//!   CC BY 4.0, by C40115): a dense 2.6 s passage of red-linear mechanical
//!   keystrokes, 60 Hz high-pass, fades at both ends, DC-removed and
//!   peak-normalised to -6 dBFS.
//!
//! Both are mono 16-bit PCM at 48 kHz. Because they are recordings,
//! `cargo xtask generate-sfx` never overwrites them; it validates the
//! committed files (format, rate, duration, peak, DC, silence) so a stale or
//! synthetic replacement fails loudly. See `packaging/THIRD_PARTY_LICENSES.md`.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

/// Sample rate of the bundled sounds, in hertz.
pub(crate) const SAMPLE_RATE: u32 = 48_000;
/// Expected playable length of the bundled click, seconds.
const CLICK_SECONDS: f64 = 0.07;
/// Expected playable length of the bundled typing bed, seconds.
const TYPING_SECONDS: f64 = 2.6;
/// Audible peak every bundled sound is normalised to (-6 dBFS).
const EXPECTED_PEAK: f64 = 0.5;

/// One parsed bundled WAV: mono f32 samples plus header facts.
struct Wav {
    sample_rate: u32,
    channels: u16,
    samples: Vec<f32>,
}

/// Parses a 16-bit PCM WAV (the bundled sounds are mono 48 kHz).
fn parse_wav(bytes: &[u8]) -> Option<Wav> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut format: Option<(u16, u32)> = None;
    let mut data: Option<&[u8]> = None;
    let mut offset = 12_usize;
    while offset + 8 <= bytes.len() {
        let chunk = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let body = bytes.get(offset + 8..(offset + 8).saturating_add(size))?;
        match chunk {
            b"fmt " if body.len() >= 16 => {
                let audio_format = u16::from_le_bytes([body[0], body[1]]);
                let channels = u16::from_le_bytes([body[2], body[3]]);
                let sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                let bits = u16::from_le_bytes([body[14], body[15]]);
                if audio_format == 1 && bits == 16 {
                    format = Some((channels, sample_rate));
                }
            }
            b"data" => data = Some(body),
            _ => {}
        }
        offset += 8 + size + (size % 2);
    }
    let (channels, sample_rate) = format?;
    let data = data?;
    if channels == 0 {
        return None;
    }
    let frames = data.len() / (2 * usize::from(channels));
    let mut samples = Vec::with_capacity(frames * usize::from(channels));
    for frame in data[..frames * 2 * usize::from(channels)]
        .as_chunks::<2>()
        .0
    {
        let value = i16::from_le_bytes([frame[0], frame[1]]);
        samples.push(f32::from(value) / 32_768.0);
    }
    Some(Wav {
        sample_rate,
        channels,
        samples,
    })
}

fn rms(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean_square =
        samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / samples.len() as f64;
    mean_square.sqrt()
}

/// Validates one bundled sound: real-audio format, rate, length, peak and DC.
fn validate_sound(name: &str, bytes: &[u8], expected_seconds: f64) -> Result<Wav> {
    let Some(wav) = parse_wav(bytes) else {
        bail!("{name} is not a readable 16-bit PCM WAV");
    };
    if wav.channels != 1 {
        bail!("{name} must be mono, found {} channels", wav.channels);
    }
    if wav.sample_rate != SAMPLE_RATE {
        bail!(
            "{name} must be {SAMPLE_RATE} Hz, found {} Hz",
            wav.sample_rate
        );
    }
    let seconds = wav.samples.len() as f64 / f64::from(wav.sample_rate);
    if (seconds - expected_seconds).abs() > 0.01 {
        bail!("{name} must be {expected_seconds:.2} s long, found {seconds:.3} s");
    }
    let peak = wav
        .samples
        .iter()
        .map(|sample| f64::from(*sample).abs())
        .fold(0.0_f64, f64::max);
    if !(0.2..=0.9).contains(&peak) {
        bail!("{name} peak {peak:.3} is outside the healthy 0.2..=0.9 band");
    }
    if (peak - EXPECTED_PEAK).abs() > 0.05 {
        bail!("{name} peak {peak:.3} should sit at {EXPECTED_PEAK} (-6 dBFS)");
    }
    let mean = wav.samples.iter().map(|s| f64::from(*s)).sum::<f64>() / wav.samples.len() as f64;
    if mean.abs() > 0.002 {
        bail!("{name} DC offset {mean:.5} must be inaudible");
    }
    if rms(&wav.samples) < 0.005 {
        bail!("{name} is effectively silent");
    }
    Ok(wav)
}

/// Shape checks that separate a real mouse click / typing bed from a tone.
fn validate_shape(name: &str, wav: &Wav) -> Result<()> {
    let rate = wav.sample_rate as usize;
    if name == "click.wav" {
        let head = &wav.samples[..(rate * 8 / 1000).min(wav.samples.len())];
        let tail = &wav.samples[wav.samples.len() - (rate * 20 / 1000).min(wav.samples.len())..];
        if rms(head) < 4.0 * rms(tail) {
            bail!("click.wav must decay away from its real transient");
        }
        if rms(tail) > 0.02 {
            bail!("click.wav tail must fade to near silence");
        }
        // The loud transient must land in the first 15 ms, like a real switch.
        let early_peak = wav.samples[..(rate * 15 / 1000).min(wav.samples.len())]
            .iter()
            .map(|sample| f64::from(*sample).abs())
            .fold(0.0_f64, f64::max);
        if early_peak < 0.9 * EXPECTED_PEAK {
            bail!("click.wav transient must sit at the head of the file");
        }
    } else {
        // Real typing never leaves a dead quarter-second gap in a 2.6 s bed.
        let window = (rate / 4).max(1);
        for chunk in wav.samples.chunks(window) {
            let peak = chunk
                .iter()
                .map(|sample| f64::from(*sample).abs())
                .fold(0.0_f64, f64::max);
            if peak <= 0.03 {
                bail!("typing.wav has a silent window (peak {peak:.3})");
            }
        }
    }
    Ok(())
}

/// Validates `click.wav` and `typing.wav` inside `dir` without touching them.
pub(crate) fn generate(dir: &Path) -> Result<()> {
    for (name, expected_seconds) in [("click.wav", CLICK_SECONDS), ("typing.wav", TYPING_SECONDS)] {
        let path = dir.join(name);
        let bytes = fs::read(&path).with_context(|| {
            format!(
                "could not read {}; the bundled sounds are real CC0/CC BY recordings \
                 (see assets/sounds/README.md) and must be present",
                path.display()
            )
        })?;
        let wav = validate_sound(name, &bytes, expected_seconds)?;
        validate_shape(name, &wav)?;
        println!(
            "{}: OK ({} Hz mono, {:.2} s, {} bytes)",
            path.display(),
            wav.sample_rate,
            wav.samples.len() as f64 / f64::from(wav.sample_rate),
            bytes.len()
        );
    }
    println!("bundled sounds validated; real recordings left untouched");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sounds_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/sounds")
    }

    fn read(name: &str) -> Vec<u8> {
        fs::read(sounds_dir().join(name)).unwrap_or_default()
    }

    #[test]
    fn committed_sounds_match_the_generator() {
        // The committed WAVs are real recordings; the generator validates
        // them instead of synthesising replacements.
        let root = sounds_dir();
        for (name, expected_seconds) in
            [("click.wav", CLICK_SECONDS), ("typing.wav", TYPING_SECONDS)]
        {
            let bytes = fs::read(root.join(name)).unwrap_or_default();
            assert!(!bytes.is_empty(), "assets/sounds/{name} is missing");
            let wav = validate_sound(name, &bytes, expected_seconds)
                .unwrap_or_else(|error| panic!("assets/sounds/{name}: {error}"));
            validate_shape(name, &wav)
                .unwrap_or_else(|error| panic!("assets/sounds/{name}: {error}"));
        }
    }

    #[test]
    fn click_is_a_short_real_transient() {
        let wav = parse_wav(&read("click.wav")).expect("click.wav parses");
        assert_eq!(wav.sample_rate, SAMPLE_RATE);
        assert_eq!(wav.channels, 1);
        assert_eq!(wav.samples.len(), 3_360); // 0.07 s at 48 kHz
        validate_shape("click.wav", &wav).expect("click shape");
    }

    #[test]
    fn typing_is_a_dense_real_bed() {
        let wav = parse_wav(&read("typing.wav")).expect("typing.wav parses");
        assert_eq!(wav.sample_rate, SAMPLE_RATE);
        assert_eq!(wav.channels, 1);
        assert_eq!(wav.samples.len(), 124_800); // 2.6 s at 48 kHz
        validate_shape("typing.wav", &wav).expect("typing shape");
    }

    #[test]
    fn damaged_bytes_are_rejected() {
        assert!(validate_sound("click.wav", b"not a wav", CLICK_SECONDS).is_err());
        assert!(validate_sound("click.wav", &[], CLICK_SECONDS).is_err());
    }
}
