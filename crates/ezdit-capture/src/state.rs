//! Pure recorder phase transitions and the pause-excluding take clock.
//!
//! Nothing in this module touches the OS: the session feeds it a monotonic timestamp taken from a
//! [`Clock`], which keeps the state machine gainfully testable and makes pause/resume behaviour
//! identical on every platform.

use crate::RecorderPhase;
use std::sync::{Arc, Mutex};

/// Allowed transitions. A phase is always allowed to transition to itself, mirroring the
/// TypeScript reference so that redundant HUD actions are harmless.
///
/// `Preparing` sits between `Idle` and `Countdown`: the session opens the OS screen-share picker
/// and its capture stream before the countdown starts, so the countdown never freezes behind a
/// system dialog.
fn allowed(from: RecorderPhase) -> &'static [RecorderPhase] {
    match from {
        RecorderPhase::Idle => &[RecorderPhase::Preparing, RecorderPhase::Cancelled],
        RecorderPhase::Preparing => &[RecorderPhase::Countdown, RecorderPhase::Cancelled],
        RecorderPhase::Countdown => &[RecorderPhase::Recording, RecorderPhase::Cancelled],
        RecorderPhase::Recording => &[RecorderPhase::Paused, RecorderPhase::Stopping],
        RecorderPhase::Paused => &[RecorderPhase::Recording, RecorderPhase::Stopping],
        RecorderPhase::Stopping => &[RecorderPhase::Stopped, RecorderPhase::Cancelled],
        RecorderPhase::Stopped | RecorderPhase::Cancelled => &[],
    }
}

/// Returns `true` when `from` may transition to `to`.
///
/// A phase may always transition to itself; the recorder UI re-sends actions on every tick.
#[must_use]
pub fn can_transition(from: RecorderPhase, to: RecorderPhase) -> bool {
    from == to || allowed(from).contains(&to)
}

/// Validates one transition.
///
/// # Errors
///
/// Returns [`TransitionError`] when the state machine would otherwise skip a phase, which is a
/// programming error rather than a user mistake.
pub fn assert_transition(from: RecorderPhase, to: RecorderPhase) -> Result<(), TransitionError> {
    if can_transition(from, to) {
        Ok(())
    } else {
        Err(TransitionError { from, to })
    }
}

/// An illegal recorder phase transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionError {
    /// Phase the session was in.
    pub from: RecorderPhase,
    /// Phase the caller asked for.
    pub to: RecorderPhase,
}

impl std::fmt::Display for TransitionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "cannot go from {:?} to {:?} while recording",
            self.from, self.to
        )
    }
}

impl std::error::Error for TransitionError {}

/// The monotonic time source a session runs on.
///
/// Production uses [`SystemClock`]; tests and headless UI runs inject [`ManualClock`] so a take can
/// be played out in microseconds.
pub trait Clock: Send + Sync {
    /// Seconds since an arbitrary fixed origin. Only differences are meaningful.
    fn now(&self) -> f64;

    /// The [`std::time::Instant`] corresponding to a [`now`](Clock::now) reading.
    ///
    /// The input backend stamps events from an `Instant` origin, so the session hands it the
    /// instant of the take start (`Timeline.start`) and events come back already take-relative.
    /// Clocks without a real instant (manual test clocks) fall back to `Instant::now()`.
    fn instant_at(&self, _seconds: f64) -> std::time::Instant {
        std::time::Instant::now()
    }
}

/// A monotonic clock backed by [`std::time::Instant`].
#[derive(Clone, Debug)]
pub struct SystemClock {
    origin: std::time::Instant,
}

impl SystemClock {
    /// Starts the clock now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }

    fn instant_at(&self, seconds: f64) -> std::time::Instant {
        if seconds.is_finite() && seconds >= 0.0 {
            self.origin
                .checked_add(std::time::Duration::from_secs_f64(seconds))
                .unwrap_or(self.origin)
        } else {
            self.origin
        }
    }
}

/// A clock the caller advances by hand, used by tests and scripted demos.
#[derive(Clone, Debug)]
pub struct ManualClock {
    now: Arc<Mutex<f64>>,
}

