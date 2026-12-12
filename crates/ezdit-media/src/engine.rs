//! The FFmpeg-backed media engine: registry, decoder workers, cache and derived media.

use crate::audio as audio_decode;
use crate::cache::{CachedFrame, FrameCache};
use crate::decode::{DecodeWorker, DecodedFrame, MAX_SEQUENTIAL_GAP, SeekMode};
use crate::filmstrip_math;
use crate::frame_math::{clamp_time, frame_covers, preview_lead_secs, protected_window};
use crate::{
    AssetMetadata, AssetMetadata as Metadata, AudioBuffer, AudioDecodeOptions, Filmstrip,
    FilmstripOptions, FrameLease, MediaEngineOptions, MediaError, MediaKind, MediaProvider,
    Waveform, WaveformOptions, filmstrip, fingerprint, image_source, probe,
};
use ezdit_core::AssetId;
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static IMPORT_COUNTER: AtomicU64 = AtomicU64::new(1);

struct AssetEntry {
    path: PathBuf,
    metadata: AssetMetadata,
    fingerprint: String,
}

/// The FFmpeg-backed engine. Construction is cheap; decoders are opened per asset on demand.
pub struct MediaEngine {
    options: MediaEngineOptions,
    cache_dir: Option<PathBuf>,
    assets: RwLock<HashMap<AssetId, Arc<AssetEntry>>>,
    cache: Arc<Mutex<FrameCache>>,
    workers: Mutex<HashMap<AssetId, Arc<DecodeWorker>>>,
    /// Assets with a background exact-frame warm in flight, so a scrub drag cannot spawn one
    /// thread per pointer move.
    warming: Arc<Mutex<HashSet<AssetId>>>,
    /// One coalescing playback pump per asset: preview hands it the playhead and never waits.
    preview_pumps: Mutex<HashMap<AssetId, Arc<PreviewPump>>>,
}

/// Coalescing mailbox between the preview thread and one asset's playback decoder.
///
/// The preview reports the playhead on every display frame and keeps drawing immediately; the
/// pump maintains a forward **horizon** (`playhead + lead_secs`) and decodes toward it on its own
/// thread. A new playhead only raises the horizon, so decode progress is never thrown away and a
/// slightly late pump still catches up instead of restarting from a keyframe.
struct PreviewPump {
    /// Asset this pump decodes; keys its protected cache window.
    asset: AssetId,
    /// Shared frame cache, so the pump can register/clear its protected window.
    cache: Arc<Mutex<FrameCache>>,
    /// Highest requested horizon, in source seconds.
    horizon: Mutex<Option<f64>>,
    /// Last playhead reported by the preview, so a seek backwards can be told apart from a
    /// forward playback tick even when the horizon value itself does not change.
    last_playhead: Mutex<Option<f64>>,
    /// The preview found a gap ahead of the playhead (a frame the pump already passed was
    /// evicted from the shared cache): restart the decode cursor at the playhead.
    reset_cursor: AtomicBool,
    /// Latch of the last gap-seek rescue issued: `(issued_at, target)`. While a
    /// rescue is in flight (inside the throttle window and covering the new
    /// target) further gap-seeks are suppressed instead of spamming the pump
    /// with a cursor reset — and a decoder seek — on every display frame.
    gap_seek_latch: Mutex<Option<(Instant, f64)>>,
    /// A request arrived and the pump has not picked it up yet.
    pending: Mutex<bool>,
    /// Last decode failure from the pump thread, phrased for the caller.
    ///
    /// A failed batch used to vanish into a debug log while `preview_frame` kept returning
    /// `Ok(None)`, so a first frame that could never decode (damaged file, dead decoder)
    /// looked identical to one still in flight — the preview waited forever on a picture
    /// that was never coming. The pump now records the failure and `preview_frame`
    /// surfaces it once no cached frame covers the playhead; a changed playhead request
    /// clears it and retries.
    decode_error: Mutex<Option<String>>,
    wake: Condvar,
    stopped: AtomicBool,
    /// How far ahead of the playhead to decode.
    lead_secs: f64,
}

/// A backward playhead jump larger than this resets the horizon; smaller jitter keeps it.
const HORIZON_RESET_BACK: f64 = 0.75;

/// A backward playhead step larger than this is a seek, not jitter: the pump must wake and
/// re-decode from the new position even when the (lead-inflated) horizon barely moves. Playback
/// ticks only ever move the playhead forward, so any real backward step is user intent.
const SEEK_BACK_RESET: f64 = 0.1;

/// How far behind the playhead a cached frame may end before the preview asks the pump to
/// re-decode from the playhead (see [`PreviewPump::request_seek`]).
const PREVIEW_GAP_SEEK_SECS: f64 = 0.25;

/// Minimum spacing between gap-seek rescues from one pump. The preview calls
/// `preview_frame` every display frame, so an unthrottled rescue re-armed the
/// pump's cursor reset (and forced a decoder seek) ~60 times a second while a
/// gap persisted — the pump kept restarting instead of catching up, which is
/// what turned a single evicted frame into a ~500 ms freeze. A real user seek
/// does not go through this path: `request` detects the playhead jump itself
/// and wakes the pump immediately regardless of the latch.
const GAP_SEEK_THROTTLE: Duration = Duration::from_millis(250);

/// Decides whether a gap-seek rescue for `target` may be issued now.
///
/// Suppressed only while the previous rescue is still inside
/// [`GAP_SEEK_THROTTLE`] *and* its protected window covers `target` — that
/// rescue is already decoding toward a horizon past it. A target outside the
/// in-flight window (a far scrub) or an expired latch issues immediately.
fn gap_seek_allowed(
    last: Option<(Instant, f64)>,
    now: Instant,
    target: f64,
    lead_secs: f64,
) -> bool {
    let Some((issued_at, seek_target)) = last else {
        return true;
    };
    if now.duration_since(issued_at) >= GAP_SEEK_THROTTLE {
        return true;
    }
    let (window_start, window_end) = protected_window(seek_target, lead_secs);
    target < window_start || target > window_end
}

