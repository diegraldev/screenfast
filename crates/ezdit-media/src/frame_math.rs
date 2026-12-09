//! Pure frame math shared by the provider, the cache and tests.

use ezdit_core::AssetId;

/// Default pixel budget for cached frames (192 MiB).
pub const DEFAULT_FRAME_CACHE_BYTES: usize = 192 * 1024 * 1024;
/// Default hard cap on cached frames.
pub const DEFAULT_FRAME_CACHE_ENTRIES: usize = 120;
/// Default number of frames decoded ahead during playback.
pub const DEFAULT_LOOK_AHEAD_FRAMES: usize = 48;

const EPSILON: f64 = 1e-4;

/// A decoded frame's span on the source timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSpan {
    /// Presentation timestamp in seconds.
    pub timestamp: f64,
    /// Duration in seconds.
    pub duration: f64,
}

/// Approximate decoded size of a frame. YUV 4:2:0 is 1.5 bytes per pixel.
#[must_use]
pub fn estimate_frame_bytes(width: u32, height: u32) -> usize {
    let pixels = u64::from(width) * u64::from(height);
    usize::try_from(pixels.saturating_mul(3) / 2)
        .unwrap_or(usize::MAX)
        .max(1)
}

/// Cache key for an asset frame at a presentation timestamp.
#[must_use]
pub fn frame_key(asset: &AssetId, timestamp: f64) -> String {
    format!(
        "{}#{}",
        asset.as_str(),
        (timestamp.max(0.0) * 1e6).round() as i64
    )
}

/// Clamps a requested time into `[0, duration)`.
#[must_use]
pub fn clamp_time(time: f64, duration: f64) -> f64 {
    if !time.is_finite() {
        return 0.0;
    }
    if duration.is_nan() || duration <= 0.0 {
        return 0.0;
    }
    time.clamp(0.0, (duration - EPSILON).max(0.0))
}

/// Does the decoded frame cover `time`?
#[must_use]
pub fn frame_covers(frame: FrameSpan, time: f64) -> bool {
    let end = frame.timestamp + frame.duration.max(0.0);
    time >= frame.timestamp - EPSILON && time < end + EPSILON
}

/// Snaps a time to the start of a constant-frame-rate frame.
#[must_use]
pub fn frame_time_for(time: f64, fps: Option<f64>) -> f64 {
    match fps {
        Some(fps) if fps.is_finite() && fps > 0.0 => ((time * fps + 1e-6).floor() / fps).max(0.0),
        _ => time.max(0.0),
    }
}

/// Timestamps for look-ahead decoding, starting at the next frame boundary.
#[must_use]
pub fn plan_prefetch_times(from_time: f64, fps: f64, count: usize) -> Vec<f64> {
    if !fps.is_finite() || fps <= 0.0 || count == 0 {
        return Vec::new();
    }
    let start = from_time.max(0.0);
    let first = (start * fps + 1e-6).ceil() / fps;
    (0..count)
        .map(|index| {
            let value = first + index as f64 / fps;
            (value * 1e6).round() / 1e6
        })
        .collect()
}

/// Is a decoded frame close enough to the requested time to count as exact?
#[must_use]
pub fn is_exact_for(frame: FrameSpan, time: f64) -> bool {
    frame_covers(frame, time)
}

/// Distance from a time to the closest frame boundary, in seconds.
#[must_use]
pub fn distance_to_frame(frame: FrameSpan, time: f64) -> f64 {
    if frame_covers(frame, time) {
        return 0.0;
    }
    (time - frame.timestamp)
        .abs()
        .min((time - (frame.timestamp + frame.duration)).abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_bytes_uses_yuv420_estimate() {
        assert_eq!(estimate_frame_bytes(1920, 1080), 1920 * 1080 * 3 / 2);
        assert_eq!(estimate_frame_bytes(0, 0), 1);
    }

    #[test]
    fn clamp_never_reaches_duration() {
        assert_eq!(clamp_time(-5.0, 10.0), 0.0);
        assert!(clamp_time(10.0, 10.0) < 10.0);
        assert_eq!(clamp_time(f64::NAN, 10.0), 0.0);
    }

    #[test]
    fn frame_covers_its_half_open_span() {
        let frame = FrameSpan {
            timestamp: 2.0,
            duration: 0.5,
        };
        assert!(frame_covers(frame, 2.0));
        assert!(frame_covers(frame, 2.499));
        assert!(!frame_covers(frame, 2.6));
    }

    #[test]
    fn prefetch_starts_at_next_boundary() {
        let times = plan_prefetch_times(0.01, 30.0, 3);
        assert_eq!(times.len(), 3);
        assert!((times[0] - 1.0 / 30.0).abs() < 1e-5);
        assert!((times[1] - 2.0 / 30.0).abs() < 1e-5);
    }

    #[test]
    fn frame_key_rounds_to_microseconds() {
        let asset = AssetId::from("asset-1");
        assert_eq!(frame_key(&asset, 1.234_567_89), "asset-1#1234568");
    }
}
