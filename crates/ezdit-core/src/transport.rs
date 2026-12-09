//! The playback transport.
//!
//! Transport state lives outside the UI tree. The playhead updates at display refresh rate while
//! the audio clock is the master during playback, so the state is stored in atomics and listeners
//! are plain callbacks. React/Rune widgets subscribe and write DOM styles directly; they never
//! rebuild a widget tree for a playhead tick.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The shortest duration a transport accepts, matching the TypeScript implementation.
pub const MIN_TRANSPORT_DURATION: f64 = 0.1;

type Listener = Arc<dyn Fn() + Send + Sync>;

struct ListenerEntry {
    id: u64,
    callback: Listener,
}

struct TransportInner {
    time_bits: AtomicU64,
    duration_bits: AtomicU64,
    rate_bits: AtomicU64,
    playing: AtomicBool,
    next_listener: AtomicU64,
    listeners: Mutex<Vec<ListenerEntry>>,
}

/// A cloneable handle to the shared transport.
#[derive(Clone)]
pub struct Transport(Arc<TransportInner>);

/// Removes a listener when dropped.
pub struct Subscription {
    id: u64,
    inner: Arc<TransportInner>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut listeners = self
            .inner
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        listeners.retain(|entry| entry.id != self.id);
    }
}

impl Default for Transport {
    fn default() -> Self {
        Self::new(27.0)
    }
}

impl Transport {
    /// Creates a paused transport with a duration in seconds.
    #[must_use]
    pub fn new(duration: f64) -> Self {
        let duration = if duration.is_finite() {
            duration.max(MIN_TRANSPORT_DURATION)
        } else {
            MIN_TRANSPORT_DURATION
        };
        Self(Arc::new(TransportInner {
            time_bits: AtomicU64::new(0.0f64.to_bits()),
            duration_bits: AtomicU64::new(duration.to_bits()),
            rate_bits: AtomicU64::new(1.0f64.to_bits()),
            playing: AtomicBool::new(false),
            next_listener: AtomicU64::new(1),
            listeners: Mutex::new(Vec::new()),
        }))
    }

    /// Returns the current playhead in seconds.
    #[must_use]
    pub fn time(&self) -> f64 {
        f64::from_bits(self.0.time_bits.load(Ordering::Acquire))
    }

    /// Returns the transport duration in seconds.
    #[must_use]
    pub fn duration(&self) -> f64 {
        f64::from_bits(self.0.duration_bits.load(Ordering::Acquire))
    }

    /// Returns the playback rate multiplier (`1.0` is normal speed).
    #[must_use]
    pub fn rate(&self) -> f64 {
        f64::from_bits(self.0.rate_bits.load(Ordering::Acquire))
    }

