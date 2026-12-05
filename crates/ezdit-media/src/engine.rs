//! The FFmpeg-backed media engine: registry, decoder workers, cache and derived media.

use crate::audio as audio_decode;
use crate::cache::{CachedFrame, FrameCache};
use crate::decode::{DecodeWorker, DecodedFrame, SeekMode};
use crate::filmstrip_math;
use crate::frame_math::{clamp_time, frame_covers};
use crate::{
    AssetMetadata, AssetMetadata as Metadata, AudioBuffer, AudioDecodeOptions, Filmstrip,
    FilmstripOptions, FrameLease, FramePixels, MediaEngineOptions, MediaError, MediaKind,
    MediaProvider, Waveform, WaveformOptions, filmstrip, fingerprint, image_source, probe,
};
use ezdit_core::AssetId;
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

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
/// The preview asks for the frame at the playhead and keeps drawing immediately; the pump decodes
/// that frame plus a short look-ahead window on its own thread. While a decode is running further
/// requests overwrite the slot, so a fast playhead never queues a backlog of exact seeks.
struct PreviewPump {
    target: Mutex<Option<f64>>,
    wake: Condvar,
    stopped: AtomicBool,
}

impl PreviewPump {
    fn spawn(
        asset: AssetId,
        worker: Arc<DecodeWorker>,
        cache: Arc<Mutex<FrameCache>>,
        fps: f64,
        look_ahead: usize,
    ) -> Arc<Self> {
        let pump = Arc::new(Self {
            target: Mutex::new(None),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
        });
        let shared = Arc::clone(&pump);
        let thread_asset = asset.clone();
        let spawned = thread::Builder::new()
            .name(format!("ezdit-preview-{}", asset.as_str()))
            .spawn(move || {
                let frame_step = 1.0 / fps.max(1.0);
                while let Some(start) = shared.wait_for_request() {
                    // Decode the playhead and a short look-ahead window one frame at a time, so a
                    // newer playhead can cut the window short instead of waiting for a whole
                    // batch to finish. Frames already in the cache are skipped.
                    let mut time = start;
                    let mut steps = 0_usize;
                    loop {
                        if shared.stopped.load(Ordering::Relaxed) {
                            return;
                        }
                        if cache.lock().find(&thread_asset, time).is_some() {
                            // This instant is already cached; move one source frame ahead.
                            time += frame_step;
                        } else {
                            let decoded = match worker.preview_frames(time) {
                                Ok(frames) => frames,
                                Err(error) => {
                                    tracing::debug!(
                                        asset = %thread_asset.as_str(),
                                        error = %error,
                                        "preview frame decode failed"
                                    );
                                    break;
                                }
                            };
                            let mut next = time;
                            for frame in decoded {
                                next = frame.timestamp + frame.duration.max(frame_step);
                                insert_preview_frame(&cache, &thread_asset, frame);
                            }
                            // Always make progress, even for a zero-duration frame.
                            time = if next > time { next } else { time + frame_step };
                        }
                        steps += 1;
                        if steps > look_ahead {
                            break;
                        }
                        if let Some(next) = shared.take_pending() {
                            // The playhead moved; drop the rest of this window and serve the new
                            // target. What we already decoded stays cached.
                            time = next;
                            steps = 0;
                        }
                    }
                }
            });
        if let Err(error) = spawned {
            pump.stopped.store(true, Ordering::Relaxed);
            tracing::debug!(error = %error, "could not start the preview playback pump");
        }
        pump
    }

    fn request(&self, time: f64) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        *self.target.lock() = Some(time);
        self.wake.notify_one();
    }

    fn wait_for_request(&self) -> Option<f64> {
        let mut target = self.target.lock();
        while target.is_none() && !self.stopped.load(Ordering::Relaxed) {
            self.wake.wait(&mut target);
        }
        if self.stopped.load(Ordering::Relaxed) {
            return None;
        }
        target.take()
    }

    /// Takes a playhead request that arrived while the pump was decoding ahead.
    fn take_pending(&self) -> Option<f64> {
        self.target.lock().take()
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }
}

/// Caches a decoded playback frame for the preview.
///
/// Playback decodes straight to RGBA, so the common case is a move with no conversion. A frame
/// that still arrives as YUV is converted here, on the pump thread, never on the UI thread.
fn insert_preview_frame(cache: &Mutex<FrameCache>, asset: &AssetId, decoded: DecodedFrame) {
    let pixels = match decoded.pixels {
        FramePixels::Rgba8 { .. } => decoded.pixels,
        other => other.to_rgba8(&decoded.color),
    };
    let frame = CachedFrame::new(
        asset.clone(),
        decoded.timestamp,
        decoded.duration,
        decoded.width,
        decoded.height,
        false,
        pixels,
        decoded.color,
    );
    if cache.lock().insert(frame).is_none() {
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
    pub fn clear_cache(&self) {
        self.cache.lock().clear();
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
        let cached = self.cache.lock().find(asset, target);
        if let Some(frame) = cached {
            if matches!(frame.pixels.as_ref(), FramePixels::Rgba8 { .. }) {
                return Ok(Some(self.lease_of(frame, target)));
            }
            // A decoding path outside preview cached YUV planes. Convert once and keep the RGBA
            // copy in the cache so subsequent preview frames never pay for it on the UI thread.
            let pixels = frame.pixels.to_rgba8(&frame.color);
            let replacement = CachedFrame::new(
                asset.clone(),
                frame.timestamp,
                frame.duration,
                frame.width,
                frame.height,
                false,
                pixels,
                frame.color,
            );
            if let Some(converted) = self.cache.lock().insert(replacement) {
                return Ok(Some(self.lease_of(converted, target)));
            }
        }

        let pump = self.preview_pump(asset, &entry)?;
        pump.request(target);
        let fallback = self.cache.lock().at_or_before(asset, target);
        Ok(fallback.map(|frame| self.lease_of(frame, target)))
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
        let pump = PreviewPump::spawn(
            asset.clone(),
            worker,
            Arc::clone(&self.cache),
            entry.metadata.fps.unwrap_or(30.0),
            self.options.look_ahead_frames,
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
