//! The audio clock: the sample counter that drives timeline time during playback.
//!
//! The audio callback is the clock master while a stream is running. It publishes the number of
//! frames it has rendered with a single atomic add and never touches [`ezdit_core::Transport`],
//! because transport listeners allocate and may call back into the UI. Non-realtime threads read
//! the clock through [`presentation_time`] (the jitter-free time the preview/poster samples) and
//! keep the transport glued to it with [`sync_transport_smooth`], which writes the time silently
//! via [`Transport::set_time`] — no seek, no emit, no allocation. [`sync_transport`] remains the
//! coarse drift correction (a real seek) for pause/end/seek boundaries only.
//!
//! Ported from the anchor bookkeeping in `src/engine/audio/playback.ts`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use ezdit_core::Transport;

/// Smallest accepted sample rate.
pub const MIN_SAMPLE_RATE: u32 = 8_000;
/// Largest accepted sample rate.
pub const MAX_SAMPLE_RATE: u32 = 192_000;
/// Default drift tolerance before the transport is corrected: 50 ms.
pub const DEFAULT_DRIFT_TOLERANCE: f64 = 0.05;

struct ClockInner {
    sample_rate: AtomicU32,
    anchor_bits: AtomicU64,
    frames: AtomicU64,
    running: AtomicBool,
    generation: AtomicU64,
}

/// A lock-free audio clock shared between the realtime callback and the control thread.
///
/// Cloning is cheap: every handle reads and writes the same atomics.
#[derive(Clone)]
pub struct AudioClock(Arc<ClockInner>);

impl std::fmt::Debug for AudioClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AudioClock")
            .field("sample_rate", &self.sample_rate())
            .field("time", &self.time())
            .field("running", &self.is_running())
            .finish()
    }
}

impl AudioClock {
    /// Creates a stopped clock at `sample_rate` Hz, clamped to
    /// [`MIN_SAMPLE_RATE`]..=[`MAX_SAMPLE_RATE`].
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE);
        Self(Arc::new(ClockInner {
            sample_rate: AtomicU32::new(rate),
            anchor_bits: AtomicU64::new(0.0f64.to_bits()),
            frames: AtomicU64::new(0),
            running: AtomicBool::new(false),
            generation: AtomicU64::new(0),
        }))
    }

    /// Returns the clock rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.0.sample_rate.load(Ordering::Relaxed)
    }

    /// Starts the clock at `timeline_time` seconds.
    ///
    /// Call this from a non-realtime thread only. It resets the frame counter and bumps the
    /// generation so in-flight decodes can be discarded.
    pub fn start(&self, timeline_time: f64) {
        self.locate(timeline_time);
        self.0.generation.fetch_add(1, Ordering::AcqRel);
        self.0.running.store(true, Ordering::Release);
    }

    /// Moves the clock anchor without starting it.
    ///
    /// Lets a paused transport seek: [`AudioClock::time`] then reports the new position and the
    /// next [`AudioClock::start`] continues from there.
    pub fn locate(&self, timeline_time: f64) {
        let time = if timeline_time.is_finite() {
            timeline_time.max(0.0)
        } else {
            0.0
        };
        self.0.anchor_bits.store(time.to_bits(), Ordering::Release);
        self.0.frames.store(0, Ordering::Release);
    }

    /// Stops the clock. The last published time is kept.
    pub fn stop(&self) {
        self.0.running.store(false, Ordering::Release);
    }

    /// Returns `true` while the callback keeps advancing time.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.0.running.load(Ordering::Acquire)
    }

    /// Advances the clock by `frames` rendered frames and returns the new frame total.
    ///
    /// This is the callback half of the clock: one atomic add, no allocation, no listeners.
    pub fn advance(&self, frames: u64) -> u64 {
        self.0.frames.fetch_add(frames, Ordering::AcqRel) + frames
    }

    /// Publishes an absolute frame count, overwriting the previous one.
    ///
    /// Used when a backend reports its own frame counter instead of whole blocks.
    pub fn publish(&self, frames: u64) {
        self.0.frames.store(frames, Ordering::Release);
    }

    /// Returns the frames rendered since the current anchor.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.0.frames.load(Ordering::Acquire)
    }

    /// Returns the generation, bumped on every [`AudioClock::start`].
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.0.generation.load(Ordering::Acquire)
    }

    /// Returns the timeline time the clock currently represents.
    #[must_use]
    pub fn time(&self) -> f64 {
        self.time_at(self.frames())
    }

    /// Returns the timeline time for an absolute frame count since the anchor.
    #[must_use]
    pub fn time_at(&self, frames: u64) -> f64 {
        let anchor = f64::from_bits(self.0.anchor_bits.load(Ordering::Acquire));
        let rate = f64::from(self.sample_rate());
        anchor + frames as f64 / rate
    }

    /// Returns how far the clock is ahead of `timeline_time` in seconds.
    #[must_use]
    pub fn drift(&self, timeline_time: f64) -> f64 {
        self.time() - timeline_time
    }
}

/// Returns the continuous presentation time for one display frame.
///
/// While the audio clock runs this is the clock's own interpolated time, never allowed to move
/// backwards from `last` (the previously presented time) or past the transport duration, so a
/// 60 fps (or 120/144 Hz) sampler sees the playhead glide one display step at a time instead of
/// freezing while drift builds and then jumping. When the clock is stopped it falls back to the
/// transport time (paused/scrubbing, or playback without an audio device).
#[must_use]
pub fn presentation_time(clock: &AudioClock, transport: &Transport, last: f64) -> f64 {
    if clock.is_running() {
        let floor = if last.is_finite() && last > 0.0 {
            last
        } else {
            0.0
        };
        clock.time().max(floor).min(transport.duration())
    } else {
        transport.time()
    }
}

