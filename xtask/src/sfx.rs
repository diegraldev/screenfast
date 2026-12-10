//! Deterministic synthesis of the bundled click and typing sounds.
//!
//! The WAVs are generated from filtered noise and sine partials so the app ships
//! no third-party samples. Output is mono 16-bit PCM at 22.05 kHz, small enough
//! to keep in the repository. Running [`generate`] twice produces identical
//! bytes.

use std::f64::consts::TAU;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

/// Sample rate of the bundled sounds, in hertz.
pub(crate) const SAMPLE_RATE: u32 = 22_050;

/// Total click length; the audible transient decays inside the first ~20 ms.
const CLICK_SECONDS: f64 = 0.025;
const TYPING_SECONDS: f64 = 2.6;
/// Audible length of one synthesised keystroke inside the typing bed.
const TICK_SECONDS: f64 = 0.045;
/// Peak level every bundled sound is normalised to (-6 dBFS).
const PEAK: f64 = 0.5;

/// Deterministic 32-bit linear congruential generator, matching the original
/// TypeScript generator so the committed WAVs stay reproducible.
#[derive(Debug, Clone)]
pub(crate) struct Lcg {
    state: u32,
}

impl Lcg {
    /// Create a generator from `seed`.
    pub(crate) fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    /// Return the next value in `[0, 1)`.
    pub(crate) fn next_f64(&mut self) -> f64 {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        f64::from(self.state) / 4_294_967_296.0
    }
}

/// Removes DC and scales the peak to [`PEAK`], so bundled sounds never clip
/// and leave no DC offset behind.
fn normalise(out: &mut [f32]) {
    if out.is_empty() {
        return;
    }
    let mean = out.iter().map(|sample| f64::from(*sample)).sum::<f64>() / out.len() as f64;
    let mut peak = 0.0_f64;
    for sample in out.iter_mut() {
        let centred = f64::from(*sample) - mean;
        peak = peak.max(centred.abs());
        *sample = centred as f32;
    }
    if peak > 1e-12 {
        let scale = PEAK / peak;
        for sample in out.iter_mut() {
            *sample = (f64::from(*sample) * scale) as f32;
        }
    }
}

/// Raised-cosine gain that reaches zero over the final `fade` seconds, so a
/// synthesised tick never ends mid-waveform.
fn tail_fade(t: f64, duration: f64, fade: f64) -> f64 {
    if t <= duration - fade {
        return 1.0;
    }
    let phase = ((t - (duration - fade)) / fade).clamp(0.0, 1.0);
    0.5 * (1.0 + (std::f64::consts::PI * phase).cos())
}

/// Band-limited noise burst: the tactile snap of a switch, with the hiss
/// rolled off above a few kilohertz so it reads as a click, not static.
struct Snap {
    slow: f64,
    smooth: f64,
}

impl Snap {
    fn new() -> Self {
        Self {
            slow: 0.0,
            smooth: 0.0,
        }
    }

    /// Next band-passed noise sample for a source in `[-1, 1]`.
    fn push(&mut self, noise: f64) -> f64 {
        // Slow one-pole (~600 Hz) minus a faster one (~2 kHz) keeps the
        // finger-snap band; the second smoother caps it near 3 kHz.
        self.slow += (noise - self.slow) * 0.18;
        let band = noise - self.slow;
        self.smooth += (band - self.smooth) * 0.65;
        self.smooth
    }
}

/// Synthesise the minimalist mouse-click sound.
///
/// A sub-millisecond tactile snap sits on a short damped mid-high body
/// (2.4 kHz, with a quieter 3.15 kHz partial) and a gentle low-mid housing
/// thump (320 Hz). Everything decays cleanly inside ~20 ms; the 25 ms file
/// ends on a raised-cosine fade to silence.
pub(crate) fn click() -> Vec<f32> {
    let rate = f64::from(SAMPLE_RATE);
    let mut out = vec![0.0; (rate * CLICK_SECONDS).round() as usize];
    let mut rng = Lcg::new(0x5eed);
    let mut snap = Snap::new();
    for (index, sample) in out.iter_mut().enumerate() {
        let t = index as f64 / rate;
        // Attack in ~0.3 ms: fast enough to feel tactile, slow enough that
        // the waveform does not start with a step (which would click harshly).
        let attack = (t / 0.0003).min(1.0);
        let noise = rng.next_f64() * 2.0 - 1.0;
        let tactile = snap.push(noise) * (-t / 0.0016).exp();
        let body = (TAU * 2400.0 * t).sin() * (-t / 0.004).exp() * 0.7
            + (TAU * 3150.0 * t + 0.7).sin() * (-t / 0.002).exp() * 0.28;
        let thump = (TAU * 320.0 * t).sin() * (-t / 0.0045).exp() * 0.28;
        *sample = ((tactile + body + thump) * attack * tail_fade(t, CLICK_SECONDS, 0.003)) as f32;
    }
    normalise(&mut out);
    out
}

