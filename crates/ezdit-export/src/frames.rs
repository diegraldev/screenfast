//! Decoded-frame priming and the render ← media adapter for export.
//!
//! Ported from `src/engine/export/frames.ts`. The browser adapter had to await WebCodecs inside a
//! synchronous frame source; here [`crate::ExportMedia`] is already synchronous, so export primes
//! the exact frames the scene will sample and then lets the compositor read them.
//!
//! Requests come from the resolved [`Scene`] rather than from the project: preview and export then
//! sample exactly the same layers, including crossfades, backgrounds and camera framing.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use ezdit_core::AssetId;
use ezdit_media::{FrameLease, FramePixels};
use ezdit_render::{FrameRef, FrameSource};
use ezdit_scene::Scene;

use crate::ExportMedia;

/// One decode a frame needs.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct FrameRequest {
    pub asset_id: AssetId,
    pub source_time: f64,
}

/// Stable request identity; source times are rounded to microseconds.
#[must_use]
pub fn frame_request_key(asset_id: &AssetId, source_time: f64) -> String {
    let time = if source_time.abs() < 1e-9 {
        0.0
    } else {
        source_time
    };
    #[allow(clippy::cast_possible_truncation)]
    let micros = (time * 1_000_000.0).round() as i64;
    format!("{}@{micros}", asset_id.as_str())
}

/// Collects every frame a scene will sample.
#[must_use]
pub fn collect_scene_requests(scene: &Scene) -> Vec<FrameRequest> {
    let mut seen = HashMap::new();
    if let Some(asset_id) = scene.background.asset_id.as_ref() {
        let key = frame_request_key(asset_id, scene.background.source_time);
        seen.insert(
            key,
            FrameRequest {
                asset_id: asset_id.clone(),
                source_time: scene.background.source_time,
            },
        );
    }
    for layer in scene.active_layers() {
        let key = frame_request_key(&layer.asset_id, layer.source_time);
        seen.insert(
            key,
            FrameRequest {
                asset_id: layer.asset_id.clone(),
                source_time: layer.source_time,
            },
        );
    }
    seen.into_values().collect()
}

/// What one priming pass requested and what it could not decode.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrimeReport {
    pub requests: usize,
    pub missing: usize,
}

/// A frame cache sized to the current output frame.
pub struct ExportFrameSource<'a> {
    media: &'a dyn ExportMedia,
    leases: Vec<(String, FrameLease)>,
    keys: Vec<String>,
    last_missing: Vec<String>,
}

impl<'a> ExportFrameSource<'a> {
    /// Creates a source backed by a media provider.
    #[must_use]
    pub fn new(media: &'a dyn ExportMedia) -> Self {
        Self {
            media,
            leases: Vec::new(),
            keys: Vec::new(),
            last_missing: Vec::new(),
        }
    }

    /// Decodes the frames the scene needs, reusing its lease and key vectors.
    pub fn prime(&mut self, scene: &Scene) -> PrimeReport {
        self.leases.clear();
        self.keys.clear();
        self.last_missing.clear();
        let mut report = PrimeReport::default();
        if let Some(asset_id) = scene.background.asset_id.as_ref() {
            self.prime_request(asset_id, scene.background.source_time, &mut report);
        }
        for layer in scene.active_layers() {
            self.prime_request(&layer.asset_id, layer.source_time, &mut report);
        }
        report
    }

    fn prime_request(&mut self, asset_id: &AssetId, source_time: f64, report: &mut PrimeReport) {
        let key = frame_request_key(asset_id, source_time);
        if self.keys.contains(&key) {
            return;
        }
        self.keys.push(key.clone());
        report.requests += 1;
        match self.media.frame_lease(asset_id, source_time) {
            Ok(lease) => self.leases.push((key, lease)),
            Err(error) => {
                report.missing += 1;
                let message = format!(
                    "Could not decode frames from \"{}\": {error}",
                    asset_id.as_str()
                );
                if !self.last_missing.contains(&message) {
                    self.last_missing.push(message);
                }
            }
        }
    }

