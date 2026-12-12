//! Time-indexed 8-bit alpha cache for prepared webcam mattes.
//!
//! The cache is deliberately small: one R8 frame every sample, keyed by a source
//! time. Preparation picks a sample rate that respects a hard byte budget so a
//! long webcam clip degrades its mask rate instead of growing without bound.
//!
//! Preview and export share [`ProjectMattes`], which implements
//! [`ezdit_scene::MatteSource`]; masks are immutable once prepared, so the render
//! thread can look one up without locking.

use std::collections::HashMap;
use std::sync::Arc;

use ezdit_core::ClipId;
use ezdit_scene::{MatteFrame, MatteSource};

use crate::mask_smoother::{clamp01, mask_to_u8};
use crate::{Mask, MatteInputFrame, MatteProcessor, MlError};

/// Default samples per source second for a prepared matte.
pub const DEFAULT_MATTE_FPS: f64 = 24.0;
/// Default hard cap for one clip's alpha cache.
pub const DEFAULT_MATTE_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Default longest side of a stored alpha mask.
pub const DEFAULT_MATTE_MASK_WIDTH: u32 = 256;
/// Masks below this width lose too much silhouette detail for a 1080p frame.
pub const MIN_MATTE_MASK_WIDTH: u32 = 64;
/// Largest supported stored mask width.
pub const MAX_MATTE_MASK_WIDTH: u32 = 512;

/// Sample plan for one clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MattePlan {
    /// Effective samples per source second.
    pub fps: f64,
    /// Number of frames that fit in the budget.
    pub count: usize,
    /// Maximum frames the budget allows at this resolution.
    pub max_frames: usize,
}

impl MattePlan {
    /// Creates an empty plan.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            fps: 0.0,
            count: 0,
            max_frames: 0,
        }
    }

    /// Bytes needed for `count` frames of `bytes_per_frame`.
    #[must_use]
    pub fn bytes(&self, bytes_per_frame: usize) -> usize {
        self.count.saturating_mul(bytes_per_frame)
    }
}

/// Chooses the effective sample rate so `count * bytes_per_frame <= max_bytes`.
///
/// A longer clip degrades its mask rate instead of growing memory without bound.
#[must_use]
pub fn plan_matte_samples(
    duration: f64,
    desired_fps: f64,
    bytes_per_frame: usize,
    max_bytes: usize,
) -> MattePlan {
    let seconds = if duration.is_finite() {
        duration.max(0.0)
    } else {
        0.0
    };
    let bytes = bytes_per_frame.max(1);
    let budget = max_bytes.max(bytes);
    let max_frames = (budget / bytes).max(1);
    if seconds <= 0.0 {
        return MattePlan {
            fps: 0.0,
            count: 0,
            max_frames,
        };
    }
    let desired = desired_fps.clamp(0.5, 60.0);
    let count = ((seconds * desired).floor() as usize).clamp(1, max_frames);
    MattePlan {
        fps: count as f64 / seconds,
        count,
        max_frames,
    }
}

/// Nearest sample index for a source time, clamped into the cached range.
#[must_use]
pub fn matte_sample_index(
    source_time: f64,
    first_source_time: f64,
    fps: f64,
    count: usize,
) -> Option<usize> {
    if !fps.is_finite() || fps <= 0.0 || count == 0 {
        return None;
    }
    let index = ((source_time - first_source_time) * fps).round();
    if !index.is_finite() {
        return Some(0);
    }
    Some((index as isize).clamp(0, count as isize - 1) as usize)
}

/// A downsampled 8-bit alpha mask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownsampledAlpha {
    /// Mask width in pixels.
    pub width: u32,
    /// Mask height in pixels.
    pub height: u32,
    /// Row-major alpha bytes.
    pub alpha: Vec<u8>,
}