impl ManualClock {
    /// Creates a clock positioned at `seconds`.
    #[must_use]
    pub fn new(seconds: f64) -> Self {
        Self {
            now: Arc::new(Mutex::new(seconds.max(0.0))),
        }
    }

    /// Moves the clock forward.
    pub fn advance(&self, seconds: f64) {
        if let Ok(mut now) = self.now.lock() {
            *now = (*now + seconds.max(0.0)).max(0.0);
        }
    }

    /// Sets the clock to an absolute value.
    pub fn set(&self, seconds: f64) {
        if let Ok(mut now) = self.now.lock() {
            *now = seconds.max(0.0);
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> f64 {
        self.now.lock().map(|now| *now).unwrap_or(0.0)
    }
}

/// Monotonic clock for one take. Paused time never counts towards the duration.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecorderClock {
    /// Clock reading when recording began, `None` before the countdown ends.
    pub started_at: Option<f64>,
    /// Clock reading when the current pause began.
    pub paused_at: Option<f64>,
    /// Total paused seconds so far.
    pub paused_total: f64,
}

impl RecorderClock {
    /// Returns the idle clock.
    #[must_use]
    pub fn idle() -> Self {
        Self::default()
    }
}

/// Starts the take clock at `now`.
#[must_use]
pub fn begin_clock(now: f64) -> RecorderClock {
    RecorderClock {
        started_at: Some(now),
        paused_at: None,
        paused_total: 0.0,
    }
}

/// Freezes the clock at `now`. Pausing twice is a no-op.
#[must_use]
pub fn pause_clock(clock: RecorderClock, now: f64) -> RecorderClock {
    if clock.started_at.is_none() || clock.paused_at.is_some() {
        return clock;
    }
    RecorderClock {
        paused_at: Some(now),
        ..clock
    }
}

/// Restarts a paused clock at `now`, banking the paused interval.
#[must_use]
pub fn resume_clock(clock: RecorderClock, now: f64) -> RecorderClock {
    match (clock.started_at, clock.paused_at) {
        (Some(_), Some(paused_at)) => RecorderClock {
            paused_at: None,
            paused_total: clock.paused_total + (now - paused_at).max(0.0),
            ..clock
        },
        _ => clock,
    }
}

/// Active seconds since the take started, excluding pauses.
#[must_use]
pub fn elapsed_seconds(clock: RecorderClock, now: f64) -> f64 {
    let Some(started_at) = clock.started_at else {
        return 0.0;
    };
    let end = clock.paused_at.unwrap_or(now);
    (((end - started_at) - clock.paused_total) / 1.0).max(0.0)
}

/// Closes the clock, settling any open pause and returning the final duration.
#[must_use]
pub fn freeze_clock(clock: RecorderClock, now: f64) -> (RecorderClock, f64) {
    let settled = match clock.paused_at {
        None => clock,
        Some(paused_at) => RecorderClock {
            paused_at: None,
            paused_total: clock.paused_total + (now - paused_at).max(0.0),
            ..clock
        },
    };
    (settled, elapsed_seconds(settled, now))
}

/// Whole seconds left in a countdown, e.g. 3, 2, 1, 0.
#[must_use]
pub fn countdown_remaining(started_at: f64, now: f64, seconds: f64) -> u32 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    let remaining = seconds - (now - started_at);
    remaining.clamp(0.0, f64::from(u32::MAX)).ceil() as u32
}

