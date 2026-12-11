//! Pure frame math shared by the provider, the cache and tests.

use ezdit_core::AssetId;

/// Default pixel budget for cached frames (96 MiB).
///
/// Tuned on the real two-stream take (`two_stream_bench`, 1080p screen +
/// 720p webcam through one engine): 96 MiB is the smallest budget in the
/// 80–96 MiB range that still serves continuous playback, resume-after-
/// seek-back and scrub-tail all exact (300/300, 0 stale); 80–88 MiB at a
/// 12-frame lead thrash the shared cache (webcam frames evicted by the
/// screen pump, dozens of stale frames), and 64 MiB fails at every lead.
pub const DEFAULT_FRAME_CACHE_BYTES: usize = 96 * 1024 * 1024;
/// Default hard cap on cached frames.
pub const DEFAULT_FRAME_CACHE_ENTRIES: usize = 120;
/// Default number of frames decoded ahead during playback.
///
/// 12 frames (was 48): with the silent 48-frame floor removed from
/// [`preview_lead_secs`], a 12-frame lead — capped at
/// [`MAX_PREVIEW_LEAD_SECS`] for low-fps sources — is enough for the pumps
/// to stay ahead of the playhead on the real take while the shared cache
/// holds roughly half the bytes of the old 48-frame/192 MiB pairing.
pub const DEFAULT_LOOK_AHEAD_FRAMES: usize = 12;
/// Hard cap, in seconds, on how far ahead of the playhead a preview pump decodes.
///
/// Capping by duration (not just frame count) stops a low-fps source such as a
/// 10 fps webcam from decoding ~48 frames — nearly 5 s of video — ahead and
/// starving the shared cache budget that it and the screen pump compete for.
pub const MAX_PREVIEW_LEAD_SECS: f64 = 1.15;
/// How far behind the playhead a pump's protected cache window reaches.
///
/// The small slack keeps the frame the playhead is about to leave (and its
/// neighbours) alive across a display tick while still letting everything
/// older be evicted first under cache pressure.
pub const PROTECTED_SLACK_SECS: f64 = 0.30;

const EPSILON: f64 = 1e-4;

/// How far ahead of the playhead, in seconds, a preview pump may decode.
///
/// The frame-count request is converted with the source frame step and then
/// capped at [`MAX_PREVIEW_LEAD_SECS`]. The caller's request is honored
/// exactly: an explicit request for 6 frames (export), 0 frames (thumbnails)
/// or 12 frames (preview) must not silently become 48 frames of lookahead,
/// so there is no floor under `look_ahead_frames` here.
#[must_use]
pub fn preview_lead_secs(fps: f64, look_ahead_frames: usize) -> f64 {
    let frame_step = if fps.is_finite() && fps > 0.0 {
        1.0 / fps
    } else {
        1.0 / 30.0
    };
    (frame_step * look_ahead_frames as f64).min(MAX_PREVIEW_LEAD_SECS)
}

/// The cache window a pump protects for `playhead`: `[playhead - slack, playhead + lead]`.
///
/// Frames inside the window belong to the imminent playback path, so the cache
/// evicts everything outside every registered window before touching them.
#[must_use]
pub fn protected_window(playhead: f64, lead_secs: f64) -> (f64, f64) {
    if !playhead.is_finite() {
        return (0.0, 0.0);
    }
    let lead = if lead_secs.is_finite() {
        lead_secs.max(0.0)
    } else {
        0.0
    };
    ((playhead - PROTECTED_SLACK_SECS).max(0.0), playhead + lead)
}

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
    fn preview_lead_is_capped_in_seconds_not_frames() {
        // A 10.2 fps webcam asking for 48 frames must not run 4.7 s ahead.
        assert!((preview_lead_secs(10.19, 48) - MAX_PREVIEW_LEAD_SECS).abs() < 1e-9);
        assert!((preview_lead_secs(23.65, 48) - MAX_PREVIEW_LEAD_SECS).abs() < 1e-9);
        // 60 fps keeps the full 48-frame lead: 0.8 s, under the cap.
        assert!((preview_lead_secs(60.0, 48) - 0.8).abs() < 1e-9);
        // Unknown fps falls back to a 30 fps step, then still caps.
        assert!((preview_lead_secs(f64::NAN, 48) - MAX_PREVIEW_LEAD_SECS).abs() < 1e-9);
        // An explicit request above the cap is capped too.
        assert!((preview_lead_secs(30.0, 480) - MAX_PREVIEW_LEAD_SECS).abs() < 1e-9);
    }

    #[test]
    fn preview_lead_honors_the_callers_request_without_a_floor() {
        // Regression: a silent `.max(DEFAULT_LOOK_AHEAD_FRAMES)` floor forced
        // 48 frames even when the caller asked for 0, 6 or 12.
        assert_eq!(preview_lead_secs(60.0, 0), 0.0);
        assert_eq!(preview_lead_secs(10.0, 0), 0.0);
        assert!((preview_lead_secs(60.0, 6) - 0.1).abs() < 1e-9);
        assert!((preview_lead_secs(60.0, 12) - 0.2).abs() < 1e-9);
        assert!((preview_lead_secs(30.0, 12) - 0.4).abs() < 1e-9);
        assert!((preview_lead_secs(10.0, 12) - 1.15).abs() < 1e-9);
    }

    #[test]
    fn protected_window_spans_slack_behind_to_horizon_ahead() {
        let (start, end) = protected_window(5.0, 1.15);
        assert!((start - 4.7).abs() < 1e-9);
        assert!((end - 6.15).abs() < 1e-9);
        // Near the start of the source the window clamps at zero.
        let (start, end) = protected_window(0.1, 1.15);
        assert_eq!(start, 0.0);
        assert!((end - 1.25).abs() < 1e-9);
    }

    #[test]
    fn frame_key_rounds_to_microseconds() {
        let asset = AssetId::from("asset-1");
        assert_eq!(frame_key(&asset, 1.234_567_89), "asset-1#1234568");
    }
}