    /// Returns `true` while playback is running.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.0.playing.load(Ordering::Acquire)
    }

    /// Moves the playhead, clamped to the transport duration.
    pub fn seek(&self, time: f64) {
        let time = time.clamp(0.0, self.duration());
        self.0.time_bits.store(time.to_bits(), Ordering::Release);
        self.emit();
    }

    /// Moves the playhead silently, clamped to the transport duration.
    ///
    /// Unlike [`Transport::seek`] this never emits to listeners (which allocate), so the audio
    /// worker and UI poll can follow the audio clock every frame without allocation or spurious
    /// listener churn. Listeners that need the position read [`Transport::time`] directly.
    pub fn set_time(&self, time: f64) {
        let time = if time.is_finite() {
            time.clamp(0.0, self.duration())
        } else {
            0.0
        };
        self.0.time_bits.store(time.to_bits(), Ordering::Release);
    }

    /// Replaces the duration and clamps the playhead.
    pub fn set_duration(&self, duration: f64) {
        let duration = if duration.is_finite() {
            duration.max(MIN_TRANSPORT_DURATION)
        } else {
            MIN_TRANSPORT_DURATION
        };
        self.0
            .duration_bits
            .store(duration.to_bits(), Ordering::Release);
        if self.time() > duration {
            self.0
                .time_bits
                .store(duration.to_bits(), Ordering::Release);
        }
        self.emit();
    }

    /// Sets the playback rate multiplier.
    pub fn set_rate(&self, rate: f64) {
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        self.0.rate_bits.store(rate.to_bits(), Ordering::Release);
        self.emit();
    }

    /// Starts playback, rewinding first when parked at the end.
    pub fn play(&self) {
        if self.is_playing() {
            return;
        }
        if self.time() >= self.duration() {
            self.0.time_bits.store(0.0f64.to_bits(), Ordering::Release);
        }
        self.0.playing.store(true, Ordering::Release);
        self.emit();
    }

    /// Pauses playback.
    pub fn pause(&self) {
        if !self.is_playing() {
            return;
        }
        self.0.playing.store(false, Ordering::Release);
        self.emit();
    }

    /// Toggles between play and pause.
    pub fn toggle(&self) {
        if self.is_playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Advances the playhead while playing, stopping at the end.
    ///
    /// Returns `true` when the transport is still playing afterwards.
    pub fn advance(&self, delta_seconds: f64) -> bool {
        if !self.is_playing() {
            return false;
        }
        let delta = if delta_seconds.is_finite() {
            delta_seconds
        } else {
            0.0
        };
        let next = self.time() + delta * self.rate();
        if next >= self.duration() {
            self.0
                .time_bits
                .store(self.duration().to_bits(), Ordering::Release);
            self.0.playing.store(false, Ordering::Release);
            self.emit();
            false
        } else {
            self.0.time_bits.store(next.to_bits(), Ordering::Release);
            self.emit();
            true
        }
    }

    /// Registers a listener invoked on every transport change.
    #[must_use]
    pub fn subscribe(&self, callback: impl Fn() + Send + Sync + 'static) -> Subscription {
        let id = self.0.next_listener.fetch_add(1, Ordering::Relaxed);
        let entry = ListenerEntry {
            id,
            callback: Arc::new(callback),
        };
        self.0
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(entry);
        Subscription {
            id,
            inner: Arc::clone(&self.0),
        }
    }

    /// Returns the number of live listeners.
    #[must_use]
    pub fn listener_count(&self) -> usize {
        self.0
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    fn emit(&self) {
        let listeners: Vec<Listener> = self
            .0
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|entry| Arc::clone(&entry.callback))
            .collect();
        for listener in listeners {
            listener();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn set_time_moves_silently_without_emitting() {
        use std::sync::atomic::AtomicUsize;
        let transport = Transport::new(4.0);
        let ticks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&ticks);
        let _subscription = transport.subscribe(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        transport.set_time(1.25);
        assert_eq!(transport.time(), 1.25);
        transport.set_time(99.0);
        assert_eq!(transport.time(), 4.0, "set_time clamps to the duration");
        assert_eq!(ticks.load(Ordering::Relaxed), 0, "set_time never emits");
    }

    #[test]
    fn seek_clamps_to_duration() {
        let transport = Transport::new(4.0);
        transport.seek(10.0);
        assert_eq!(transport.time(), 4.0);
        transport.seek(-1.0);
        assert_eq!(transport.time(), 0.0);
    }

    #[test]
    fn advance_stops_at_the_end_and_notifies() {
        let transport = Transport::new(2.0);
        let ticks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&ticks);
        let subscription = transport.subscribe(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });

        transport.play();
        assert!(transport.advance(1.0));
        assert!(!transport.advance(5.0));
        assert!(!transport.is_playing());
        assert_eq!(transport.time(), 2.0);
        assert_eq!(ticks.load(Ordering::Relaxed), 3);

        drop(subscription);
        assert_eq!(transport.listener_count(), 0);
    }

    #[test]
    fn play_rewinds_from_the_end() {
        let transport = Transport::new(2.0);
        transport.seek(2.0);
        transport.play();
        assert_eq!(transport.time(), 0.0);
        assert!(transport.is_playing());
    }

    #[test]
    fn duration_never_drops_below_the_minimum() {
        let transport = Transport::new(0.0);
        assert_eq!(transport.duration(), MIN_TRANSPORT_DURATION);
        transport.set_duration(-3.0);
        assert_eq!(transport.duration(), MIN_TRANSPORT_DURATION);
    }
}