/// Decides whether the pump's decode cursor must restart at `desired`.
///
/// The cursor (`next_time`) normally sits up to a whole lead ahead of the playhead inside the
/// already-cached window, so comparing `desired` against the cursor is wrong: once the
/// cache-walk advances past `desired + HORIZON_RESET_BACK` it would snap the cursor back to
/// `desired` and walk the same cached frames forever, never decoding and never waiting — the
/// preview then shows the paused frame until the playhead climbs back to it. Resets are keyed
/// on the *playhead* (`desired`) moving, not on the cursor: a backward jump versus the previous
/// iteration's desired position, or a forward leap over the sequential-decode gap.
fn pump_should_reset(next_time: Option<f64>, last_desired: Option<f64>, desired: f64) -> bool {
    match (next_time, last_desired) {
        (None, _) => true,
        (Some(time), _) if desired > time + MAX_SEQUENTIAL_GAP => true,
        (_, Some(previous)) => desired < previous - SEEK_BACK_RESET,
        _ => false,
    }
}

/// Raises a forward decode horizon without moving it backwards for normal playback ticks.
///
/// A real backwards scrub (more than [`HORIZON_RESET_BACK`] behind) lowers it so the decoder
/// follows the new playhead.
fn raised_horizon(current: Option<f64>, playhead: f64, lead_secs: f64) -> f64 {
    let requested = playhead + lead_secs;
    match current {
        Some(existing) if requested < existing - HORIZON_RESET_BACK => requested,
        Some(existing) => existing.max(requested),
        None => requested,
    }
}

impl PreviewPump {
    fn spawn(
        asset: AssetId,
        worker: Arc<DecodeWorker>,
        cache: Arc<Mutex<FrameCache>>,
        fps: f64,
        look_ahead: usize,
    ) -> Arc<Self> {
        let frame_step = 1.0 / fps.max(1.0);
        // Cap the lead in seconds: at a 10 fps webcam's step, 48 frames is
        // 4.7 s of lookahead whose bytes starved the shared cache (and whose
        // frames aged out before the playhead reached them).
        let lead_secs = preview_lead_secs(fps, look_ahead);
        let pump = Arc::new(Self {
            asset: asset.clone(),
            cache: Arc::clone(&cache),
            horizon: Mutex::new(None),
            last_playhead: Mutex::new(None),
            reset_cursor: AtomicBool::new(false),
            gap_seek_latch: Mutex::new(None),
            pending: Mutex::new(false),
            decode_error: Mutex::new(None),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
            lead_secs,
        });
        let shared = Arc::clone(&pump);
        let thread_asset = asset.clone();
        let spawned = thread::Builder::new()
            .name(format!("ezdit-preview-{}", asset.as_str()))
            .spawn(move || {
                let mut next_time: Option<f64> = None;
                let mut last_desired: Option<f64> = None;
                while let Some(first) = shared.wait_for_request() {
                    let mut horizon = first;
                    loop {
                        if shared.stopped.load(Ordering::Relaxed) {
                            return;
                        }
                        // The shared horizon is the authority: a seek backwards lowers it while
                        // we decode, and max-ing with a stale local copy would keep decoding
                        // toward the pre-seek horizon forever.
                        let current = shared.current_horizon();
                        if current.is_finite() {
                            horizon = current;
                        }
                        let desired = (horizon - shared.lead_secs).max(0.0);
                        // Reset only when the playhead itself jumps (seek back / far forward);
                        // the cache-walk legitimately runs ahead of `desired` by up to a lead.
                        // A gap-triggered seek (evicted frame behind the cursor) forces it too.
                        if shared.reset_cursor.swap(false, Ordering::Relaxed)
                            || pump_should_reset(next_time, last_desired, desired)
                        {
                            next_time = Some(desired);
                        }
                        last_desired = Some(desired);
                        let mut time = next_time.unwrap_or(desired);
                        if time >= horizon {
                            break;
                        }
                        if cache.lock().find(&thread_asset, time).is_some() {
                            // Already cached; move one source frame ahead without decoding.
                            time += frame_step;
                            next_time = Some(time);
                            continue;
                        }
                        let min_keep_time = (desired - frame_step * 2.0).max(0.0);
                        let decoded = match worker.preview_batch(time, horizon, min_keep_time, 8) {
                            Ok(frames) => frames,
                            Err(error) => {
                                tracing::debug!(
                                    asset = %thread_asset.as_str(),
                                    error = %error,
                                    "preview frame decode failed"
                                );
                                // Record the failure so `preview_frame` can surface it
                                // instead of reporting "still pending" forever. Cleared
                                // when a changed playhead request retries the decode.
                                *shared.decode_error.lock() = Some(error.to_string());
                                break;
                            }
                        };
                        if decoded.is_empty() {
                            break;
                        }
                        let mut next = time;
                        if let Some(last) = decoded.last() {
                            next = last.timestamp + last.duration.max(frame_step);
                        }
                        {
                            let mut guard = cache.lock();
                            // Insert newest first: under cache pressure (another asset's pump
                            // churning the shared cache) the batch's early frames — the ones
                            // nearest the playhead — must not be the first evicted by their
                            // own batch-mates.
                            for frame in decoded.into_iter().rev() {
                                insert_preview_frame_locked(&mut guard, &thread_asset, frame);
                            }
                            let _ = guard.find(&thread_asset, desired);
                        }
                        // Always make progress, even for a zero-duration frame.
                        next_time = Some(if next > time { next } else { time + frame_step });
                    }
                }
            });
        if let Err(error) = spawned {
            pump.stopped.store(true, Ordering::Relaxed);
            tracing::debug!(error = %error, "could not start the preview playback pump");
        }
        pump
    }