/// One soft, warm keystroke: a low-mid housing thock under a delicate,
/// muted keycap transient. No energy above a few kilohertz, so repeated
/// keystrokes stay pleasant instead of hissing.
fn thock_tick(out: &mut [f32], start_sample: usize, gain: f64, rng: &mut Lcg, base_hz: f64) {
    let length = (f64::from(SAMPLE_RATE) * TICK_SECONDS).round() as usize;
    let rate = f64::from(SAMPLE_RATE);
    let mut snap = Snap::new();
    for index in 0..length {
        let target = start_sample + index;
        if target >= out.len() {
            break;
        }
        let t = index as f64 / rate;
        let attack = (t / 0.0006).min(1.0);
        let noise = rng.next_f64() * 2.0 - 1.0;
        let keycap = snap.push(noise) * (-t / 0.0035).exp() * 0.5;
        let thock = (TAU * base_hz * t).sin() * (-t / 0.016).exp() * 0.65
            + (TAU * base_hz * 2.02 * t).sin() * (-t / 0.009).exp() * 0.28
            + (TAU * 390.0 * t).sin() * (-t / 0.012).exp() * 0.18;
        let value = (thock + keycap) * attack * tail_fade(t, TICK_SECONDS, 0.006) * gain;
        out[target] = (f64::from(out[target]) + value) as f32;
    }
}

/// Synthesise the typing bed used for grouped keystroke SFX.
///
/// Lubed, gasket-mounted board character: each keystroke is a warm thock
/// (200–300 Hz fundamental varying per key) with only a muted tactile
/// transient, decaying over ~45 ms.
pub(crate) fn typing() -> Vec<f32> {
    let rate = f64::from(SAMPLE_RATE);
    let mut out = vec![0.0; (rate * TYPING_SECONDS).round() as usize];
    let mut rng = Lcg::new(0x00c0_ffee);
    let mut cursor = 0.02;
    // Irregular, moderately quick typing so an arbitrary window sounds natural.
    while cursor < TYPING_SECONDS - 0.08 {
        let gain = 0.55 + rng.next_f64() * 0.35;
        let base_hz = 205.0 + rng.next_f64() * 95.0;
        thock_tick(
            &mut out,
            (cursor * rate).round() as usize,
            gain,
            &mut rng,
            base_hz,
        );
        cursor += 0.06 + rng.next_f64() * 0.11;
    }
    normalise(&mut out);
    out
}

/// Encode mono `f64` samples in `[-1, 1]` as a 16-bit PCM WAV file.
pub(crate) fn encode_wav(samples: &[f32]) -> Vec<u8> {
    let data_bytes = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for &sample in samples {
        let value = f64::from(sample).clamp(-1.0, 1.0);
        let quantised = (value * 32_767.0).round() as i32;
        let quantised = quantised.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        out.extend_from_slice(&(quantised as i16).to_le_bytes());
    }
    out
}