/// Glues a playing transport to the running audio clock, silently.
///
/// Writes [`Transport::set_time`] (one atomic store, no listener emit, no allocation) so the
/// transport advances in small worker-tick steps rather than one coarse seek after the drift
/// tolerance is exceeded. Returns `true` when the transport was updated. Call from a worker or
/// UI thread, never from the audio callback.
pub fn sync_transport_smooth(clock: &AudioClock, transport: &Transport) -> bool {
    if !transport.is_playing() || !clock.is_running() {
        return false;
    }
    transport.set_time(clock.time());
    true
}

/// Brings a playing transport back in line with the audio clock.
///
/// Returns `true` when the transport was corrected. This is the only transport seek the audio
/// path performs; call it from a worker or UI thread, never from the audio callback.
pub fn sync_transport(clock: &AudioClock, transport: &Transport, tolerance: f64) -> bool {
    if !transport.is_playing() || !clock.is_running() {
        return false;
    }
    let limit = if tolerance.is_finite() && tolerance > 0.0 {
        tolerance
    } else {
        DEFAULT_DRIFT_TOLERANCE
    };
    let drift = clock.drift(transport.time());
    if drift.abs() <= limit {
        return false;
    }
    transport.seek(clock.time());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_advances_from_its_anchor() {
        let clock = AudioClock::new(48_000);
        clock.start(2.0);
        assert!(clock.is_running());
        assert_eq!(clock.advance(24_000), 24_000);
        assert!((clock.time() - 2.5).abs() < 1e-12);
        assert_eq!(clock.frames(), 24_000);
    }

    #[test]
    fn publish_overwrites_the_frame_count() {
        let clock = AudioClock::new(8_000);
        clock.start(0.0);
        clock.advance(10);
        clock.publish(4_000);
        assert!((clock.time() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn start_bumps_generation_and_resets_frames() {
        let clock = AudioClock::new(48_000);
        let before = clock.generation();
        clock.start(1.0);
        clock.advance(480);
        clock.start(3.0);
        assert_eq!(clock.generation(), before + 2);
        assert_eq!(clock.frames(), 0);
        assert!((clock.time() - 3.0).abs() < 1e-12);
    }

    #[test]
    fn sample_rate_is_clamped() {
        assert_eq!(AudioClock::new(1).sample_rate(), MIN_SAMPLE_RATE);
        assert_eq!(AudioClock::new(999_999).sample_rate(), MAX_SAMPLE_RATE);
    }

    #[test]
    fn sync_transport_only_seeks_when_drift_exceeds_the_limit() {
        let clock = AudioClock::new(8_000);
        let transport = Transport::new(10.0);
        transport.play();
        transport.seek(0.0);

        clock.start(0.0);
        clock.advance(100); // 0.0125 s ahead
        assert!(!sync_transport(&clock, &transport, 0.05));
        assert_eq!(transport.time(), 0.0);

        clock.advance(1_000); // 0.1375 s ahead
        assert!(sync_transport(&clock, &transport, 0.05));
        assert!((transport.time() - 0.1375).abs() < 1e-12);
    }

    #[test]
    fn presentation_time_glides_at_display_rate_without_freeze_or_jump() {
        // 48 kHz clock sampled once per 60 fps display frame for 3 s: the presented time must
        // advance monotonically in single-frame steps (≈16.7 ms), never freezing for the old
        // 150 ms drift window and then jumping nine frames at once.
        let clock = AudioClock::new(48_000);
        let transport = Transport::new(10.0);
        transport.play();
        clock.start(0.0);
        let frame = 1.0 / 60.0;
        let mut last = presentation_time(&clock, &transport, 0.0);
        assert_eq!(last, 0.0);
        for _ in 0..180 {
            clock.advance(800); // 800 samples @48kHz = exactly one 60 fps frame
            assert!(sync_transport_smooth(&clock, &transport));
            let now = presentation_time(&clock, &transport, last);
            let step = now - last;
            assert!(step > 0.0, "presentation time froze at {now}");
            assert!(
                step <= frame * 1.5,
                "presentation time jumped {step}s in one display frame"
            );
            assert!(
                (step - frame).abs() < 1e-9,
                "step {step} != one frame {frame}"
            );
            last = now;
        }
        assert!((last - 3.0).abs() < 1e-9);
        assert_eq!(transport.time(), last);
    }

    #[test]
    fn presentation_time_falls_back_to_the_transport_when_stopped() {
        let clock = AudioClock::new(48_000);
        let transport = Transport::new(10.0);
        transport.seek(2.5);
        clock.start(2.5);
        clock.advance(48_000);
        clock.stop();
        assert_eq!(presentation_time(&clock, &transport, 0.0), 2.5);
    }

    #[test]
    fn sync_transport_does_nothing_while_paused() {
        let clock = AudioClock::new(8_000);
        let transport = Transport::new(10.0);
        clock.start(0.0);
        clock.advance(4_000);
        assert!(!sync_transport(&clock, &transport, 0.01));
        assert_eq!(transport.time(), 0.0);
    }
}