    fn request(&self, playhead: f64) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        // A backward step is a seek: lower the horizon straight to the new playhead and wake
        // the pump even if `raised_horizon` would have kept the old (lead-inflated) value —
        // otherwise a seek back smaller than the lead never wakes the pump at all and the
        // preview keeps showing the paused frame.
        let mut last = self.last_playhead.lock();
        let seeked_back = last.is_some_and(|previous| playhead < previous - SEEK_BACK_RESET);
        *last = Some(playhead);
        drop(last);
        let mut current = self.horizon.lock();
        let next = if seeked_back {
            playhead + self.lead_secs
        } else {
            raised_horizon(*current, playhead, self.lead_secs)
        };
        let changed = seeked_back || current.is_none_or(|prev| (next - prev).abs() > 1e-6);
        *current = Some(next);
        drop(current);
        if changed {
            // A moved playhead is a fresh request: forget the last decode failure so the
            // pump retries instead of the preview staying pinned to a stale error.
            *self.decode_error.lock() = None;
        }
        // Keep the cache informed on every tick (covering pause, where the
        // playhead repeats): the window slides with the playhead, so frames
        // the pump is about to decode are protected before the next insert.
        self.register_protected(playhead);
        if changed {
            *self.pending.lock() = true;
            self.wake.notify_one();
        }
    }

    /// The last decode failure recorded by the pump thread, when one is latched.
    fn decode_error(&self) -> Option<String> {
        self.decode_error.lock().clone()
    }

    /// Registers this pump's protected cache window for `playhead`.
    fn register_protected(&self, playhead: f64) {
        let (start, end) = protected_window(playhead, self.lead_secs);
        self.cache.lock().set_protected(&self.asset, start, end);
    }

    /// Restarts decoding at `playhead`: used when the cached frame at the playhead is missing
    /// even though the pump already decoded past it (the shared cache evicted it under pressure
    /// from another asset's pump). Without this the cursor never revisits the gap and the layer
    /// freezes on the last surviving frame.
    ///
    /// Throttled to at most one rescue per [`GAP_SEEK_THROTTLE`] per pump while
    /// an earlier rescue's window still covers `playhead`: the preview calls
    /// this on every stale display frame, and an unthrottled reset forced a
    /// fresh decoder seek each time, so the pump never caught up (seek storm).
    /// Returns `true` when the rescue was actually issued.
    fn request_seek(&self, playhead: f64) -> bool {
        if self.stopped.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        {
            let mut latch = self.gap_seek_latch.lock();
            if !gap_seek_allowed(*latch, now, playhead, self.lead_secs) {
                return false;
            }
            *latch = Some((now, playhead));
        }
        *self.last_playhead.lock() = Some(playhead);
        *self.horizon.lock() = Some(playhead + self.lead_secs);
        // An explicit rescue is a retry: clear any recorded failure so this attempt is
        // judged on its own outcome.
        *self.decode_error.lock() = None;
        self.register_protected(playhead);
        self.reset_cursor.store(true, Ordering::Relaxed);
        *self.pending.lock() = true;
        self.wake.notify_one();
        true
    }

    fn current_horizon(&self) -> f64 {
        (*self.horizon.lock()).unwrap_or(f64::NEG_INFINITY)
    }

    /// The last playhead this pump was asked to serve, when it has one.
    fn last_playhead(&self) -> Option<f64> {
        *self.last_playhead.lock()
    }

    fn wait_for_request(&self) -> Option<f64> {
        let mut pending = self.pending.lock();
        while !*pending && !self.stopped.load(Ordering::Relaxed) {
            self.wake.wait(&mut pending);
        }
        if self.stopped.load(Ordering::Relaxed) {
            return None;
        }
        *pending = false;
        drop(pending);
        Some(self.current_horizon())
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        // Teardown: surrender the protected window so a dead pump's frames are
        // evictable immediately instead of lingering as untouchable.
        self.cache.lock().clear_protected(&self.asset);
        self.wake.notify_all();
    }
}

/// Caches a decoded playback frame for the preview.
///
/// Playback keeps NV12 planes all the way to `ezdit-render`, which samples them directly and
/// converts BT.709 YUV→RGB on the GPU. No CPU colour conversion runs on either thread.
fn insert_preview_frame_locked(cache: &mut FrameCache, asset: &AssetId, decoded: DecodedFrame) {
    let frame = CachedFrame::new(
        asset.clone(),
        decoded.timestamp,
        decoded.duration,
        decoded.width,
        decoded.height,
        false,
        decoded.pixels,
        decoded.color,
    );
    if cache.insert(frame).is_none() {
        tracing::debug!(
            asset = %asset.as_str(),
            "a preview frame was too large for the media cache"
        );
    }
}

impl MediaEngine {
    /// Creates an engine with cache options.
    #[must_use]
    pub fn new(options: MediaEngineOptions) -> Self {
        Self {
            cache: Arc::new(Mutex::new(FrameCache::new(&options))),
            options,
            cache_dir: None,
            assets: RwLock::new(HashMap::new()),
            workers: Mutex::new(HashMap::new()),
            warming: Arc::new(Mutex::new(HashSet::new())),
            preview_pumps: Mutex::new(HashMap::new()),
        }
    }

    /// Sets where regenerable caches (filmstrips, peaks) are written.
    pub fn set_cache_dir(&mut self, path: Option<PathBuf>) {
        self.cache_dir = path;
    }

    /// Returns the configured options.
    #[must_use]
    pub fn options(&self) -> &MediaEngineOptions {
        &self.options
    }

    /// Returns the current cache directory.
    #[must_use]
    pub fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    /// Probes a file, registers it and returns its id and metadata.
    pub fn import(&self, path: impl AsRef<Path>) -> Result<(AssetId, AssetMetadata), MediaError> {
        let path = path.as_ref();
        let metadata = probe::probe_file(path)?;
        let id = AssetId::from(self.next_asset_id(path));
        self.register(id.clone(), path, metadata.clone())?;
        Ok((id, metadata))
    }

    /// Registers an already-probed file under a caller-chosen id.
    pub fn register(
        &self,
        id: AssetId,
        path: impl Into<PathBuf>,
        metadata: AssetMetadata,
    ) -> Result<(), MediaError> {
        let path = path.into();
        let value = fingerprint::fingerprint_key(&path);
        self.assets.write().insert(
            id,
            Arc::new(AssetEntry {
                path,
                metadata,
                fingerprint: value,
            }),
        );
        Ok(())
    }

    /// Returns an asset's metadata.
    #[must_use]
    pub fn asset_metadata(&self, asset: &AssetId) -> Option<AssetMetadata> {
        self.entry(asset).ok().map(|entry| entry.metadata.clone())
    }

