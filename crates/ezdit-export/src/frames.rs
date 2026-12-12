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

/// Source time rounded to microseconds, the identity unit for frame requests.
#[allow(clippy::cast_possible_truncation)]
fn request_micros(source_time: f64) -> i64 {
    let time = if source_time.abs() < 1e-9 {
        0.0
    } else {
        source_time
    };
    (time * 1_000_000.0).round() as i64
}

/// Stable request identity; source times are rounded to microseconds.
#[must_use]
pub fn frame_request_key(asset_id: &AssetId, source_time: f64) -> String {
    format!("{}@{}", asset_id.as_str(), request_micros(source_time))
}

fn push_request(
    requests: &mut Vec<FrameRequest>,
    seen: &mut Vec<(AssetId, i64)>,
    asset_id: &AssetId,
    source_time: f64,
) {
    let micros = request_micros(source_time);
    if seen.iter().any(|(id, at)| id == asset_id && *at == micros) {
        return;
    }
    seen.push((asset_id.clone(), micros));
    requests.push(FrameRequest {
        asset_id: asset_id.clone(),
        source_time,
    });
}

/// Collects every frame a scene will sample.
///
/// Dedup is a linear scan: a scene samples a handful of layers, so this runs
/// allocation-free after warm-up instead of building a hash map per frame.
#[must_use]
pub fn collect_scene_requests(scene: &Scene) -> Vec<FrameRequest> {
    let mut requests = Vec::new();
    let mut seen: Vec<(AssetId, i64)> = Vec::new();
    if let Some(asset_id) = scene.background.asset_id.as_ref() {
        push_request(
            &mut requests,
            &mut seen,
            asset_id,
            scene.background.source_time,
        );
    }
    for layer in scene.active_layers() {
        push_request(&mut requests, &mut seen, &layer.asset_id, layer.source_time);
    }
    requests
}

/// What one priming pass requested and what it could not decode.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrimeReport {
    pub requests: usize,
    pub missing: usize,
    /// Requests served by a lease retained from the previous frame because it
    /// still covers the requested source time (up-sampled repeats): no media
    /// call, no decode, no seek.
    pub reused: usize,
    /// Requests whose decode took longer than a cache hit ever should. A
    /// cache hit is microseconds; a real (possibly seek + discard) decode is
    /// milliseconds. The export loop uses this — not a whole-prime wall
    /// clock — to decide the shared decoder was repositioned and the
    /// prefetch scheduler must re-anchor.
    pub slow_decodes: usize,
}

/// A `frame_lease` call slower than this decoded a frame rather than hitting
/// the media cache outright.
const SLOW_DECODE_MS: u64 = 2;

/// Mirrors `ezdit_media::frame_math::frame_covers` (including its epsilon):
/// does this lease's span cover `time`? Still-style leases with no duration
/// only cover their exact timestamp.
fn lease_covers(lease: &FrameLease, time: f64) -> bool {
    if lease.duration > 1e-9 {
        time >= lease.timestamp - 1e-4 && time < lease.timestamp + lease.duration + 1e-4
    } else {
        (time - lease.timestamp).abs() <= 1e-4
    }
}