    /// Warnings produced by the last [`Self::prime`] call.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.last_missing
    }

    /// Drops every lease; the next frame re-decodes what it needs.
    pub fn clear(&mut self) {
        self.leases.clear();
    }

    /// True source-time span `(timestamp, duration)` of the primed lease for
    /// `asset` at `source_time`, when one was decoded. The decode-ahead
    /// scheduler uses the real frame boundaries (not the requested times) to
    /// keep the media decoder perfectly sequential.
    #[must_use]
    pub fn frame_span(&self, asset: &AssetId, source_time: f64) -> Option<(f64, f64)> {
        self.lease(asset, source_time)
            .map(|lease| (lease.timestamp, lease.duration))
    }

    fn lease(&self, asset: &AssetId, source_time: f64) -> Option<&FrameLease> {
        let key = frame_request_key(asset, source_time);
        self.leases
            .iter()
            .find(|(candidate, _)| *candidate == key)
            .map(|(_, lease)| lease)
    }
}

impl FrameSource for ExportFrameSource<'_> {
    fn frame<'a>(&'a self, asset: &AssetId, source_time: f64) -> Option<FrameRef<'a>> {
        let lease = self.lease(asset, source_time)?;
        let (width, height) = lease.size();
        match lease.pixels.as_ref() {
            FramePixels::Rgba8 { pixels, .. } => Some(FrameRef::rgba(pixels, width, height)),
            FramePixels::Nv12 { y, uv, .. } => Some(FrameRef::nv12(y, uv, width, height)),
        }
    }

    fn frame_key(&self, asset: &AssetId, source_time: f64) -> Option<u64> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        frame_request_key(asset, source_time).hash(&mut hasher);
        Some(hasher.finish())
    }
}

/// One sequential decode-ahead batch handed to the worker thread.
#[derive(Clone, Debug, PartialEq)]
pub struct PrefetchJob {
    /// Asset to decode.
    pub asset_id: AssetId,
    /// Source time of the first frame to decode (an exact source-frame start).
    pub from: f64,
    /// Number of sequential source frames to decode.
    pub count: usize,
}

/// Jobs queued in the decode-ahead channel at most. Each job is a short
/// sequential batch, so this bounds unsubmitted decode work to a handful of
/// frames on top of what the media cache already holds.
pub const DECODE_AHEAD_QUEUE: usize = 8;

/// Per-asset sequential position tracker for export decode-ahead.
///
/// The media decoder stays cheap only while requests advance sequentially:
/// a request behind its current position forces a seek to the previous
/// keyframe plus a discard-decode up to the target. The scheduler therefore
/// never asks for a time behind the last submitted frame. It tracks, per
/// asset, the next unsubmitted source-frame start (`cursor`) using the true
/// `(timestamp, duration)` spans reported by primed leases, and emits one
/// batch job per newly reached frame — always starting exactly at the end
/// of the previous batch, so every `prefetch` call continues the decoder's
/// sequential run instead of seeking.
#[derive(Debug)]
pub struct PrefetchScheduler {
    lookahead: usize,
    assets: HashMap<AssetId, AssetCursor>,
}

#[derive(Clone, Copy, Debug)]
struct AssetCursor {
    /// First source-frame start not yet submitted for decode.
    cursor: f64,
    /// Lease timestamp seen on the previous observation.
    prev_ts: f64,
    /// Last requested source time (estimates the step when a lease carries
    /// no duration, e.g. synthetic providers).
    last_request: f64,
}

impl PrefetchScheduler {
    /// Creates a scheduler keeping up to `lookahead` frames decoded ahead of
    /// the frame being primed (clamped to 1..=8 source frames).
    #[must_use]
    pub fn new(lookahead: usize) -> Self {
        Self {
            lookahead: lookahead.clamp(1, 8),
            assets: HashMap::new(),
        }
    }

    /// Re-anchors an asset after its frame was decoded directly (a cache
    /// miss seeks the shared decoder to that frame, invalidating the
    /// caller's idea of its position). The next submitted batch resumes
    /// sequentially at the following source frame.
    pub fn reset(
        &mut self,
        asset: &AssetId,
        lease_ts: f64,
        lease_duration: f64,
        requested: f64,
        fallback_step: f64,
    ) {
        let duration = effective_duration(lease_duration, None, fallback_step);
        self.assets.insert(
            asset.clone(),
            AssetCursor {
                cursor: lease_ts + duration,
                prev_ts: lease_ts,
                last_request: requested,
            },
        );
    }