    /// Returns the asset's source path.
    #[must_use]
    pub fn asset_path(&self, asset: &AssetId) -> Option<PathBuf> {
        self.entry(asset).ok().map(|entry| entry.path.clone())
    }

    /// Ids of every currently registered asset, sorted for determinism.
    ///
    /// Project switching diffs this list against the new project's active
    /// assets so stale decoders and pump threads can be released with
    /// [`MediaEngine::remove_asset`] instead of leaking across projects.
    #[must_use]
    pub fn registered_asset_ids(&self) -> Vec<AssetId> {
        let mut ids: Vec<AssetId> = self.assets.read().keys().cloned().collect();
        ids.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        ids
    }

    /// Forgets an asset and drops its decoders and cached frames.
    pub fn remove_asset(&self, asset: &AssetId) {
        self.assets.write().remove(asset);
        self.warming.lock().remove(asset);
        if let Some(pump) = self.preview_pumps.lock().remove(asset) {
            pump.stop();
        }
        if let Some(worker) = self.workers.lock().remove(asset) {
            drop(worker);
        }
        self.cache.lock().clear_asset(asset);
    }

    /// Returns `(cached frames, cached bytes)`.
    #[must_use]
    pub fn frame_stats(&self) -> (usize, usize) {
        let cache = self.cache.lock();
        (cache.len(), cache.bytes())
    }

    /// Drops every cached frame. Decoders stay open and refill the cache on demand.
    ///
    /// The cache lock is released before trimming the allocator, so
    /// `malloc_trim` never runs under a lock other threads may need.
    pub fn clear_cache(&self) {
        self.cache.lock().clear();
        crate::trim_allocator();
    }

    /// Idle trim: releases every cached frame except the one each preview pump
    /// is currently displaying (and stills), returning the bytes freed.
    ///
    /// Called by the editor after >20 s paused with no scrub/play/edit: a pump
    /// holds up to `lead_secs` of lookahead per asset, which is pure waste
    /// while paused. Playback and scrub refill transparently — the pump
    /// re-decodes from the playhead on the next request.
    pub fn trim_idle_cache(&self) -> usize {
        let pumps: Vec<Arc<PreviewPump>> = self.preview_pumps.lock().values().cloned().collect();
        let keep: Vec<(AssetId, f64)> = pumps
            .iter()
            .filter_map(|pump| pump.last_playhead().map(|time| (pump.asset.clone(), time)))
            .collect();
        let freed = self.cache.lock().trim_idle(&keep);
        // Hand the freed pages back to the OS (Linux/glibc) instead of
        // letting RSS sit at the high-water mark while paused.
        crate::trim_allocator();
        freed
    }

    /// Exact frame with a lease the caller releases when done drawing or uploading.
    pub fn get_frame(&self, asset: &AssetId, source_time: f64) -> Result<FrameLease, MediaError> {
        self.frame_lease(asset, source_time)
    }

    /// Exact frame, same contract as [`MediaProvider::frame_lease`].
    pub fn get_frame_lease(
        &self,
        asset: &AssetId,
        source_time: f64,
    ) -> Result<FrameLease, MediaError> {
        self.frame_lease(asset, source_time)
    }

    /// Keyframe-first scrub seek. Ask again to pick up the warmed exact frame.
    pub fn scrub_frame(&self, asset: &AssetId, source_time: f64) -> Result<FrameLease, MediaError> {
        let entry = self.entry(asset)?;
        if entry.metadata.kind == MediaKind::Image {
            return self.image_lease(asset, &entry);
        }
        if !entry.metadata.has_video {
            return Err(MediaError::NoVideo {
                name: display_name(&entry),
            });
        }
        let target = clamp_time(source_time, entry.metadata.duration);
        if let Some(frame) = self.cache.lock().find(asset, target) {
            return Ok(self.lease_of(frame, target));
        }

        let worker = self.worker(asset, &entry)?;
        let decoded = worker.frame(target, SeekMode::Keyframe)?;
        let cached = self.store(asset, decoded)?;
        let lease = self.lease_of(Arc::clone(&cached), target);
        if !lease.exact {
            self.warm_exact(asset.clone(), target, worker);
        }
        Ok(lease)
    }

    /// Frame for the preview, never blocking the calling thread.
    ///
    /// Returns the cached frame covering `source_time` when one exists. Otherwise it schedules a
    /// background decode (coalesced with any in-flight request) and returns the newest cached
    /// frame at or before the playhead, or `None` before the first frame is ready. Preview always
    /// keeps the last good picture instead of waiting on FFmpeg.
    pub fn preview_frame(
        &self,
        asset: &AssetId,
        source_time: f64,
    ) -> Result<Option<FrameLease>, MediaError> {
        let entry = self.entry(asset)?;
        if entry.metadata.kind == MediaKind::Image {
            return self.image_lease(asset, &entry).map(Some);
        }
        if !entry.metadata.has_video {
            return Err(MediaError::NoVideo {
                name: display_name(&entry),
            });
        }
        let target = clamp_time(source_time, entry.metadata.duration);
        let pump = self.preview_pump(asset, &entry)?;
        pump.request(target);
        let cached = self.cache.lock().find_or_at_or_before(asset, target);
        match cached.as_ref() {
            Some((frame, exact))
                if !exact
                    && target - (frame.timestamp + frame.duration) > PREVIEW_GAP_SEEK_SECS =>
            {
                // The frame covering the playhead is gone (evicted after the pump passed it):
                // send the pump back to decode it instead of freezing on this stale frame.
                pump.request_seek(target);
            }
            None if target > 0.0 => {
                // Nothing at or before the playhead is cached (e.g. every frame there was
                // evicted): re-seek the pump instead of leaving it asleep on a stale horizon.
                pump.request_seek(target);
            }
            _ => {}
        }
        if cached.is_none()
            && let Some(message) = pump.decode_error()
        {
            // The pump tried to decode this playhead and failed, and there is no cached
            // picture to fall back on: surface the failure instead of reporting a perpetual
            // `Ok(None)` that the preview reads as "first frame still in flight".
            return Err(MediaError::Decode {
                time: target,
                message,
            });
        }
        Ok(cached.map(|(frame, _exact)| self.lease_of(frame, target)))
    }