/// Area-averages a float confidence mask into a smaller 8-bit alpha buffer.
#[must_use]
pub fn downsample_alpha(
    alpha: &[f32],
    width: u32,
    height: u32,
    max_width: u32,
) -> DownsampledAlpha {
    let source_width = width.max(1) as usize;
    let source_height = height.max(1) as usize;
    let target_width = (max_width.max(1) as usize).min(source_width);

    if alpha.len() != source_width * source_height {
        return DownsampledAlpha {
            width: 0,
            height: 0,
            alpha: Vec::new(),
        };
    }

    if target_width >= source_width {
        return DownsampledAlpha {
            width: source_width as u32,
            height: source_height as u32,
            alpha: mask_to_u8(alpha),
        };
    }

    let target_height = ((source_height * target_width + source_width / 2) / source_width).max(1);
    let mut data = vec![0_u8; target_width * target_height];

    for ty in 0..target_height {
        let y0 = ty * source_height / target_height;
        let y1 = ((ty + 1) * source_height / target_height).max(y0 + 1);
        for tx in 0..target_width {
            let x0 = tx * source_width / target_width;
            let x1 = ((tx + 1) * source_width / target_width).max(x0 + 1);
            let mut sum = 0.0_f64;
            let mut count = 0_u32;
            for y in y0..y1.min(source_height) {
                let row = y * source_width;
                for x in x0..x1.min(source_width) {
                    sum += clamp01(f64::from(*alpha.get(row + x).unwrap_or(&0.0)));
                    count += 1;
                }
            }
            let value = if count > 0 {
                sum / f64::from(count)
            } else {
                0.0
            };
            data[ty * target_width + tx] = (clamp01(value) * 255.0).round() as u8;
        }
    }

    DownsampledAlpha {
        width: target_width as u32,
        height: target_height as u32,
        alpha: data,
    }
}

/// Preparation phase reported to the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MattePhase {
    /// Frames are being segmented.
    Preparing,
    /// The cache is complete.
    Ready,
}

/// Progress for a webcam matte preparation job.
#[derive(Clone, Debug, PartialEq)]
pub struct MatteProgress {
    /// Clip being prepared.
    pub clip_id: ClipId,
    /// Current phase.
    pub phase: MattePhase,
    /// Frames finished so far.
    pub completed: usize,
    /// Frames planned for this clip.
    pub total: usize,
    /// Progress in `0..=1`.
    pub progress: f64,
    /// Optional human-readable detail.
    pub message: Option<String>,
}

/// Sampling and memory limits for [`prepare_matte_cache`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrepareMatteOptions {
    /// Desired samples per source second before the byte budget clamps it.
    pub fps: f64,
    /// Longest side of the stored alpha mask.
    pub max_mask_width: u32,
    /// Hard cap for this clip's alpha cache.
    pub max_bytes: usize,
}

impl Default for PrepareMatteOptions {
    fn default() -> Self {
        Self {
            fps: DEFAULT_MATTE_FPS,
            max_mask_width: DEFAULT_MATTE_MASK_WIDTH,
            max_bytes: DEFAULT_MATTE_MAX_BYTES,
        }
    }
}

impl PrepareMatteOptions {
    /// The stored mask width after clamping to the supported range.
    #[must_use]
    pub fn resolved_mask_width(&self) -> u32 {
        self.max_mask_width
            .clamp(MIN_MATTE_MASK_WIDTH, MAX_MATTE_MASK_WIDTH)
    }
}