    /// Observes one primed frame and returns the next decode-ahead batch, if
    /// the sequential cursor has not yet reached the lookahead horizon.
    ///
    /// `lease_ts`/`lease_duration` are the true source span of the frame the
    /// scene sampled; `requested` is the time the scene asked for and
    /// `fallback_step` the export frame step, both only used when a provider
    /// reports a zero duration.
    pub fn observe(
        &mut self,
        asset: &AssetId,
        lease_ts: f64,
        lease_duration: f64,
        requested: f64,
        fallback_step: f64,
    ) -> Option<PrefetchJob> {
        let prior = self.assets.get(asset).copied();
        let step_hint = prior.and_then(|state| {
            let delta = requested - state.last_request;
            (delta > 1e-4 && delta < 1.0).then_some(delta)
        });
        let duration = effective_duration(lease_duration, step_hint, fallback_step);
        if duration.partial_cmp(&1e-9) != Some(std::cmp::Ordering::Greater) {
            return None;
        }
        let mut state = prior.unwrap_or(AssetCursor {
            cursor: lease_ts + duration,
            prev_ts: lease_ts,
            last_request: requested,
        });
        // Re-anchor on discontinuities: a backward jump means a new segment
        // was seeked to, and a prime far beyond the cursor (>2 s, the media
        // decoder's sequential window) cannot be reached by continuing.
        if lease_ts < state.prev_ts - 1e-3 || lease_ts > state.cursor + 2.0 {
            state.cursor = lease_ts + duration;
        }
        state.prev_ts = lease_ts;
        state.last_request = requested;
        // Frames with starts in [cursor, lease_ts + duration * lookahead)
        // still need decoding so the primed frame has `lookahead` successors
        // in the cache.
        let horizon = lease_ts + duration * self.lookahead as f64;
        let mut count = 0_usize;
        while state.cursor + (count as f64) * duration < horizon - 1e-9 {
            count += 1;
        }
        let job = (count > 0).then(|| PrefetchJob {
            asset_id: asset.clone(),
            from: state.cursor,
            count,
        });
        if count > 0 {
            state.cursor += (count as f64) * duration;
        }
        self.assets.insert(asset.clone(), state);
        job
    }
}

fn effective_duration(lease_duration: f64, step_hint: Option<f64>, fallback_step: f64) -> f64 {
    if lease_duration > 1e-9 && lease_duration.is_finite() {
        lease_duration
    } else if let Some(step) = step_hint {
        step
    } else if fallback_step > 1e-9 && fallback_step.is_finite() {
        fallback_step
    } else {
        0.0
    }
}

/// Handle to the scoped decode-ahead worker thread.
///
/// Jobs are submitted with `try_send` on a bounded channel; when the worker
/// falls behind, submissions are dropped and the next primed frame simply
/// decodes on demand (the scheduler re-anchors after such a miss). The
/// worker exists only for the `std::thread::scope` that spawned it, so it
/// always joins before the export loop unwinds.
pub struct DecodeAheadWorker {
    tx: SyncSender<PrefetchJob>,
    submitted: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
}

impl DecodeAheadWorker {
    /// Creates the handle and the job receiver to hand to a scoped thread:
    /// `scope.spawn(|| handle.run_worker(jobs, media))`. Spawning inline in
    /// the caller's `std::thread::scope` keeps the borrow of `media` scoped
    /// to the export loop without an owned provider.
    #[must_use]
    pub fn channel() -> (Self, Receiver<PrefetchJob>) {
        let (tx, jobs) = sync_channel::<PrefetchJob>(DECODE_AHEAD_QUEUE);
        (
            Self {
                tx,
                submitted: Arc::new(AtomicU64::new(0)),
                completed: Arc::new(AtomicU64::new(0)),
            },
            jobs,
        )
    }