    fn preview_pump(
        &self,
        asset: &AssetId,
        entry: &AssetEntry,
    ) -> Result<Arc<PreviewPump>, MediaError> {
        let mut pumps = self.preview_pumps.lock();
        if let Some(pump) = pumps.get(asset) {
            return Ok(Arc::clone(pump));
        }
        let worker = self.worker(asset, entry)?;
        // Never decode further ahead than the cache can hold alongside the playhead frame;
        // otherwise the pump immediately evicts the playhead it just decoded (livelock under
        // small `max_frame_entries`).
        let look_ahead_frames = self
            .options
            .look_ahead_frames
            .min(self.options.max_frame_entries.saturating_sub(1).max(1));
        let pump = PreviewPump::spawn(
            asset.clone(),
            worker,
            Arc::clone(&self.cache),
            entry.metadata.fps.unwrap_or(30.0),
            look_ahead_frames,
        );
        pumps.insert(asset.clone(), Arc::clone(&pump));
        Ok(pump)
    }

    /// Warms the exact frame in the background. At most one warm runs per asset; while it is in
    /// flight further scrub requests reuse the keyframe result instead of queueing more decodes.
    fn warm_exact(&self, asset: AssetId, target: f64, worker: Arc<DecodeWorker>) {
        if !self.warming.lock().insert(asset.clone()) {
            return;
        }
        let cache = Arc::clone(&self.cache);
        let warming = Arc::clone(&self.warming);
        let scheduled = asset.clone();
        let spawned = thread::Builder::new()
            .name("ezdit-warm-frame".to_owned())
            .spawn(move || {
                if let Ok(decoded) = worker.frame(target, SeekMode::Exact) {
                    let frame = CachedFrame::new(
                        asset.clone(),
                        decoded.timestamp,
                        decoded.duration,
                        decoded.width,
                        decoded.height,
                        false,
                        decoded.pixels,
                        decoded.color,
                    );
                    if cache.lock().insert(frame).is_none() {
                        tracing::debug!(
                            asset = %asset.as_str(),
                            "the warmed frame was too large for the media cache"
                        );
                    }
                }
                warming.lock().remove(&asset);
            });
        if let Err(error) = spawned {
            self.warming.lock().remove(&scheduled);
            tracing::debug!(error = %error, "could not start the frame warming thread");
        }
    }

    fn image_lease(&self, asset: &AssetId, entry: &AssetEntry) -> Result<FrameLease, MediaError> {
        if let Some(frame) = self.cache.lock().find(asset, 0.0) {
            return Ok(self.lease_of(frame, 0.0));
        }
        let pixels = image_source::decode_rgba(&entry.path)?;
        let (width, height) = pixels.size();
        let frame = CachedFrame::new(
            asset.clone(),
            0.0,
            0.0,
            width,
            height,
            true,
            pixels,
            crate::ColorInfo::default(),
        );
        let cached = self
            .cache
            .lock()
            .insert(frame)
            .ok_or_else(|| MediaError::Decode {
                time: 0.0,
                message: format!(
                    "\"{}\" is too large to cache as a preview frame.",
                    display_name(entry)
                ),
            })?;
        Ok(self.lease_of(cached, 0.0))
    }

    fn store(
        &self,
        asset: &AssetId,
        decoded: crate::decode::DecodedFrame,
    ) -> Result<Arc<CachedFrame>, MediaError> {
        let time = decoded.timestamp;
        let frame = CachedFrame::new(
            asset.clone(),
            time,
            decoded.duration,
            decoded.width,
            decoded.height,
            false,
            decoded.pixels,
            decoded.color,
        );
        self.cache
            .lock()
            .insert(frame)
            .ok_or_else(|| MediaError::Decode {
                time,
                message: "This frame is too large for the preview cache.".to_owned(),
            })
    }

    fn lease_of(&self, frame: Arc<CachedFrame>, requested: f64) -> FrameLease {
        let span = crate::frame_math::FrameSpan {
            timestamp: frame.timestamp,
            duration: frame.duration,
        };
        FrameLease {
            asset_id: frame.asset_id.clone(),
            timestamp: frame.timestamp,
            duration: frame.duration,
            exact: frame.still || frame_covers(span, requested),
            pixels: Arc::clone(&frame.pixels),
            color: frame.color,
        }
    }

    fn entry(&self, asset: &AssetId) -> Result<Arc<AssetEntry>, MediaError> {
        self.assets
            .read()
            .get(asset)
            .cloned()
            .ok_or(MediaError::NotFound)
    }

    fn worker(&self, asset: &AssetId, entry: &AssetEntry) -> Result<Arc<DecodeWorker>, MediaError> {
        let mut workers = self.workers.lock();
        if let Some(worker) = workers.get(asset) {
            return Ok(Arc::clone(worker));
        }
        let worker = Arc::new(DecodeWorker::spawn(
            entry.path.clone(),
            entry.metadata.duration,
            entry.metadata.fps.unwrap_or(30.0),
            entry.metadata.width,
            entry.metadata.height,
        )?);
        workers.insert(asset.clone(), Arc::clone(&worker));
        Ok(worker)
    }

    fn next_asset_id(&self, path: &Path) -> String {
        let counter = IMPORT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_millis())
            .unwrap_or(0);
        let name = path
            .file_stem()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "media".to_owned());
        let name: String = name
            .chars()
            .map(|value| {
                if value.is_ascii_alphanumeric() {
                    value
                } else {
                    '-'
                }
            })
            .collect();
        format!("asset-{name}-{stamp}-{counter}")
    }
}

fn display_name(entry: &AssetEntry) -> String {
    entry
        .path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "This file".to_owned())
}

impl MediaProvider for MediaEngine {
    fn probe(&self, path: &Path) -> Result<Metadata, MediaError> {
        probe::probe_file(path)
    }

