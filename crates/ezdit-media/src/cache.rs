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
pub(crate) struct FrameCache {
    max_bytes: usize,
    max_entries: usize,
    bytes: usize,
    tick: u64,
    entries: HashMap<String, Entry>,
    by_asset: HashMap<AssetId, BTreeMap<i64, String>>,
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
        }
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
        self.bytes = 0;
    }

    fn trim(&mut self) {
        while self.bytes > self.max_bytes || self.entries.len() > self.max_entries {
            let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(entry.bytes);
                if let Some(keys) = self.by_asset.get_mut(&entry.frame.asset_id) {
                    keys.remove(&entry.ts_us);
                    if keys.is_empty() {
                        self.by_asset.remove(&entry.frame.asset_id);
                    }
                }
            }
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