/// Write `click.wav` and `typing.wav` into `dir`, creating it if needed.
pub(crate) fn generate(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    for (name, samples) in [("click.wav", click()), ("typing.wav", typing())] {
        let wav = encode_wav(&samples);
        let path = dir.join(name);
        fs::write(&path, &wav).with_context(|| format!("could not write {}", path.display()))?;
        println!("{}: {} bytes", path.display(), wav.len());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcg_is_deterministic_and_in_range() {
        let mut a = Lcg::new(0x5eed);
        let mut b = Lcg::new(0x5eed);
        for _ in 0..1000 {
            let value = a.next_f64();
            assert_eq!(value, b.next_f64());
            assert!((0.0..1.0).contains(&value));
        }
    }

    #[test]
    fn wav_header_matches_sample_count() {
        let samples = vec![0.0, 0.5, -0.5];
        let wav = encode_wav(&samples);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        let data_bytes = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(data_bytes as usize, samples.len() * 2);
        assert_eq!(wav.len(), 44 + samples.len() * 2);
    }

    #[test]
    fn sounds_are_deterministic() {
        assert_eq!(click(), click());
        assert_eq!(typing(), typing());
    }

    #[test]
    fn sounds_have_expected_lengths() {
        assert_eq!(click().len(), 551); // 0.025 s at 22.05 kHz
        assert_eq!(typing().len(), 57_330); // 2.6 s at 22.05 kHz
    }

    /// Goertzel power at one frequency, for coarse spectral character checks.
    fn power_at(samples: &[f32], hz: f64) -> f64 {
        let rate = f64::from(SAMPLE_RATE);
        let omega = TAU * hz / rate;
        let coefficient = 2.0 * omega.cos();
        let (mut s1, mut s2) = (0.0_f64, 0.0_f64);
        for &sample in samples {
            let s0 = f64::from(sample) + coefficient * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        s1 * s1 + s2 * s2 - coefficient * s1 * s2
    }

    fn rms(samples: &[f32]) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        let mean_square =
            samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / samples.len() as f64;
        mean_square.sqrt()
    }

    #[test]
    fn sounds_are_normalised_without_clipping_or_dc() {
        for samples in [click(), typing()] {
            let peak = samples
                .iter()
                .map(|sample| f64::from(*sample).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                (peak - 0.5).abs() < 0.02,
                "peak {peak} should sit at -6 dBFS, never clipping"
            );
            let mean = samples.iter().map(|s| f64::from(*s)).sum::<f64>() / samples.len() as f64;
            assert!(mean.abs() < 0.001, "DC offset {mean} must be inaudible");
        }
    }

    #[test]
    fn click_is_a_short_tactile_transient_with_a_warm_body() {
        let samples = click();
        let rate = SAMPLE_RATE as usize;
        let head = &samples[..rate * 8 / 1000];
        let tail = &samples[samples.len() - rate * 5 / 1000..];
        assert!(
            rms(head) > 4.0 * rms(tail),
            "click must decay away: head rms {}, tail rms {}",
            rms(head),
            rms(tail)
        );
        assert!(rms(tail) < 0.02, "click tail must be near silence");
        // Mid-high switch body dominates the top octave; no harsh hiss up high.
        assert!(
            power_at(&samples, 2400.0) > 2.0 * power_at(&samples, 8000.0),
            "click body should live around 2.4 kHz, not in the hiss band"
        );
        // Warm housing thump is present underneath the snap.
        assert!(
            power_at(&samples, 320.0) > power_at(&samples, 120.0),
            "click should carry its 320 Hz housing thump"
        );
    }

    #[test]
    fn typing_is_a_warm_thock_without_hiss_gaps() {
        let samples = typing();
        // Every quarter-second window holds keystrokes: no dead gaps in the bed.
        let window = (SAMPLE_RATE as usize) / 4;
        for chunk in samples.chunks(window) {
            let peak = chunk
                .iter()
                .map(|sample| f64::from(*sample).abs())
                .fold(0.0_f64, f64::max);
            assert!(peak > 0.03, "typing bed window is silent (peak {peak})");
        }
        // Energy sits in the low-mid thock, with a muted transient band above
        // it and nothing harsh at the top.
        assert!(
            power_at(&samples, 250.0) > power_at(&samples, 4000.0),
            "typing should be dominated by the low-mid thock"
        );
        let transient_band: f64 = [1300.0, 1600.0, 1900.0, 2200.0]
            .iter()
            .map(|&hz| power_at(&samples, hz))
            .sum();
        let hiss_band: f64 = [7500.0, 8500.0, 9500.0, 10_500.0]
            .iter()
            .map(|&hz| power_at(&samples, hz))
            .sum();
        assert!(
            transient_band > hiss_band,
            "typing transient should sit in its band, not up in the hiss: {transient_band} vs {hiss_band}"
        );
    }

    #[test]
    fn committed_sounds_match_the_generator() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/sounds");
        for (name, samples) in [("click.wav", click()), ("typing.wav", typing())] {
            let expected = fs::read(root.join(name)).unwrap_or_default();
            assert_eq!(
                expected,
                encode_wav(&samples),
                "assets/sounds/{name} is stale; run `cargo xtask generate-sfx`"
            );
        }
    }
}