/// Decodes and segments a webcam clip into a time-indexed matte cache.
///
/// `decode` is called for each sampled source time and returns the RGBA frame to
/// segment; `processor` must be configured with `offline = true` for export so every
/// sample runs. A `decode` error aborts preparation and reaches the caller, which
/// should surface it as a toast and keep the clip unmasked.
///
/// # Errors
///
/// Returns the decoder's [`MlError`] or [`MlError::Matte`] when the resulting cache
/// would exceed the byte budget.
pub fn prepare_matte_cache<F, P>(
    clip_id: ClipId,
    source_in: f64,
    duration: f64,
    options: &PrepareMatteOptions,
    mut decode: F,
    processor: &mut dyn MatteProcessor,
    mut on_progress: P,
) -> Result<PreparedMatte, MlError>
where
    F: FnMut(f64) -> Result<MatteInputFrame, MlError>,
    P: FnMut(&MatteProgress),
{
    let seconds = if duration.is_finite() {
        duration.max(0.0)
    } else {
        0.0
    };
    let mask_width = options.resolved_mask_width();
    let bytes_per_frame = mask_width as usize * mask_width as usize;
    let plan = plan_matte_samples(
        seconds,
        if options.fps.is_finite() {
            options.fps
        } else {
            DEFAULT_MATTE_FPS
        },
        bytes_per_frame,
        options.max_bytes,
    );

    let mut frames = Vec::with_capacity(plan.count);
    for index in 0..plan.count {
        let source_time = source_in + index as f64 / plan.fps;
        let input = decode(source_time)?;
        let mask = processor.process(&input, source_time)?;
        frames.push(mask_to_frame(&mask, mask_width));
        on_progress(&MatteProgress {
            clip_id: clip_id.clone(),
            phase: MattePhase::Preparing,
            completed: index + 1,
            total: plan.count,
            progress: (index + 1) as f64 / plan.count.max(1) as f64,
            message: None,
        });
    }

    let cache = PreparedMatte::new(
        clip_id.clone(),
        plan.fps,
        source_in,
        frames,
        options.max_bytes,
    )
    .ok_or_else(|| MlError::Matte {
        message: "The webcam matte cache exceeded its memory budget; lower the mask resolution."
            .to_owned(),
    })?;

    on_progress(&MatteProgress {
        clip_id,
        phase: MattePhase::Ready,
        completed: cache.len(),
        total: plan.count,
        progress: 1.0,
        message: None,
    });
    Ok(cache)
}

/// One clip's prepared, time-indexed matte.
#[derive(Clone, Debug)]
pub struct PreparedMatte {
    clip_id: ClipId,
    frames: Vec<MatteFrame>,
    fps: f64,
    first_source_time: f64,
    bytes: usize,
}

impl PreparedMatte {
    /// Builds a cache from already-downsampled frames.
    ///
    /// Frames are assumed to cover `first_source_time..` at `fps`. Returns `None` when the
    /// frames exceed `max_bytes`, so callers must plan with [`plan_matte_samples`] first.
    #[must_use]
    pub fn new(
        clip_id: ClipId,
        fps: f64,
        first_source_time: f64,
        frames: Vec<MatteFrame>,
        max_bytes: usize,
    ) -> Option<Self> {
        let bytes = frames.iter().map(|frame| frame.alpha.len()).sum::<usize>();
        if bytes > max_bytes {
            return None;
        }
        Some(Self {
            clip_id,
            frames,
            fps,
            first_source_time,
            bytes,
        })
    }

    /// The clip this cache belongs to.
    #[must_use]
    pub fn clip_id(&self) -> &ClipId {
        &self.clip_id
    }

    /// Stored mask width (zero when empty).
    #[must_use]
    pub fn width(&self) -> u32 {
        self.frames.first().map_or(0, |frame| frame.width)
    }

    /// Stored mask height (zero when empty).
    #[must_use]
    pub fn height(&self) -> u32 {
        self.frames.first().map_or(0, |frame| frame.height)
    }

    /// Effective samples per source second.
    #[must_use]
    pub fn fps(&self) -> f64 {
        self.fps
    }

    /// First source time covered by the cache.
    #[must_use]
    pub fn first_source_time(&self) -> f64 {
        self.first_source_time
    }

    /// Number of cached frames.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// `true` when nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Bytes of alpha held by this cache.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.bytes
    }

    /// All cached frames.
    #[must_use]
    pub fn frames(&self) -> &[MatteFrame] {
        &self.frames
    }

    /// Nearest frame for a source time, or `None` when the cache is empty.
    #[must_use]
    pub fn frame_at(&self, source_time: f64) -> Option<&MatteFrame> {
        let index = matte_sample_index(
            source_time,
            self.first_source_time,
            self.fps,
            self.frames.len(),
        )?;
        self.frames.get(index)
    }
}