/// Strict half-open variant for prime reuse: an instant exactly at a frame's
/// end belongs to the next frame, so the retained lease must not claim it
/// (the media cache resolves the same boundary to the nearer frame).
fn lease_covers_for_reuse(lease: &FrameLease, time: f64) -> bool {
    if lease.duration > 1e-9 {
        time >= lease.timestamp - 1e-4 && time < lease.timestamp + lease.duration
    } else {
        (time - lease.timestamp).abs() <= 1e-4
    }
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
    ///
    /// Leases from the previous frame are retained for the duration of this
    /// call: an up-sampled repeat (a 30 fps source at 60 fps export) reuses
    /// the covering lease instead of asking the media engine again, so the
    /// repeat costs no decode and no seek. Leases the scene no longer
    /// samples are pruned before returning.
    pub fn prime(&mut self, scene: &Scene) -> PrimeReport {
        self.keys.clear();
        self.last_missing.clear();
        let mut report = PrimeReport::default();
        if let Some(asset_id) = scene.background.asset_id.as_ref() {
            self.prime_request(asset_id, scene.background.source_time, &mut report);
        }
        for layer in scene.active_layers() {
            self.prime_request(&layer.asset_id, layer.source_time, &mut report);
        }
        let keys = std::mem::take(&mut self.keys);
        self.leases.retain(|(key, _)| keys.iter().any(|k| k == key));
        self.keys = keys;
        report
    }

    fn prime_request(&mut self, asset_id: &AssetId, source_time: f64, report: &mut PrimeReport) {
        let key = frame_request_key(asset_id, source_time);
        if self.keys.contains(&key) {
            return;
        }
        // A retained lease that still covers this instant is the same source
        // frame the previous output frame sampled: reuse it verbatim.
        if let Some(lease) = self
            .leases
            .iter()
            .find(|(_, lease)| {
                lease.asset_id == *asset_id && lease_covers_for_reuse(lease, source_time)
            })
            .map(|(_, lease)| lease.clone())
        {
            self.keys.push(key.clone());
            self.leases.push((key, lease));
            report.reused += 1;
            return;
        }
        self.keys.push(key.clone());
        report.requests += 1;
        let started = std::time::Instant::now();
        match self.media.frame_lease(asset_id, source_time) {
            Ok(lease) => {
                if started.elapsed().as_millis() > u128::from(SLOW_DECODE_MS) {
                    report.slow_decodes += 1;
                }
                self.leases.push((key, lease));
            }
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
        if let Some((_, lease)) = self.leases.iter().find(|(candidate, _)| *candidate == key) {
            return Some(lease);
        }
        // Covering fallback: the newest lease whose span contains the instant
        // (boundary-epsilon overlaps resolve to the later frame).
        self.leases
            .iter()
            .filter(|(_, lease)| lease.asset_id == *asset && lease_covers(lease, source_time))
            .max_by(|left, right| left.1.timestamp.total_cmp(&right.1.timestamp))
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
        // Identity is the decoded frame's own timestamp, not the requested
        // time: at 60 fps over a 30 fps source the same source frame is
        // sampled at two different requested times and must keep one key, or
        // the texture cache re-uploads identical planes every output frame.
        let identity_time = self
            .lease(asset, source_time)
            .map_or(source_time, |lease| lease.timestamp);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        frame_request_key(asset, identity_time).hash(&mut hasher);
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

    /// Rewinds an asset's cursor to the start of a batch whose submission was
    /// dropped (decode-ahead queue full), so the next observation re-emits
    /// the same sequential run instead of skipping frames the decoder never
    /// decoded ahead — the skip that used to force a seek on the next prime.
    pub fn rewind(&mut self, job: &PrefetchJob) {
        if let Some(state) = self.assets.get_mut(&job.asset_id)
            && state.cursor > job.from
        {
            state.cursor = job.from;
        }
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
    /// queue is full (the caller rewinds the scheduler cursor and retries
    /// next frame).
    pub fn submit(&self, job: &PrefetchJob) -> bool {
        match self.tx.try_send(job.clone()) {
            Ok(()) => {
                self.submitted.fetch_add(1, Ordering::SeqCst);
                true
            }
            Err(_) => false,
        }
    }

    /// Waits until every submitted batch has finished decoding. Used after a
    /// priming miss re-anchored the scheduler, so the next batch resumes
    /// from a known decoder position instead of racing queued work. Parks in
    /// 1 ms slices: a yield-spin here burns a core the decoder threads need.
    pub fn wait_idle(&self) {
        while self.completed.load(Ordering::SeqCst) < self.submitted.load(Ordering::SeqCst) {
            std::thread::park_timeout(std::time::Duration::from_millis(1));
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

    #[test]
    fn scheduler_rewind_reissues_a_dropped_batch() {
        let asset = AssetId::from("screen");
        let step = 1.0 / 60.0;
        let mut scheduler = PrefetchScheduler::new(2);
        let dropped = scheduler
            .observe(&asset, 0.0, step, 0.0, step)
            .expect("initial batch");
        // The submission was dropped (queue full): rewind and the same
        // sequential batch is emitted again instead of being skipped.
        scheduler.rewind(&dropped);
        let retried = scheduler
            .observe(&asset, 0.0, step, 0.0, step)
            .expect("re-emitted batch");
        assert_eq!(retried, dropped);
    }

    #[test]
    fn decode_ahead_submit_reports_a_full_queue() {
        let (worker, _jobs) = DecodeAheadWorker::channel();
        let job = PrefetchJob {
            asset_id: AssetId::from("screen"),
            from: 0.0,
            count: 1,
        };
        for _ in 0..DECODE_AHEAD_QUEUE {
            assert!(worker.submit(&job));
        }
        assert!(!worker.submit(&job), "a full queue drops without blocking");
    }

    /// A 30 fps source behind the export seam: every request is answered with
    /// the covering source frame, and calls are counted.
    struct CountingMedia {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl ExportMedia for CountingMedia {
        fn frame_lease(
            &self,
            asset: &AssetId,
            source_time: f64,
        ) -> Result<FrameLease, ezdit_media::MediaError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let step = 1.0 / 30.0;
            let timestamp = (source_time / step).floor() * step;
            Ok(FrameLease {
                asset_id: asset.clone(),
                timestamp,
                duration: step,
                exact: true,
                pixels: Arc::new(FramePixels::Rgba8 {
                    width: 2,
                    height: 2,
                    pixels: vec![7; 16],
                }),
                color: ezdit_media::ColorInfo::default(),
            })
        }

        fn decode_audio(
            &self,
            _asset: &AssetId,
            _options: &ezdit_media::AudioDecodeOptions,
        ) -> Result<ezdit_media::AudioBuffer, ezdit_media::MediaError> {
            Err(ezdit_media::MediaError::NoAudio {
                name: "counting".to_owned(),
            })
        }

        fn prefetch(
            &self,
            _asset: &AssetId,
            _from: f64,
            _frames: usize,
        ) -> Result<(), ezdit_media::MediaError> {
            Ok(())
        }
    }

    fn scene_at(asset: &AssetId, source_time: f64) -> Scene {
        Scene {
            width: 100,
            height: 100,
            time: source_time,
            background: SceneBackground::default(),
            layers: vec![SceneLayer {
                asset_id: asset.clone(),
                source_time,
                ..SceneLayer::default()
            }],
            layer_count: 1,
            blackout: 0.0,
            motion_blur: 0.0,
            cursor_enabled: false,
            camera: Camera::identity(),
            spotlight: Default::default(),
            lens: Default::default(),
        }
    }

    #[test]
    fn upsampled_export_primes_reuse_each_source_frame_once() {
        // 60 fps export over a 30 fps/VFR-style source: six output primes
        // sample three source frames. The media seam must be asked once per
        // source frame (never re-decoded on a repeat), and the frame
        // identity the texture cache keys on must stay constant across the
        // repeats of one source frame.
        let asset = AssetId::from("screen");
        let media = CountingMedia {
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let mut source = ExportFrameSource::new(&media);
        let mut keys = Vec::new();
        for index in 0..6_u64 {
            let time = index as f64 / 60.0;
            let report = source.prime(&scene_at(&asset, time));
            assert_eq!(report.missing, 0);
            keys.push(source.frame_key(&asset, time).expect("primed key"));
            assert!(
                source.frame(&asset, time).is_some(),
                "frame available at {time}"
            );
        }
        assert_eq!(
            media.calls.load(Ordering::SeqCst),
            3,
            "one media call per distinct source frame"
        );
        assert_eq!(keys[0], keys[1], "first source frame keeps one identity");
        assert_eq!(keys[2], keys[3], "second source frame keeps one identity");
        assert_eq!(keys[4], keys[5], "third source frame keeps one identity");
        assert_ne!(keys[0], keys[2]);
        assert_ne!(keys[2], keys[4]);
    }
}