    fn frame_lease(&self, asset: &AssetId, source_time: f64) -> Result<FrameLease, MediaError> {
        let entry = self.entry(asset)?;
        if entry.metadata.kind == MediaKind::Image {
            return self.image_lease(asset, &entry);
        }
        if !entry.metadata.has_video {
            return Err(MediaError::NoVideo {
                name: display_name(&entry),
            });
        }
        let target = clamp_time(source_time, entry.metadata.duration);
        if let Some(frame) = self.cache.lock().find(asset, target) {
            return Ok(self.lease_of(frame, target));
        }
        let worker = self.worker(asset, &entry)?;
        let decoded = worker.frame(target, SeekMode::Exact)?;
        let cached = self.store(asset, decoded)?;
        Ok(self.lease_of(cached, target))
    }

    fn prefetch(&self, asset: &AssetId, from: f64, frames: usize) -> Result<(), MediaError> {
        let entry = self.entry(asset)?;
        if !entry.metadata.has_video || entry.metadata.kind == MediaKind::Image {
            return Ok(());
        }
        let worker = self.worker(asset, &entry)?;
        let decoded = worker.prefetch(from.max(0.0), frames)?;
        let mut cache = self.cache.lock();
        let mut skipped = 0_usize;
        for frame in decoded {
            let frame = CachedFrame::new(
                asset.clone(),
                frame.timestamp,
                frame.duration,
                frame.width,
                frame.height,
                false,
                frame.pixels,
                frame.color,
            );
            if cache.insert(frame).is_none() {
                skipped += 1;
            }
        }
        if skipped > 0 {
            tracing::debug!(
                asset = %asset.as_str(),
                skipped,
                "some prefetched frames were too large for the media cache"
            );
        }
        Ok(())
    }

    fn filmstrip(
        &self,
        asset: &AssetId,
        options: &FilmstripOptions,
    ) -> Result<Filmstrip, MediaError> {
        let entry = self.entry(asset)?;
        if entry.metadata.kind == MediaKind::Audio || !entry.metadata.has_video {
            return Err(MediaError::NoVideo {
                name: display_name(&entry),
            });
        }
        let width = options.width.max(16);
        let interval = if options.interval > 0.0 {
            options.interval
        } else {
            filmstrip_math::DEFAULT_FILMSTRIP_INTERVAL
        };
        filmstrip::build(
            &entry.path,
            &entry.metadata,
            width,
            options.height,
            interval,
            self.cache_dir.as_deref(),
            &entry.fingerprint,
        )
    }

    fn waveform(&self, asset: &AssetId, options: &WaveformOptions) -> Result<Waveform, MediaError> {
        let entry = self.entry(asset)?;
        if !entry.metadata.has_audio {
            return Err(MediaError::NoAudio {
                name: display_name(&entry),
            });
        }
        audio_decode::waveform(&entry.path, options, entry.metadata.duration)
    }

    fn decode_audio(
        &self,
        asset: &AssetId,
        options: &AudioDecodeOptions,
    ) -> Result<AudioBuffer, MediaError> {
        let entry = self.entry(asset)?;
        if !entry.metadata.has_audio {
            return Err(MediaError::NoAudio {
                name: display_name(&entry),
            });
        }
        audio_decode::decode_audio(&entry.path, options, entry.metadata.duration)
    }
}

impl Drop for MediaEngine {
    fn drop(&mut self) {
        // Pumps hold an `Arc` to themselves while waiting, so stop them explicitly or their
        // threads would outlive the engine.
        for (_, pump) in self.preview_pumps.get_mut().drain() {
            pump.stop();
        }
    }
}