/// Formats `m:ss`, or `h:mm:ss` once a take passes an hour.
#[must_use]
pub fn format_elapsed(seconds: f64) -> String {
    let safe = if seconds.is_finite() {
        seconds.max(0.0).floor() as u64
    } else {
        0
    };
    let hours = safe / 3600;
    let minutes = (safe % 3600) / 60;
    let secs = safe % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions_match_the_reference_table() {
        assert!(can_transition(
            RecorderPhase::Idle,
            RecorderPhase::Preparing
        ));
        assert!(can_transition(
            RecorderPhase::Preparing,
            RecorderPhase::Countdown
        ));
        assert!(can_transition(
            RecorderPhase::Countdown,
            RecorderPhase::Recording
        ));
        assert!(!can_transition(
            RecorderPhase::Preparing,
            RecorderPhase::Recording
        ));
        assert!(can_transition(RecorderPhase::Idle, RecorderPhase::Idle));
        assert!(can_transition(
            RecorderPhase::Recording,
            RecorderPhase::Paused
        ));
        assert!(can_transition(
            RecorderPhase::Paused,
            RecorderPhase::Recording
        ));
        assert!(can_transition(
            RecorderPhase::Stopping,
            RecorderPhase::Stopped
        ));
        assert!(!can_transition(
            RecorderPhase::Idle,
            RecorderPhase::Recording
        ));
        assert!(!can_transition(RecorderPhase::Stopped, RecorderPhase::Idle));
        assert!(!can_transition(
            RecorderPhase::Cancelled,
            RecorderPhase::Recording
        ));
        assert!(assert_transition(RecorderPhase::Idle, RecorderPhase::Recording).is_err());
    }

    #[test]
    fn paused_time_does_not_count() {
        let clock = begin_clock(10.0);
        assert!((elapsed_seconds(clock, 13.5) - 3.5).abs() < 1e-9);

        let clock = pause_clock(clock, 13.5);
        assert!((elapsed_seconds(clock, 20.0) - 3.5).abs() < 1e-9);
        // Pausing twice keeps the first pause instant.
        let clock = pause_clock(clock, 17.0);
        assert_eq!(clock.paused_at, Some(13.5));

        let clock = resume_clock(clock, 21.5);
        assert!((clock.paused_total - 8.0).abs() < 1e-9);
        assert!((elapsed_seconds(clock, 25.0) - 7.0).abs() < 1e-9);

        // Resuming an active clock is a no-op.
        let clock = resume_clock(clock, 30.0);
        assert!((clock.paused_total - 8.0).abs() < 1e-9);
    }

    #[test]
    fn freezing_while_paused_keeps_the_frozen_duration() {
        let clock = pause_clock(begin_clock(5.0), 8.0);
        let (settled, elapsed) = freeze_clock(clock, 20.0);
        assert_eq!(settled.paused_at, None);
        assert!((elapsed - 3.0).abs() < 1e-9);
        assert!((settled.paused_total - 12.0).abs() < 1e-9);

        let (_, elapsed) = freeze_clock(begin_clock(0.0), 2.25);
        assert!((elapsed - 2.25).abs() < 1e-9);
    }

    #[test]
    fn idle_clock_never_reports_elapsed_or_pauses() {
        let clock = RecorderClock::idle();
        assert_eq!(elapsed_seconds(clock, 99.0), 0.0);
        assert_eq!(pause_clock(clock, 1.0), clock);
        assert_eq!(resume_clock(clock, 1.0), clock);
    }

    #[test]
    fn countdown_rounds_up_and_stops_at_zero() {
        assert_eq!(countdown_remaining(0.0, 0.0, 3.0), 3);
        assert_eq!(countdown_remaining(0.0, 0.4, 3.0), 3);
        assert_eq!(countdown_remaining(0.0, 2.2, 3.0), 1);
        assert_eq!(countdown_remaining(0.0, 3.5, 3.0), 0);
        assert_eq!(countdown_remaining(0.0, 1.0, 0.0), 0);
        assert_eq!(countdown_remaining(0.0, 1.0, f64::NAN), 0);
    }

    #[test]
    fn elapsed_formatting_matches_the_reference() {
        assert_eq!(format_elapsed(0.0), "00:00");
        assert_eq!(format_elapsed(65.9), "01:05");
        assert_eq!(format_elapsed(3600.0), "1:00:00");
        assert_eq!(format_elapsed(7384.0), "2:03:04");
        assert_eq!(format_elapsed(f64::NAN), "00:00");
    }

    #[test]
    fn system_clock_instant_at_round_trips_now() {
        let clock = SystemClock::new();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let instant = clock.instant_at(clock.now());
        assert!(
            instant.elapsed() < std::time::Duration::from_secs(1),
            "instant_at(now) must be approximately now"
        );
    }

    #[test]
    fn manual_clock_advances() {
        let clock = ManualClock::new(1.0);
        clock.advance(2.5);
        assert!((clock.now() - 3.5).abs() < 1e-9);
        clock.set(-4.0);
        assert_eq!(clock.now(), 0.0);
    }
}