impl MatteSource for PreparedMatte {
    fn matte(&self, clip_id: &ClipId, source_time: f64) -> Option<&MatteFrame> {
        if clip_id == &self.clip_id {
            self.frame_at(source_time)
        } else {
            None
        }
    }
}

/// Shared map of prepared mattes, usable as the compositor's [`MatteSource`].
///
/// Clones are cheap: the map and every per-clip cache live behind `Arc`s, so
/// preview and export can hold their own handle to the same immutable caches
/// without copying a single alpha byte per frame.
#[derive(Clone, Debug, Default)]
pub struct ProjectMattes {
    caches: Arc<HashMap<ClipId, Arc<PreparedMatte>>>,
}

impl ProjectMattes {
    /// Builds a source from per-clip caches, dropping any that would exceed `max_bytes` in total.
    #[must_use]
    pub fn new(caches: Vec<PreparedMatte>, max_bytes: usize) -> Self {
        let mut map = HashMap::new();
        let mut total = 0_usize;
        for cache in caches {
            if total.saturating_add(cache.byte_len()) > max_bytes {
                tracing::warn!(
                    clip = %cache.clip_id(),
                    bytes = cache.byte_len(),
                    max_bytes,
                    "webcam matte cache skipped because it would exceed the project budget"
                );
                continue;
            }
            total += cache.byte_len();
            map.insert(cache.clip_id.clone(), Arc::new(cache));
        }
        Self {
            caches: Arc::new(map),
        }
    }

    /// Builds a source from already-validated caches.
    #[must_use]
    pub fn from_map(caches: HashMap<ClipId, PreparedMatte>) -> Self {
        Self {
            caches: Arc::new(
                caches
                    .into_iter()
                    .map(|(clip_id, cache)| (clip_id, Arc::new(cache)))
                    .collect(),
            ),
        }
    }

    /// Builds a source sharing already-prepared caches (no alpha copies).
    #[must_use]
    pub fn from_shared(caches: Arc<HashMap<ClipId, Arc<PreparedMatte>>>) -> Self {
        Self { caches }
    }

    /// Returns the cache for a clip.
    #[must_use]
    pub fn get(&self, clip_id: &ClipId) -> Option<&PreparedMatte> {
        self.caches.get(clip_id).map(|cache| cache.as_ref())
    }

    /// Number of prepared clips.
    #[must_use]
    pub fn len(&self) -> usize {
        self.caches.len()
    }

    /// `true` when no clip has a prepared matte.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.caches.is_empty()
    }

    /// Total alpha bytes across all caches.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.caches
            .values()
            .map(|cache| cache.byte_len())
            .sum::<usize>()
    }

    /// Drops every cache. Existing clones keep their own immutable snapshot.
    pub fn dispose(&mut self) {
        self.caches = Arc::new(HashMap::new());
    }
}

impl MatteSource for ProjectMattes {
    fn matte(&self, clip_id: &ClipId, source_time: f64) -> Option<&MatteFrame> {
        self.caches.get(clip_id)?.frame_at(source_time)
    }
}