    /// The completion counter the worker increments per finished batch.
    #[must_use]
    pub fn completion_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.completed)
    }

    /// Worker loop: drains batches until every handle is dropped, counting
    /// completions so [`Self::wait_idle`] can settle queued work.
    pub fn run_worker(jobs: Receiver<PrefetchJob>, media: &dyn ExportMedia, completed: &AtomicU64) {
        for job in jobs {
            // Errors are deliberately swallowed here: the frame the scene
            // actually needs is decoded (and reported) by the priming path
            // on the render thread.
            let _ = media.prefetch(&job.asset_id, job.from, job.count);
            completed.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Queues one batch without blocking; returns `false` when the bounded
    /// queue is full (the caller re-anchors and retries next frame).
    pub fn submit(&self, job: PrefetchJob) -> bool {
        match self.tx.try_send(job) {
            Ok(()) => {
                self.submitted.fetch_add(1, Ordering::SeqCst);
                true
            }
            Err(_) => false,
        }
    }

    /// Waits until every submitted batch has finished decoding. Used after a
    /// priming miss re-anchored the scheduler, so the next batch resumes
    /// from a known decoder position instead of racing queued work.
    pub fn wait_idle(&self) {
        while self.completed.load(Ordering::SeqCst) < self.submitted.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_scene::{Camera, SceneBackground, SceneLayer};

    #[test]
    fn request_keys_round_to_microseconds() {
        let asset = AssetId::from("asset");
        assert_eq!(
            frame_request_key(&asset, 1.000_000_4),
            frame_request_key(&asset, 1.000_000_1)
        );
        assert_ne!(
            frame_request_key(&asset, 1.0),
            frame_request_key(&asset, 1.001)
        );
    }

    #[test]
    fn scene_requests_include_background_and_layers_once() {
        let asset = AssetId::from("same");
        let mut scene = Scene {
            width: 100,
            height: 100,
            time: 0.0,
            background: SceneBackground {
                asset_id: Some(asset.clone()),
                source_time: 2.0,
                ..SceneBackground::default()
            },
            layers: vec![
                SceneLayer {
                    asset_id: asset.clone(),
                    source_time: 2.0,
                    ..SceneLayer::default()
                },
                SceneLayer {
                    asset_id: asset.clone(),
                    source_time: 2.0,
                    ..SceneLayer::default()
                },
            ],
            layer_count: 2,
            blackout: 0.0,
            motion_blur: 0.0,
            cursor_enabled: false,
            camera: Camera::identity(),
            spotlight: Default::default(),
            lens: Default::default(),
        };
        let requests = collect_scene_requests(&scene);
        assert_eq!(requests.len(), 1);
        scene.layer_count = 0;
        assert_eq!(collect_scene_requests(&scene).len(), 1);
    }

    #[test]
    fn scheduler_emits_one_sequential_batch_then_single_frames() {
        let asset = AssetId::from("screen");
        let step = 1.0 / 60.0;
        let mut scheduler = PrefetchScheduler::new(4);
        // First primed frame: submit the lookahead successors in one batch.
        let first = scheduler
            .observe(&asset, 0.0, step, 0.0, step)
            .expect("initial batch");
        assert_eq!(first.from, step);
        assert_eq!(first.count, 3);
        // Each following frame submits exactly the next sequential frame:
        // batches butt-join (from == previous from + count * step), so the
        // shared decoder never seeks during export.
        let mut expected_from = first.from + (first.count as f64) * step;
        for index in 1..30_u64 {
            let ts = index as f64 * step;
            let job = scheduler
                .observe(&asset, ts, step, ts, step)
                .expect("steady-state job");
            assert_eq!(job.count, 1, "frame {index}");
            assert!((job.from - expected_from).abs() < 1e-9, "frame {index}");
            expected_from += step;
        }
    }

    #[test]
    fn scheduler_reanchors_after_a_backward_jump() {
        let asset = AssetId::from("screen");
        let step = 1.0 / 60.0;
        let mut scheduler = PrefetchScheduler::new(2);
        for index in 0..10_u64 {
            let ts = index as f64 * step;
            let _ = scheduler.observe(&asset, ts, step, ts, step);
        }
        // A later clip segment restarts at an earlier source time.
        let job = scheduler
            .observe(&asset, 0.0, step, 0.0, step)
            .expect("reanchored batch");
        assert_eq!(job.from, step);
    }

    #[test]
    fn scheduler_tracks_source_frames_when_export_up_samples() {
        // 24 fps source exported at 60 fps: the same source frame is primed
        // repeatedly, and only one decode-ahead batch is emitted per new
        // source frame.
        let asset = AssetId::from("screen");
        let source_step = 1.0 / 24.0;
        let mut scheduler = PrefetchScheduler::new(2);
        let mut jobs = 0_usize;
        let times: [f64; 6] = [
            0.0,
            1.0 / 60.0,
            2.0 / 60.0,
            3.0 / 60.0,
            4.0 / 60.0,
            5.0 / 60.0,
        ];
        for time in times {
            let source_index = (time / source_step).floor();
            let ts = source_index * source_step;
            if scheduler
                .observe(&asset, ts, source_step, time, 1.0 / 60.0)
                .is_some()
            {
                jobs += 1;
            }
        }
        // Initial lookahead batch plus one batch per new source frame —
        // never a backward-seeking submission.
        assert_eq!(jobs, 3);
    }
}
