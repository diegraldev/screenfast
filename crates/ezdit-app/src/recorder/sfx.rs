//! Soft countdown sound cues.
//!
//! The bundled minimalist studio sounds are embedded and played through
//! [`ezdit_audio::spawn_one_shot`], which owns a short-lived background
//! thread per cue: the UI thread never blocks on the audio device, and a
//! machine with no output device simply stays silent (logged at debug
//! level inside the audio crate).
//!
//! - [`play_tick`] — the ultra-soft tick, once per countdown second.
//! - [`play_go`] — the gentle two-tone chime, when recording begins.

use std::sync::{Arc, OnceLock};

use ezdit_capture::RecorderPhase;
use tracing::debug;

/// The bundled countdown tick (60 ms, peak 0.28).
const COUNTDOWN_TICK_WAV: &[u8] = include_bytes!("../../../../assets/sounds/countdown_tick.wav");
/// The bundled record-start chime (130 ms, peak 0.30).
const COUNTDOWN_GO_WAV: &[u8] = include_bytes!("../../../../assets/sounds/countdown_go.wav");

/// Sample rate of the bundled countdown sounds.
const SAMPLE_RATE: u32 = 48_000;

/// Decodes a bundled mono 16-bit PCM WAV to f32 samples for one-shot play.
fn decode_wav(bytes: &[u8]) -> Arc<[f32]> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        debug!("countdown sound skipped: bundled WAV is damaged");
        return Arc::from(Vec::new());
    }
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
        let Some(body) = bytes.get(offset + 8..(offset + 8).saturating_add(size)) else {
            break;
        };
        if chunk == b"data" {
            data = Some(body);
            break;
        }
        offset += 8 + size + (size % 2);
    }
    let Some(data) = data else {
        debug!("countdown sound skipped: bundled WAV has no data chunk");
        return Arc::from(Vec::new());
    };
    let mut samples = Vec::with_capacity(data.len() / 2);
    for pair in data.as_chunks::<2>().0 {
        let value = i16::from_le_bytes([pair[0], pair[1]]);
        samples.push(f32::from(value) / 32_768.0);
    }
    Arc::from(samples)
}

fn tick_samples() -> Arc<[f32]> {
    static SAMPLES: OnceLock<Arc<[f32]>> = OnceLock::new();
    Arc::clone(SAMPLES.get_or_init(|| decode_wav(COUNTDOWN_TICK_WAV)))
}

fn go_samples() -> Arc<[f32]> {
    static SAMPLES: OnceLock<Arc<[f32]>> = OnceLock::new();
    Arc::clone(SAMPLES.get_or_init(|| decode_wav(COUNTDOWN_GO_WAV)))
}

/// Plays the soft countdown tick once, without blocking the caller.
pub fn play_tick() {
    let samples = tick_samples();
    if samples.is_empty() {
        debug!("countdown tick skipped: no samples");
        return;
    }
    ezdit_audio::spawn_one_shot(samples, SAMPLE_RATE);
}

/// Plays the gentle record-start chime once, without blocking the caller.
pub fn play_go() {
    let samples = go_samples();
    if samples.is_empty() {
        debug!("countdown go chime skipped: no samples");
        return;
    }
    ezdit_audio::spawn_one_shot(samples, SAMPLE_RATE);
}

/// The sound a countdown transition should play, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountdownCue {
    /// A countdown second (`3`, `2`, `1`, …) just became visible.
    Tick,
    /// The session just left `Countdown` for `Recording`.
    Go,
    /// Nothing to play (same value repeated, paused, cancelled, …).
    None,
}

/// Decides the cue for one snapshot transition.
///
/// Pure, so the wiring in `app.rs` is a one-line look-up: a tick whenever
/// the countdown integer lands on a new positive value (including the first
/// beat when the countdown phase begins), the chime exactly when the phase
/// moves `Countdown -> Recording`, and nothing for repeated snapshots.
#[must_use]
pub fn cue_for_transition(
    previous_phase: RecorderPhase,
    previous_countdown: u32,
    phase: RecorderPhase,
    countdown: u32,
) -> CountdownCue {
    if previous_phase == RecorderPhase::Countdown && phase == RecorderPhase::Recording {
        return CountdownCue::Go;
    }
    if phase == RecorderPhase::Countdown && countdown >= 1 {
        let entered = previous_phase != RecorderPhase::Countdown;
        let decremented =
            previous_phase == RecorderPhase::Countdown && countdown < previous_countdown;
        if entered || decremented {
            return CountdownCue::Tick;
        }
    }
    CountdownCue::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_fires_when_the_countdown_enters_each_second() {
        // First beat: the phase becomes Countdown at 3.
        assert_eq!(
            cue_for_transition(RecorderPhase::Preparing, 0, RecorderPhase::Countdown, 3),
            CountdownCue::Tick
        );
        // Decrements inside the countdown.
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 3, RecorderPhase::Countdown, 2),
            CountdownCue::Tick
        );
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 2, RecorderPhase::Countdown, 1),
            CountdownCue::Tick
        );
        // A five-second countdown ticks at 5 and 4 too.
        assert_eq!(
            cue_for_transition(RecorderPhase::Idle, 0, RecorderPhase::Countdown, 5),
            CountdownCue::Tick
        );
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 5, RecorderPhase::Countdown, 4),
            CountdownCue::Tick
        );
    }

    #[test]
    fn go_fires_exactly_when_recording_begins() {
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 1, RecorderPhase::Recording, 0),
            CountdownCue::Go
        );
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 0, RecorderPhase::Recording, 0),
            CountdownCue::Go
        );
    }

    #[test]
    fn repeated_or_unrelated_snapshots_stay_silent() {
        // Same countdown value delivered again (polls are frequent).
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 3, RecorderPhase::Countdown, 3),
            CountdownCue::None
        );
        // The final GO beat inside Countdown is not the chime yet.
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 1, RecorderPhase::Countdown, 0),
            CountdownCue::None
        );
        // Cancelling, stopping and idle transitions never cue.
        assert_eq!(
            cue_for_transition(RecorderPhase::Countdown, 2, RecorderPhase::Cancelled, 0),
            CountdownCue::None
        );
        assert_eq!(
            cue_for_transition(RecorderPhase::Recording, 0, RecorderPhase::Paused, 0),
            CountdownCue::None
        );
        assert_eq!(
            cue_for_transition(RecorderPhase::Idle, 0, RecorderPhase::Idle, 0),
            CountdownCue::None
        );
    }

    #[test]
    fn bundled_cues_are_soft_and_click_free() {
        for samples in [tick_samples(), go_samples()] {
            assert!(!samples.is_empty());
            assert!(
                samples
                    .iter()
                    .all(|sample| sample.is_finite() && sample.abs() <= 1.0)
            );
            let peak = samples
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0_f32, f32::max);
            assert!((0.2..=0.35).contains(&peak), "peak {peak}");
            assert!(samples.first().copied().unwrap_or(1.0).abs() < 0.01);
            assert!(samples.last().copied().unwrap_or(1.0).abs() < 0.01);
        }
        assert_eq!(tick_samples().len(), 2_880); // 60 ms at 48 kHz
        assert_eq!(go_samples().len(), 6_240); // 130 ms at 48 kHz
    }
}