impl std::fmt::Debug for MediaEngine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MediaEngine")
            .field("options", &self.options)
            .field("cache_dir", &self.cache_dir)
            .field("assets", &self.assets.read().len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FramePixels;
    use std::time::{Duration, Instant};

    #[test]
    fn horizon_rises_with_playback_and_resets_on_a_scrub() {
        let lead = 0.133;
        let first = raised_horizon(None, 1.0, lead);
        assert!((first - 1.133).abs() < 1e-9);
        let second = raised_horizon(Some(first), 1.02, lead);
        assert!(second > first, "a forward tick raises the horizon");
        let scrubbed = raised_horizon(Some(second), 0.0, lead);
        assert!(scrubbed < second - 0.5, "a backwards scrub resets it");
    }

    #[test]
    fn pump_reset_keys_on_playhead_jumps_not_on_the_cache_walk() {
        // Steady playback: the decode cursor runs ahead of the playhead by up to a lead, which
        // must not look like a backwards seek. (Regression: comparing `desired` against the
        // walk cursor snapped it back to the playhead forever once the walk passed
        // playhead + 0.75s, so the pump looped over cached frames and never decoded again —
        // after pause + seek-back the preview froze on the paused frame.)
        assert!(!pump_should_reset(Some(5.9), Some(5.0), 5.0,));
        assert!(!pump_should_reset(Some(5.9), Some(5.0), 5.05));
        // Seek backwards while paused: desired drops well below the previous desired.
        assert!(pump_should_reset(Some(9.7), Some(5.0), 2.0));
        // Even a small seek back resets so frames near the new playhead are re-decoded.
        assert!(pump_should_reset(Some(9.7), Some(5.0), 4.8));
        // Forward leap over the sequential gap resets; ordinary ticks do not.
        assert!(pump_should_reset(Some(2.0), Some(2.0), 5.0));
        assert!(!pump_should_reset(Some(2.0), Some(2.0), 2.016));
        // No cursor yet always resets.
        assert!(pump_should_reset(None, None, 0.0));
        assert!(pump_should_reset(None, Some(3.0), 3.0));
    }

    #[test]
    fn gap_seek_is_throttled_while_a_rescue_is_in_flight() {
        let lead = 1.15;
        let issued = Instant::now();
        // No previous rescue: always allowed.
        assert!(gap_seek_allowed(None, issued, 5.0, lead));
        let last = Some((issued, 5.0));
        // Same target a display frame later: suppressed (already in flight).
        assert!(!gap_seek_allowed(
            last,
            issued + Duration::from_millis(16),
            5.0,
            lead
        ));
        // Playhead advanced but still inside the rescue horizon: suppressed.
        assert!(!gap_seek_allowed(
            last,
            issued + Duration::from_millis(100),
            5.2,
            lead
        ));
        assert!(!gap_seek_allowed(
            last,
            issued + Duration::from_millis(249),
            5.9,
            lead
        ));
        // A far target outside the in-flight window issues immediately.
        assert!(gap_seek_allowed(
            last,
            issued + Duration::from_millis(16),
            9.0,
            lead
        ));
        assert!(gap_seek_allowed(
            last,
            issued + Duration::from_millis(16),
            3.0,
            lead
        ));
        // After the throttle window the latch expires and a rescue re-issues.
        assert!(gap_seek_allowed(
            last,
            issued + Duration::from_millis(250),
            5.0,
            lead
        ));
        assert!(gap_seek_allowed(
            last,
            issued + Duration::from_secs(2),
            5.0,
            lead
        ));
    }

    #[test]
    fn pause_then_seek_back_shows_the_frame_at_the_new_position() {
        // Regression test: play to ~0.9s, pause, seek back to 0.15s. The preview must quickly
        // serve the frame covering 0.15s, not stay frozen on the 0.9s frame until the playhead
        // climbs back to it. The tiny cache forces eviction of the early frames during the
        // forward pass, so the pump genuinely has to re-decode after the seek.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test-media/video.mp4");
        let engine = MediaEngine::new(MediaEngineOptions {
            max_frame_bytes: 16 * 1024 * 1024,
            max_frame_entries: 6,
            look_ahead_frames: 48,
        });
        let (id, _) = engine.import(&path).expect("fixture imports");

        // Play forward to the pause point, letting the pump run ahead.
        let mut t = 0.0_f64;
        while t <= 0.9 {
            let _ = engine.preview_frame(&id, t);
            thread::sleep(Duration::from_millis(10));
            t += 0.05;
        }
        // Synchronise deterministically instead of sleeping a fixed slice:
        // under parallel test load the pump thread may be starved well past
        // 200 ms, so poll with a generous deadline until a frame covering
        // the pause point actually lands.
        let paused_deadline = Instant::now() + Duration::from_secs(30);
        let paused = loop {
            match engine.preview_frame(&id, 0.9) {
                Ok(Some(lease)) if lease.timestamp > 0.7 => break lease,
                _ => {
                    assert!(
                        Instant::now() < paused_deadline,
                        "no frame decoded at the pause point within 30s"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }
        };
        assert!(paused.timestamp > 0.7, "paused at {}", paused.timestamp);

        // Seek back and keep rendering at the new playhead (paused): the exact frame there
        // must arrive promptly instead of the layer staying on the paused frame.
        let deadline = Instant::now() + Duration::from_secs(30);
        let landed = loop {
            match engine.preview_frame(&id, 0.15) {
                Ok(Some(lease)) if lease.exact && lease.timestamp < 0.3 => break lease,
                _ => {
                    assert!(
                        Instant::now() < deadline,
                        "no frame at the seek-back position within 30s (still frozen)"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }
        };
        assert!(
            landed.timestamp < paused.timestamp - 0.5,
            "seek-back frame {} must replace the paused frame {}",
            landed.timestamp,
            paused.timestamp
        );
    }

    #[test]
    fn preview_serves_the_first_frame_at_zero_and_the_last_at_duration() {
        // Regression tests for the two blank-preview instants: a paused playhead at t=0
        // (right after import, before Play) must receive the first frame, and a playhead
        // parked at exactly the source duration must hold the last frame — seeking at or
        // past EOF must clamp to the final decodable frame, never to nothing.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test-media/video.mp4");
        let engine = MediaEngine::new(MediaEngineOptions {
            max_frame_bytes: 32 * 1024 * 1024,
            max_frame_entries: 32,
            look_ahead_frames: 8,
        });
        let (id, meta) = engine.import(&path).expect("fixture imports");
        assert!(meta.duration > 0.9, "fixture duration {}", meta.duration);

        // t = 0 while paused: poll like the paused preview does until the pump lands.
        let deadline = Instant::now() + Duration::from_secs(10);
        let first = loop {
            match engine.preview_frame(&id, 0.0) {
                Ok(Some(lease)) if lease.exact && lease.timestamp < 0.05 => break lease,
                other => {
                    assert!(
                        Instant::now() < deadline,
                        "no first frame at t=0 within 10s (got {other:?})"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
            }
        };
        assert_eq!(first.timestamp, 0.0, "the frame at t=0 is the first frame");

        // t == duration (the parked end-of-playback instant): the last frame must hold.
        let deadline = Instant::now() + Duration::from_secs(10);
        let last = loop {
            match engine.preview_frame(&id, meta.duration) {
                Ok(Some(lease)) if lease.timestamp > meta.duration - 0.25 => break lease,
                other => {
                    assert!(
                        Instant::now() < deadline,
                        "no last frame at t=duration within 10s (got {other:?})"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
            }
        };
        assert!(
            last.timestamp < meta.duration,
            "last frame {} starts before the duration {}",
            last.timestamp,
            meta.duration
        );

        // The blocking exact path clamps the same way, at and past the end.
        let exact_end = engine
            .get_frame(&id, meta.duration)
            .expect("exact frame at t=duration");
        assert!(
            exact_end.timestamp > meta.duration - 0.25,
            "exact last frame at {}",
            exact_end.timestamp
        );
        let past_end = engine
            .get_frame(&id, meta.duration + 5.0)
            .expect("exact frame past the end clamps to the last frame");
        assert!(
            past_end.timestamp > meta.duration - 0.25,
            "past-the-end frame at {}",
            past_end.timestamp
        );
    }

    #[test]
    fn preview_frame_surfaces_a_decode_failure_instead_of_pending_forever() {
        // A registered asset whose file cannot be decoded must surface an error, not an
        // endless Ok(None): the paused preview treats Ok(None) as "first frame still in
        // flight" and would wait (and redraw) forever on a picture that never arrives.
        let path = std::env::temp_dir().join(format!(
            "ezdit-garbage-{}.bin",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&path, b"not media at all").expect("garbage fixture");
        let engine = MediaEngine::new(MediaEngineOptions::default());
        let id = AssetId::from("garbage-asset");
        engine
            .register(
                id.clone(),
                &path,
                AssetMetadata {
                    kind: MediaKind::Video,
                    duration: 1.0,
                    width: 160,
                    height: 90,
                    fps: Some(10.0),
                    video_codec: Some("h264".to_owned()),
                    audio_codec: None,
                    has_video: true,
                    has_audio: false,
                    rotation: 0,
                    sample_rate: None,
                    channels: None,
                    bitrate: None,
                    file_size: 16,
                    mime_type: "video/mp4".to_owned(),
                },
            )
            .expect("register garbage");

        let deadline = Instant::now() + Duration::from_secs(10);
        let surfaced = loop {
            match engine.preview_frame(&id, 0.0) {
                Err(error) => break error.to_string(),
                Ok(Some(lease)) => {
                    let _ = std::fs::remove_file(&path);
                    panic!(
                        "garbage unexpectedly decoded a frame at {}",
                        lease.timestamp
                    );
                }
                Ok(None) => {
                    assert!(
                        Instant::now() < deadline,
                        "decode failure never surfaced within 10s (stuck at Ok(None))"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
            }
        };
        let _ = std::fs::remove_file(&path);
        assert!(
            !surfaced.is_empty(),
            "the surfaced decode failure is phrased for a status line"
        );
    }

    #[test]
    fn preview_playback_decodes_nv12_ahead_of_the_playhead() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test-media/video.mp4");
        let engine = MediaEngine::new(MediaEngineOptions {
            max_frame_bytes: 32 * 1024 * 1024,
            max_frame_entries: 32,
            look_ahead_frames: 8,
        });
        let (id, _) = engine.import(&path).expect("fixture imports");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match engine.preview_frame(&id, 0.1) {
                Ok(Some(lease)) => {
                    assert!(
                        matches!(lease.pixels.as_ref(), FramePixels::Nv12 { .. }),
                        "preview keeps NV12 planes for the GPU converter"
                    );
                    break;
                }
                _ => {
                    assert!(Instant::now() < deadline, "no preview frame was decoded");
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        // Advancing the playhead raises the horizon; the pump caches frames ahead of it.
        for step in 0..20 {
            let _ = engine.preview_frame(&id, 0.1 + f64::from(step) * 0.02);
            thread::sleep(Duration::from_millis(2));
        }
        let (frames, _) = engine.frame_stats();
        assert!(frames >= 2, "the forward horizon cached {frames} frame(s)");
    }

    #[test]
    fn sequential_export_rate_requests_decode_forward_without_seeks() {
        // The export pattern: exact requests at 60 fps over a 10 fps source,
        // with a cache too small to hold the repeats. Every request must be
        // served exactly, timestamps must never go backwards, and the shared
        // decoder may seek only to position itself for the first frame —
        // repeats and forward steps decode sequentially, never re-seek.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test-media/video.mp4");
        let engine = MediaEngine::new(MediaEngineOptions {
            max_frame_bytes: 8 * 1024 * 1024,
            max_frame_entries: 2,
            look_ahead_frames: 0,
        });
        let (id, meta) = engine.import(&path).expect("fixture imports");
        assert!(meta.duration > 0.9, "fixture duration {}", meta.duration);

        let mut last_timestamp = 0.0_f64;
        for index in 0..60_u64 {
            let target = index as f64 / 60.0;
            if target >= meta.duration {
                break;
            }
            let lease = engine
                .get_frame(&id, target)
                .unwrap_or_else(|error| panic!("frame at {target}: {error}"));
            assert!(lease.exact, "request at {target} must be exact");
            assert!(
                lease.timestamp + 1e-9 >= last_timestamp,
                "timestamps go backwards at {target}: {} after {last_timestamp}",
                lease.timestamp
            );
            last_timestamp = lease.timestamp;
        }

        let entry = engine.entry(&id).expect("entry");
        let worker = engine.worker(&id, &entry).expect("worker");
        assert_eq!(
            worker.seek_count(),
            1,
            "sequential export requests seek only for the first frame"
        );
    }

    #[test]
    #[ignore = "real 1080p60 benchmark against /tmp/test_1080p60.mp4"]
    fn bench_1080p60_preview_playback() {
        let path = Path::new("/tmp/test_1080p60.mp4");
        if !path.is_file() {
            eprintln!("missing /tmp/test_1080p60.mp4");
            return;
        }
        let engine = MediaEngine::new(MediaEngineOptions::default());
        let (id, meta) = engine.import(path).expect("import 1080p60");
        eprintln!(
            "imported: {:?}x{:?} fps={:?} dur={:.2}s",
            meta.width, meta.height, meta.fps, meta.duration
        );

        let frames = 120usize;
        let dt = 1.0 / 60.0;
        let mut exact_hits = 0usize;
        let mut stale_hits = 0usize;
        let mut misses = 0usize;
        let mut call_ms = Vec::with_capacity(frames);
        let mut unique_ts = std::collections::HashSet::new();

        let start = Instant::now();
        for i in 0..frames {
            let target_wall = start + Duration::from_secs_f64(i as f64 * dt);
            let now = Instant::now();
            if target_wall > now {
                thread::sleep(target_wall - now);
            }
            let t = i as f64 * dt;
            let t0 = Instant::now();
            let res = engine.preview_frame(&id, t).expect("preview_frame");
            call_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            match res {
                Some(lease) => {
                    unique_ts.insert((lease.timestamp * 1000.0).round() as i64);
                    if lease.exact {
                        exact_hits += 1;
                    } else {
                        stale_hits += 1;
                        if stale_hits <= 10 {
                            eprintln!("  STALE frame {i} t={t:.4} got={:.4}", lease.timestamp);
                        }
                    }
                }
                None => {
                    misses += 1;
                }
            }
        }
        call_ms.sort_by(f64::total_cmp);
        let avg = call_ms.iter().sum::<f64>() / call_ms.len() as f64;
        let p95 = call_ms[(call_ms.len() as f64 * 0.95) as usize];
        let max = call_ms.last().copied().unwrap_or(0.0);
        eprintln!(
            "BENCH 1080p60 preview_frame: frames={frames} exact={exact_hits} stale={stale_hits} none={misses} unique_ts={} avg={avg:.3}ms p95={p95:.3}ms max={max:.3}ms",
            unique_ts.len()
        );
    }
}
