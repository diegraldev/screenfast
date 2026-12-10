//! Byte-budgeted decoded-frame cache.
//!
//! Frames are reference counted with [`std::sync::Arc`]. An entry can leave the cache while a
//! caller still holds a lease; the pixels stay valid until the last lease is dropped, so a render
//! never reads freed memory. Eviction only stops counting the bytes against the budget.

use crate::color::ColorInfo;
use crate::frame_math::{FrameSpan, estimate_frame_bytes, frame_covers, frame_key};
use crate::{FramePixels, MediaEngineOptions};
use ezdit_core::AssetId;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// A decoded frame owned by the cache.
#[derive(Debug)]
pub(crate) struct CachedFrame {
    /// Asset the frame came from.
    pub asset_id: AssetId,
    /// Presentation timestamp in source seconds.
    pub timestamp: f64,
    /// Frame duration in seconds; `0` for stills.
    pub duration: f64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Still images ignore the requested time.
    pub still: bool,
    /// Decoded pixels.
    pub pixels: Arc<FramePixels>,
    /// Colour metadata from the stream.
    pub color: ColorInfo,
}

impl CachedFrame {
    /// Creates a decoded frame and derives its cache size.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        asset_id: AssetId,
        timestamp: f64,
        duration: f64,
        width: u32,
        height: u32,
        still: bool,
        pixels: FramePixels,
        color: ColorInfo,
    ) -> Self {
        Self {
            asset_id,
            timestamp,
            duration,
            width,
            height,
            still,
            pixels: Arc::new(pixels),
            color,
        }
    }

    /// Returns the frame's cache size in bytes.
    fn bytes(&self) -> usize {
        self.pixels
            .byte_len()
            .max(estimate_frame_bytes(self.width, self.height))
    }
}

struct Entry {
    frame: Arc<CachedFrame>,
    ts_us: i64,
    bytes: usize,
    last_used: u64,
}

fn timestamp_us(timestamp: f64) -> i64 {
    (timestamp.max(0.0) * 1e6).round() as i64
}

/// A byte-bounded LRU of decoded frames with lease-safe eviction.
///
/// Eviction is playhead-aware: each preview pump registers a protected window
/// (`[playhead - slack, horizon]`) for its asset, and `trim` evicts LRU entries
/// *outside* every registered window first. Only when the cache is still over
/// budget after everything outside the windows is gone does it fall back to
/// the furthest-ahead frame inside a window. Without this, frames a pump
/// decoded a few seconds ahead aged to LRU-oldest merely because the playhead
/// had not reached them yet, and a competing pump's inserts evicted them
/// before playback ever got there (the two-stream lag regression).
pub(crate) struct FrameCache {
    max_bytes: usize,
    max_entries: usize,
    bytes: usize,
    tick: u64,
    entries: HashMap<String, Entry>,
    by_asset: HashMap<AssetId, BTreeMap<i64, String>>,
    /// Per-asset protected `[start, end]` source-time windows, in seconds.
    protected: HashMap<AssetId, (f64, f64)>,
}

impl FrameCache {
    /// Creates a cache from engine options.
    pub(crate) fn new(options: &MediaEngineOptions) -> Self {
        Self {
            max_bytes: options.max_frame_bytes.max(1),
            max_entries: options.max_frame_entries.max(1),
            bytes: 0,
            tick: 0,
            entries: HashMap::new(),
            by_asset: HashMap::new(),
            protected: HashMap::new(),
        }
    }

    /// Registers (or replaces) the protected window for `asset`.
    ///
    /// Frames whose span overlaps `[start, end]` are evicted only after every
    /// frame outside all protected windows. Bounds are sanitised: a non-finite
    /// start becomes `0`, a non-finite or backwards end collapses to the start.
    pub(crate) fn set_protected(&mut self, asset: &AssetId, start: f64, end: f64) {
        let start = if start.is_finite() {
            start.max(0.0)
        } else {
            0.0
        };
        let end = if end.is_finite() {
            end.max(start)
        } else {
            start
        };
        self.protected.insert(asset.clone(), (start, end));
    }

    /// Drops the protected window for `asset` (pump teardown / asset removal).
    pub(crate) fn clear_protected(&mut self, asset: &AssetId) {
        self.protected.remove(asset);
    }