/// Converts a smoothed float [`Mask`] into an 8-bit frame downsampled to `max_width`.
#[must_use]
pub fn mask_to_frame(mask: &Mask, max_width: u32) -> MatteFrame {
    let down = downsample_alpha(&mask.alpha, mask.width, mask.height, max_width);
    MatteFrame {
        width: down.width,
        height: down.height,
        alpha: down.alpha,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn frame(width: u32, height: u32, value: u8) -> MatteFrame {
        MatteFrame {
            width,
            height,
            alpha: vec![value; width as usize * height as usize],
        }
    }

    #[test]
    fn plan_chooses_effective_fps_within_budget() {
        let bytes = 256 * 256;
        let plan = plan_matte_samples(600.0, 24.0, bytes, DEFAULT_MATTE_MAX_BYTES);
        assert_eq!(plan.max_frames, 1024);
        assert_eq!(plan.count, 1024);
        assert!((plan.fps - 1024.0 / 600.0).abs() < 1e-9);
        assert!(plan.bytes(bytes) <= DEFAULT_MATTE_MAX_BYTES);
    }

    #[test]
    fn plan_keeps_short_clips_at_desired_rate() {
        let bytes = 256 * 256;
        let plan = plan_matte_samples(2.0, 24.0, bytes, DEFAULT_MATTE_MAX_BYTES);
        assert_eq!(plan.count, 48);
        assert!((plan.fps - 24.0).abs() < 1e-9);
    }

    #[test]
    fn plan_handles_zero_and_invalid_duration() {
        assert_eq!(plan_matte_samples(0.0, 24.0, 1024, 4096).count, 0);
        assert_eq!(plan_matte_samples(f64::NAN, 24.0, 1024, 4096).count, 0);
    }

    #[test]
    fn plan_never_exceeds_budget_for_any_duration() {
        let bytes = 128 * 72;
        for duration in [0.1_f64, 1.0, 9.5, 61.0, 3600.0] {
            let plan = plan_matte_samples(duration, 30.0, bytes, 64 * 1024);
            assert!(plan.bytes(bytes) <= 64 * 1024);
        }
    }

    #[test]
    fn sample_index_clamps_into_range() {
        assert_eq!(matte_sample_index(0.0, 0.0, 24.0, 10), Some(0));
        assert_eq!(matte_sample_index(-5.0, 0.0, 24.0, 10), Some(0));
        assert_eq!(matte_sample_index(100.0, 0.0, 24.0, 10), Some(9));
        assert_eq!(matte_sample_index(0.5, 0.0, 24.0, 10), Some(9));
        assert_eq!(matte_sample_index(0.0, 0.0, 0.0, 10), None);
        assert_eq!(matte_sample_index(0.0, 0.0, 24.0, 0), None);
    }

    #[test]
    fn downsample_area_averages_and_keeps_aspect() {
        let alpha = vec![1.0_f32; 4 * 4];
        let down = downsample_alpha(&alpha, 4, 4, 2);
        assert_eq!((down.width, down.height), (2, 2));
        assert_eq!(down.alpha, vec![255; 4]);
    }

    #[test]
    fn downsample_returns_full_size_below_cap() {
        let alpha = vec![0.0, 1.0, 0.5, 0.25];
        let down = downsample_alpha(&alpha, 2, 2, 256);
        assert_eq!((down.width, down.height), (2, 2));
        assert_eq!(down.alpha, vec![0, 255, 128, 64]);
    }

    #[test]
    fn downsample_rejects_mismatched_buffer() {
        let down = downsample_alpha(&[0.0, 1.0], 2, 2, 1);
        assert!(down.alpha.is_empty());
        assert_eq!(down.width, 0);
    }

    #[test]
    fn prepared_matte_looks_up_nearest_frame() {
        let clip_id = ClipId::from("clip-webcam");
        let cache = PreparedMatte::new(
            clip_id.clone(),
            10.0,
            2.0,
            vec![frame(2, 2, 10), frame(2, 2, 20), frame(2, 2, 30)],
            1024,
        )
        .unwrap();
        assert_eq!(cache.frame_at(2.0).unwrap().alpha, vec![10; 4]);
        assert_eq!(cache.frame_at(2.06).unwrap().alpha, vec![20; 4]);
        assert_eq!(cache.frame_at(99.0).unwrap().alpha, vec![30; 4]);
        assert_eq!(cache.matte(&clip_id, 2.0).unwrap().alpha, vec![10; 4]);
        assert!(cache.matte(&ClipId::from("other"), 2.0).is_none());
    }

    #[test]
    fn prepared_matte_refuses_a_cache_over_budget() {
        let cache = PreparedMatte::new(ClipId::from("clip"), 24.0, 0.0, vec![frame(8, 8, 1)], 32);
        assert!(cache.is_none());
    }

    #[test]
    fn project_mattes_enforces_total_budget() {
        let first =
            PreparedMatte::new(ClipId::from("a"), 1.0, 0.0, vec![frame(4, 4, 1)], 1024).unwrap();
        let second =
            PreparedMatte::new(ClipId::from("b"), 1.0, 0.0, vec![frame(4, 4, 2)], 1024).unwrap();
        let source = ProjectMattes::new(vec![first, second], 16);
        assert_eq!(source.len(), 1);
        assert_eq!(source.byte_len(), 16);
        assert!(source.get(&ClipId::from("a")).is_some());
        assert!(source.get(&ClipId::from("b")).is_none());
    }

    #[test]
    fn project_mattes_is_a_source_and_can_dispose() {
        let clip_id = ClipId::from("clip");
        let cache =
            PreparedMatte::new(clip_id.clone(), 10.0, 0.0, vec![frame(2, 2, 7)], 1024).unwrap();
        let mut source = ProjectMattes::new(vec![cache], 1024);
        assert!(source.matte(&clip_id, 0.0).is_some());
        assert_eq!(source.byte_len(), 4);
        source.dispose();
        assert!(source.is_empty());
        assert!(source.matte(&clip_id, 0.0).is_none());
    }

    #[test]
    fn mask_to_frame_downsamples_and_converts_to_bytes() {
        let mask = Mask {
            width: 4,
            height: 2,
            alpha: vec![1.0; 8],
            timestamp: 0.0,
        };
        let frame = mask_to_frame(&mask, 2);
        assert_eq!((frame.width, frame.height), (2, 1));
        assert_eq!(frame.alpha, vec![255; 2]);
    }

    struct StubProcessor;

    impl MatteProcessor for StubProcessor {
        fn process(&mut self, frame: &MatteInputFrame, time: f64) -> Result<Mask, crate::MlError> {
            Ok(Mask {
                width: frame.width,
                height: frame.height,
                alpha: vec![1.0; frame.width as usize * frame.height as usize],
                timestamp: time,
            })
        }

        fn dispose(&mut self) {}
    }

    fn stub_frame() -> MatteInputFrame {
        MatteInputFrame {
            width: 64,
            height: 64,
            rgba: vec![255; 64 * 64 * 4],
        }
    }

    #[test]
    fn prepare_cache_samples_at_the_planned_rate() {
        let options = PrepareMatteOptions {
            fps: 2.0,
            max_mask_width: 64,
            max_bytes: DEFAULT_MATTE_MAX_BYTES,
        };
        let mut decoded = Vec::new();
        let mut progress = Vec::new();
        let cache = prepare_matte_cache(
            ClipId::from("clip"),
            1.0,
            2.0,
            &options,
            |time| {
                decoded.push(time);
                Ok(stub_frame())
            },
            &mut StubProcessor,
            |update| progress.push(update.clone()),
        )
        .unwrap();
        assert_eq!(decoded, vec![1.0, 1.5, 2.0, 2.5]);
        assert_eq!(cache.len(), 4);
        assert_eq!(cache.width(), 64);
        assert_eq!(progress.len(), 5);
        assert_eq!(progress.last().unwrap().phase, MattePhase::Ready);
        assert_eq!(progress.last().unwrap().progress, 1.0);
    }

    #[test]
    fn prepare_cache_respects_the_byte_budget() {
        let bytes_per_frame = 64 * 64;
        let options = PrepareMatteOptions {
            fps: 24.0,
            max_mask_width: 64,
            max_bytes: bytes_per_frame * 2,
        };
        let cache = prepare_matte_cache(
            ClipId::from("clip"),
            0.0,
            10.0,
            &options,
            |_| Ok(stub_frame()),
            &mut StubProcessor,
            |_| {},
        )
        .unwrap();
        assert!(cache.len() <= 2);
        assert!(cache.byte_len() <= bytes_per_frame * 2);
    }
}