    /// Whether `entry`'s span overlaps its asset's protected window.
    fn is_protected(&self, entry: &Entry) -> bool {
        if entry.frame.still {
            return false;
        }
        let Some(&(start, end)) = self.protected.get(&entry.frame.asset_id) else {
            return false;
        };
        let span_start = entry.frame.timestamp;
        let span_end = span_start + entry.frame.duration.max(0.0);
        // Overlap test with a small tolerance for frames ending exactly at the
        // window start or starting exactly at the horizon.
        span_end >= start - 1e-6 && span_start <= end + 1e-6
    }

    /// Returns the number of cached entries.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns the bytes currently counted against the budget.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Looks up the frame that covers `time` for an asset.
    ///
    /// Uses the per-asset timestamp index so steady-state playback checks O(1) entries.
    pub(crate) fn find(&mut self, asset: &AssetId, time: f64) -> Option<Arc<CachedFrame>> {
        let index = self.by_asset.get(asset)?;
        let target_us = timestamp_us(time);
        // Check `still` frame at 0 and any frame starting at or just after `time` (within 200 us).
        let mut best_key: Option<String> = None;
        let mut best_dist = f64::INFINITY;

        if let Some(key) = index.get(&0)
            && let Some(entry) = self.entries.get(key)
            && entry.frame.still
        {
            best_key = Some(key.clone());
            best_dist = 0.0;
        }

        if best_key.is_none() {
            for (_, key) in index.range(..=(target_us + 200)).rev().take(4) {
                let Some(entry) = self.entries.get(key) else {
                    continue;
                };
                let frame = &entry.frame;
                let span = FrameSpan {
                    timestamp: frame.timestamp,
                    duration: frame.duration,
                };
                if frame.still || frame_covers(span, time) {
                    let distance = if frame.still {
                        0.0
                    } else {
                        (frame.timestamp - time).abs()
                    };
                    if distance < best_dist {
                        best_dist = distance;
                        best_key = Some(key.clone());
                    }
                }
            }
        }

        let key = best_key?;
        self.tick += 1;
        let tick = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = tick;
        Some(Arc::clone(&entry.frame))
    }

    /// Looks up the newest frame at or before `time`, whether or not it covers the instant.
    ///
    /// Preview playback uses this to keep the last good picture on screen while the exact frame
    /// decodes on a worker thread, instead of flashing or blocking.
    pub(crate) fn at_or_before(&mut self, asset: &AssetId, time: f64) -> Option<Arc<CachedFrame>> {
        let index = self.by_asset.get(asset)?;
        if let Some(key) = index.get(&0)
            && let Some(entry) = self.entries.get(key)
            && entry.frame.still
        {
            return Some(Arc::clone(&entry.frame));
        }
        let target_us = timestamp_us(time) + 2;
        let (_, key) = index.range(..=target_us).next_back()?;
        let key = key.clone();
        self.tick += 1;
        let tick = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = tick;
        Some(Arc::clone(&entry.frame))
    }

    /// Single-lock lookup for preview: returns `(frame, exact)`.
    pub(crate) fn find_or_at_or_before(
        &mut self,
        asset: &AssetId,
        time: f64,
    ) -> Option<(Arc<CachedFrame>, bool)> {
        if let Some(frame) = self.find(asset, time) {
            return Some((frame, true));
        }
        self.at_or_before(asset, time).map(|frame| (frame, false))
    }

    /// Inserts a frame, evicting least-recently-used entries to stay inside the budget.
    ///
    /// Returns `None` when a single frame is larger than the whole budget.
    pub(crate) fn insert(&mut self, frame: CachedFrame) -> Option<Arc<CachedFrame>> {
        let key = frame_key(&frame.asset_id, frame.timestamp);
        let bytes = frame.bytes();
        if bytes > self.max_bytes {
            return None;
        }

        if let Some(previous) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(previous.bytes);
        }

        self.tick += 1;
        let ts_us = if frame.still {
            0
        } else {
            timestamp_us(frame.timestamp)
        };
        let frame = Arc::new(frame);
        let asset = frame.asset_id.clone();
        self.entries.insert(
            key.clone(),
            Entry {
                frame: Arc::clone(&frame),
                ts_us,
                bytes,
                last_used: self.tick,
            },
        );
        self.by_asset.entry(asset).or_default().insert(ts_us, key);
        self.bytes += bytes;
        self.trim();
        Some(frame)
    }

    /// Drops every frame for an asset. Frames still leased stay alive.
    pub(crate) fn clear_asset(&mut self, asset: &AssetId) {
        self.protected.remove(asset);
        if let Some(keys) = self.by_asset.remove(asset) {
            for (_, key) in keys {
                if let Some(entry) = self.entries.remove(&key) {
                    self.bytes = self.bytes.saturating_sub(entry.bytes);
                }
            }
        }
    }

    /// Drops every cached frame.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.by_asset.clear();
        self.protected.clear();
        self.bytes = 0;
    }

    /// Idle trim: evicts every non-still frame that does not cover one of the
    /// `keep` points (asset, source time), returning the bytes freed.
    ///
    /// Still images are always kept (they are the displayed picture for image
    /// and background layers and are few). Everything else — lookahead frames
    /// a pump decoded past a paused playhead, frames from other points of the
    /// timeline — goes, so a paused editor stops pinning tens of megabytes.
    /// Leased frames stay alive for their holders; the pump simply re-decodes
    /// on the next play/scrub.
    pub(crate) fn trim_idle(&mut self, keep: &[(AssetId, f64)]) -> usize {
        let keys: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                if entry.frame.still {
                    return false;
                }
                let span = FrameSpan {
                    timestamp: entry.frame.timestamp,
                    duration: entry.frame.duration,
                };
                !keep.iter().any(|(asset, time)| {
                    asset == &entry.frame.asset_id && frame_covers(span, *time)
                })
            })
            .map(|(key, _)| key.clone())
            .collect();
        let mut freed = 0_usize;
        for key in &keys {
            if let Some(entry) = self.entries.get(key) {
                freed = freed.saturating_add(entry.bytes);
            }
            self.remove_entry(key);
        }
        freed
    }

    /// Removes one entry and its index rows, keeping the byte count honest.
    fn remove_entry(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes = self.bytes.saturating_sub(entry.bytes);
            if let Some(keys) = self.by_asset.get_mut(&entry.frame.asset_id) {
                keys.remove(&entry.ts_us);
                if keys.is_empty() {
                    self.by_asset.remove(&entry.frame.asset_id);
                }
            }
        }
    }

    fn trim(&mut self) {
        while self.bytes > self.max_bytes || self.entries.len() > self.max_entries {
            // Phase 1: least-recently-used frame outside every protected window.
            // Frames behind a playhead (or beyond its horizon) give way before
            // any frame the playhead is about to need.
            let outside = self
                .entries
                .iter()
                .filter(|(_, entry)| !self.is_protected(entry))
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            let key = match outside {
                Some(key) => Some(key),
                None => {
                    // Phase 2 (fallback): everything left is protected and the
                    // protected working set alone exceeds the budget. Evict the
                    // frame furthest ahead of its window start — the playback
                    // path reaches it last, and the pump re-decodes it on demand.
                    self.entries
                        .iter()
                        .max_by(|(left_key, left), (right_key, right)| {
                            let ahead = |entry: &Entry| {
                                let start = self
                                    .protected
                                    .get(&entry.frame.asset_id)
                                    .map_or(0.0, |(start, _)| *start);
                                entry.frame.timestamp - start
                            };
                            ahead(left)
                                .total_cmp(&ahead(right))
                                .then_with(|| right.last_used.cmp(&left.last_used))
                                .then_with(|| left_key.cmp(right_key))
                        })
                        .map(|(key, _)| key.clone())
                }
            };
            let Some(key) = key else {
                break;
            };
            self.remove_entry(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaEngineOptions;

    fn frame(asset: &str, timestamp: f64, width: u32, height: u32) -> CachedFrame {
        let pixels = vec![7; (width * height * 4) as usize];
        CachedFrame::new(
            AssetId::from(asset),
            timestamp,
            if timestamp == 0.0 { 0.0 } else { 0.5 },
            width,
            height,
            timestamp == 0.0,
            FramePixels::Rgba8 {
                width,
                height,
                pixels,
            },
            ColorInfo::default(),
        )
    }

    #[test]
    fn find_returns_the_covering_frame() {
        let options = MediaEngineOptions::default();
        let mut cache = FrameCache::new(&options);
        cache.insert(frame("a", 2.0, 2, 2)).unwrap();
        let found = cache.find(&AssetId::from("a"), 2.25).unwrap();
        assert_eq!(found.timestamp, 2.0);
        assert!(cache.find(&AssetId::from("a"), 3.0).is_none());
    }

    #[test]
    fn eviction_keeps_leased_pixels_alive() {
        let options = MediaEngineOptions {
            max_frame_bytes: 40,
            max_frame_entries: 10,
            ..MediaEngineOptions::default()
        };
        let mut cache = FrameCache::new(&options);
        let first = cache.insert(frame("a", 1.0, 2, 2)).unwrap();
        cache.insert(frame("a", 3.0, 2, 2)).unwrap();
        cache.insert(frame("a", 5.0, 2, 2)).unwrap();
        assert!(cache.bytes() <= 40);
        assert_eq!(cache.len(), 2);
        // The evicted frame is still readable through the lease.
        assert_eq!(first.pixels.size(), (2, 2));
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let options = MediaEngineOptions {
            max_frame_bytes: 10,
            ..MediaEngineOptions::default()
        };
        let mut cache = FrameCache::new(&options);
        assert!(cache.insert(frame("a", 1.0, 100, 100)).is_none());
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn at_or_before_keeps_the_newest_earlier_frame() {
        let options = MediaEngineOptions::default();
        let mut cache = FrameCache::new(&options);
        cache.insert(frame("a", 1.0, 2, 2)).unwrap();
        cache.insert(frame("a", 3.0, 2, 2)).unwrap();
        let found = cache.at_or_before(&AssetId::from("a"), 3.5).unwrap();
        assert_eq!(found.timestamp, 3.0);
        let found = cache.at_or_before(&AssetId::from("a"), 2.0).unwrap();
        assert_eq!(
            found.timestamp, 1.0,
            "frames after the playhead are ignored"
        );
        assert!(cache.at_or_before(&AssetId::from("a"), 0.5).is_none());
    }

    #[test]
    fn protected_window_survives_competing_inserts_behind_frames_evicted_first() {
        // Regression test for the two-stream lag: asset "a" decoded frames a
        // moment ahead of its playhead at 5.0 s; asset "b" then churns the
        // shared cache. The ahead frames are the LRU-oldest (inserted first,
        // not yet played), so plain LRU evicted them before the playhead
        // arrived. With a registered window they must survive while the
        // frames behind the playhead (and b's own older frames) go first.
        let options = MediaEngineOptions {
            max_frame_bytes: 16 * 5,
            max_frame_entries: 100,
            ..MediaEngineOptions::default()
        };
        let mut cache = FrameCache::new(&options);
        cache.set_protected(&AssetId::from("a"), 5.0, 7.0);
        for t in [1.0, 2.0, 5.0, 5.5, 6.0] {
            cache.insert(frame("a", t, 2, 2)).unwrap();
        }
        assert_eq!(cache.len(), 5);

        // One competing insert: a behind-playhead frame goes, ahead frames stay.
        cache.insert(frame("b", 1.0, 2, 2)).unwrap();
        assert!(
            cache.find(&AssetId::from("a"), 1.0).is_none(),
            "behind frame evicted first"
        );
        assert!(cache.find(&AssetId::from("a"), 5.0).is_some());
        assert!(cache.find(&AssetId::from("a"), 5.5).is_some());
        assert!(cache.find(&AssetId::from("a"), 6.0).is_some());

        // More competing inserts: the other behind frame, then b's oldest.
        cache.insert(frame("b", 2.0, 2, 2)).unwrap();
        cache.insert(frame("b", 3.0, 2, 2)).unwrap();
        assert!(cache.find(&AssetId::from("a"), 2.0).is_none());
        assert!(
            cache.find(&AssetId::from("b"), 1.0).is_none(),
            "b has no window: plain LRU"
        );
        assert!(cache.find(&AssetId::from("b"), 3.0).is_some());
        for t in [5.0, 5.5, 6.0] {
            assert!(
                cache.find(&AssetId::from("a"), t).is_some(),
                "protected frame at {t} must survive heavy competing inserts"
            );
        }
        assert!(cache.bytes() <= 16 * 5);
    }

    #[test]
    fn trim_falls_back_to_furthest_ahead_inside_window() {
        // When the protected working set alone exceeds the budget, the frame
        // furthest ahead of its window start is sacrificed first — not the
        // frame nearest the playhead.
        let options = MediaEngineOptions {
            max_frame_bytes: 16 * 3,
            max_frame_entries: 100,
            ..MediaEngineOptions::default()
        };
        let mut cache = FrameCache::new(&options);
        cache.set_protected(&AssetId::from("a"), 5.0, 8.0);
        for t in [5.0, 6.0, 7.0] {
            cache.insert(frame("a", t, 2, 2)).unwrap();
        }
        cache.insert(frame("a", 5.5, 2, 2)).unwrap();
        assert_eq!(cache.len(), 3);
        assert!(
            cache.find(&AssetId::from("a"), 7.0).is_none(),
            "furthest ahead evicted"
        );
        assert!(cache.find(&AssetId::from("a"), 5.0).is_some());
        assert!(cache.find(&AssetId::from("a"), 6.0).is_some());
    }

    #[test]
    fn clearing_protection_restores_plain_lru() {
        let options = MediaEngineOptions {
            max_frame_bytes: 16 * 2,
            max_frame_entries: 100,
            ..MediaEngineOptions::default()
        };
        let mut cache = FrameCache::new(&options);
        cache.set_protected(&AssetId::from("a"), 5.0, 7.0);
        cache.insert(frame("a", 5.0, 2, 2)).unwrap();
        cache.clear_protected(&AssetId::from("a"));
        cache.insert(frame("b", 1.0, 2, 2)).unwrap();
        cache.insert(frame("b", 2.0, 2, 2)).unwrap();
        assert!(
            cache.find(&AssetId::from("a"), 5.0).is_none(),
            "unprotected again: LRU evicts it"
        );
        // clear_asset also drops the registration.
        cache.set_protected(&AssetId::from("a"), 5.0, 7.0);
        cache.clear_asset(&AssetId::from("a"));
        cache.insert(frame("a", 5.0, 2, 2)).unwrap();
        cache.insert(frame("b", 3.0, 2, 2)).unwrap();
        cache.insert(frame("b", 4.0, 2, 2)).unwrap();
        assert!(cache.find(&AssetId::from("a"), 5.0).is_none());
    }

    #[test]
    fn trim_idle_keeps_only_the_displayed_frame_and_stills() {
        let options = MediaEngineOptions::default();
        let mut cache = FrameCache::new(&options);
        cache.insert(frame("a", 1.0, 2, 2)).unwrap();
        cache.insert(frame("a", 3.0, 2, 2)).unwrap();
        cache.insert(frame("a", 5.0, 2, 2)).unwrap();
        // A still for another asset (timestamp 0, still=true in the fixture).
        cache.insert(frame("b", 0.0, 2, 2)).unwrap();
        let before = cache.bytes();
        let freed = cache.trim_idle(&[(AssetId::from("a"), 3.25)]);
        assert_eq!(freed, before - cache.bytes());
        assert!(cache.find(&AssetId::from("a"), 1.0).is_none());
        assert!(cache.find(&AssetId::from("a"), 3.25).is_some());
        assert!(cache.find(&AssetId::from("a"), 5.0).is_none());
        assert!(
            cache.find(&AssetId::from("b"), 0.0).is_some(),
            "stills survive an idle trim"
        );
    }

    #[test]
    fn clear_asset_only_drops_that_asset() {
        let options = MediaEngineOptions::default();
        let mut cache = FrameCache::new(&options);
        cache.insert(frame("a", 1.0, 2, 2)).unwrap();
        cache.insert(frame("b", 1.0, 2, 2)).unwrap();
        cache.clear_asset(&AssetId::from("a"));
        assert!(cache.find(&AssetId::from("a"), 1.0).is_none());
        assert!(cache.find(&AssetId::from("b"), 1.0).is_some());
    }
}
