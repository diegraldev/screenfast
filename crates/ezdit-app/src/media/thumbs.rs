//! Asynchronous card thumbnails and the three-second hover previews.
//!
//! Every video and image card shows a decoded still as soon as one is ready. The still is
//! decoded on a background worker (never on the UI thread) and uploaded as a Rune
//! [`NativeSurface`], so drawing is one texture sample per card. Hovering a video card then
//! advances the same surface through a short `0..3 s` loop at [`PREVIEW_FPS`]; hovering an
//! audio card plays the same window through `cpal`. Leaving the card snaps the surface back to
//! the cached still and silences the snippet immediately.
//!
//! Everything here degrades quietly: an unreadable file, a missing codec or a machine without
//! an output device leaves the card on its icon (and the audio preview silent) without a panic
//! or a repeated error. Demo assets have relative paths, so headless tests never spawn a worker.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use ezdit_media::{
    AudioBuffer, AudioDecodeOptions, FramePixels, MediaEngine, MediaEngineOptions, MediaProvider,
};
use ezdit_model::{AssetId, MediaKind};
use rune::NativeSurface;
use rune::native_surface::{ByteFrame, ColorInfo, Format};

/// Length of the hover preview window, in seconds.
pub(crate) const PREVIEW_SECONDS: f64 = 3.0;
/// Animated preview frame rate.
pub(crate) const PREVIEW_FPS: f64 = 12.0;
/// Source time sampled for the always-on still.
pub(crate) const STILL_TIME: f64 = 1.0;
/// Longest edge of a card thumbnail texture; the card draws it at 72 pt.
const THUMB_MAX_WIDTH: u32 = 240;
const THUMB_MAX_HEIGHT: u32 = 136;
/// Results applied per UI tick, so a burst never stalls a frame.
const MAX_RESULTS_PER_TICK: usize = 32;
/// Static thumbnails queued at once.
const MAX_PENDING_STILLS: usize = 24;
/// Preview gain, well below the editor's own playback.
const AUDIO_GAIN: f32 = 0.5;
/// Decoded frame budget for the preview engine only; thumbnails are small.
const THUMB_FRAME_BYTES: usize = 24 * 1024 * 1024;
const THUMB_FRAME_ENTRIES: usize = 12;

/// The asset whose hover preview should be running.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreviewTarget {
    /// Previewed asset.
    pub id: AssetId,
    /// Video or audio.
    pub kind: MediaKind,
    /// Resolved file path, when the provider knew one.
    pub path: Option<PathBuf>,
}

/// One decoded thumbnail frame, already downscaled and in BGRA order for Rune.
#[derive(Clone)]
struct ThumbFrame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

/// Per-asset surface plus the cached still restored after a hover.
struct Slot {
    surface: NativeSurface,
    still: Option<Arc<ThumbFrame>>,
    requested: bool,
    ready: bool,
    failed: bool,
    /// A hover frame for this asset is being decoded.
    in_flight: bool,
}

impl Slot {
    fn new() -> Self {
        Self {
            surface: NativeSurface::new(),
            still: None,
            requested: false,
            ready: false,
            failed: false,
            in_flight: false,
        }
    }
}

/// A running video hover animation.
struct Anim {
    id: AssetId,
    path: PathBuf,
    token: u64,
    index: u64,
    next_at: f64,
}

enum Job {
    Still {
        id: AssetId,
        path: PathBuf,
        time: f64,
    },
    Frame {
        id: AssetId,
        path: PathBuf,
        time: f64,
        token: u64,
    },
}

struct FrameResult {
    id: AssetId,
    token: Option<u64>,
    frame: Option<ThumbFrame>,
}

/// The media panel's thumbnail and hover-preview cache.
pub(crate) struct ThumbnailCache {
    slots: HashMap<AssetId, Slot>,
    jobs: Option<Sender<Job>>,
    results: Option<Receiver<FrameResult>>,
    engine: Option<Arc<MediaEngine>>,
    anim: Option<Anim>,
    anim_token: u64,
    audio_token: Arc<AtomicU64>,
    audio_for: Option<AssetId>,
    target: Option<AssetId>,
    clock: f64,
    next_frame_id: u64,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            jobs: None,
            results: None,
            engine: None,
            anim: None,
            anim_token: 0,
            audio_token: Arc::new(AtomicU64::new(0)),
            audio_for: None,
            target: None,
            clock: 0.0,
            next_frame_id: 1,
        }
    }
}

impl std::fmt::Debug for ThumbnailCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ThumbnailCache")
            .field("slots", &self.slots.len())
            .field("animating", &self.anim.is_some())
            .finish()
    }
}

impl ThumbnailCache {
    /// The surface for an asset once it has a decoded frame.
    pub(crate) fn surface(&self, id: &AssetId) -> Option<&NativeSurface> {
        self.slots
            .get(id)
            .filter(|slot| slot.ready)
            .map(|slot| &slot.surface)
    }

    /// Requests stills for the assets in the visible filter without blocking.
    pub(crate) fn sync<'a>(&mut self, assets: impl Iterator<Item = &'a super::library::BinAsset>) {
        let assets: Vec<&super::library::BinAsset> = assets.collect();
        let live: HashSet<AssetId> = assets
            .iter()
            .filter(|asset| asset.kind != MediaKind::Audio)
            .map(|asset| asset.id.clone())
            .collect();
        self.slots.retain(|id, _| live.contains(id));

        let mut pending = self
            .slots
            .values()
            .filter(|slot| slot.requested && !slot.ready && !slot.failed)
            .count();
        for asset in assets {
            if asset.kind == MediaKind::Audio || asset.missing {
                continue;
            }
            let Some(path) = asset.path.clone().filter(|path| path.is_absolute()) else {
                continue;
            };
            let slot = self.slots.entry(asset.id.clone()).or_insert_with(Slot::new);
            if slot.requested || slot.failed || pending >= MAX_PENDING_STILLS {
                continue;
            }
            slot.requested = true;
            pending += 1;
            let time = if asset.kind == MediaKind::Video {
                STILL_TIME
            } else {
                0.0
            };
            let id = asset.id.clone();
            if !self.queue(Job::Still {
                id: id.clone(),
                path,
                time,
            }) && let Some(slot) = self.slots.get_mut(&id)
            {
                slot.failed = true;
            }
        }
    }

    /// Advances the cache at `clock`, switching previews to `target` when it changed.
    pub(crate) fn tick(&mut self, clock: f64, target: Option<PreviewTarget>) -> bool {
        self.clock = clock;
        let mut changed = self.drain();
        changed |= self.switch_target(target);
        changed |= self.advance(clock);
        changed
    }

    /// Restores the still and silences the snippet, e.g. when the pointer leaves the panel.
    pub(crate) fn stop(&mut self) -> bool {
        self.switch_target(None)
    }

    fn drain(&mut self) -> bool {
        let mut changed = false;
        for _ in 0..MAX_RESULTS_PER_TICK {
            let Some(results) = &self.results else {
                break;
            };
            let Ok(result) = results.try_recv() else {
                break;
            };
            let animating = self.anim.as_ref().is_some_and(|anim| anim.id == result.id);
            let anim_current = match result.token {
                None => false,
                Some(token) => self
                    .anim
                    .as_ref()
                    .is_some_and(|anim| anim.token == token && anim.id == result.id),
            };
            let Some(slot) = self.slots.get_mut(&result.id) else {
                continue;
            };
            let Some(frame) = result.frame else {
                // A corrupt file or missing codec should not hold a queue slot or an animation.
                if result.token.is_none() {
                    slot.failed = true;
                } else if anim_current {
                    slot.in_flight = false;
                    slot.failed = true;
                }
                continue;
            };
            match result.token {
                None => {
                    slot.still = Some(Arc::new(frame.clone()));
                    slot.ready = true;
                    // A hover frame may already be on the surface; keep it until the next one.
                    if !animating {
                        let frame_id = self.next_frame_id;
                        self.next_frame_id = self.next_frame_id.wrapping_add(1);
                        changed |= push(frame_id, slot, frame);
                    }
                }
                Some(_) => {
                    if !anim_current {
                        continue;
                    }
                    slot.in_flight = false;
                    let frame_id = self.next_frame_id;
                    self.next_frame_id = self.next_frame_id.wrapping_add(1);
                    changed |= push(frame_id, slot, frame);
                }
            }
        }
        changed
    }

    fn switch_target(&mut self, target: Option<PreviewTarget>) -> bool {
        let desired = target.filter(|target| {
            target.path.as_ref().is_some_and(|path| path.is_absolute())
                && matches!(target.kind, MediaKind::Video | MediaKind::Audio)
        });
        if self.target.as_ref() == desired.as_ref().map(|target| &target.id) {
            return false;
        }
        let mut changed = self.stop_current();
        self.target = None;
        let Some(target) = desired else {
            return changed;
        };
        self.target = Some(target.id.clone());
        match target.kind {
            MediaKind::Video => {
                if let Some(path) = target.path {
                    self.anim_token = self.anim_token.wrapping_add(1);
                    self.anim = Some(Anim {
                        id: target.id,
                        path,
                        token: self.anim_token,
                        index: 0,
                        next_at: self.clock,
                    });
                    changed = true;
                }
            }
            MediaKind::Audio => {
                if let Some(path) = target.path {
                    self.start_audio(&target.id, path);
                }
            }
            MediaKind::Image => {}
        }
        changed
    }

    fn stop_current(&mut self) -> bool {
        let mut changed = false;
        if self.anim.take().is_some() {
            self.anim_token = self.anim_token.wrapping_add(1);
            if let Some(id) = self.target.clone()
                && let Some(still) = self.slots.get(&id).and_then(|slot| slot.still.clone())
                && let Some(slot) = self.slots.get_mut(&id)
            {
                let frame_id = self.next_frame_id;
                self.next_frame_id = self.next_frame_id.wrapping_add(1);
                push(frame_id, slot, (*still).clone());
            }
            changed = true;
        }
        if self.audio_for.take().is_some() {
            self.audio_token.fetch_add(1, Ordering::SeqCst);
        }
        changed
    }

    fn advance(&mut self, clock: f64) -> bool {
        let (id, path, token, time) = {
            let Some(anim) = self.anim.as_mut() else {
                return false;
            };
            if clock < anim.next_at {
                return false;
            }
            let Some(slot) = self.slots.get_mut(&anim.id) else {
                return false;
            };
            if slot.in_flight || slot.failed {
                return false;
            }
            slot.in_flight = true;
            let time = (anim.index as f64 / PREVIEW_FPS) % PREVIEW_SECONDS;
            anim.index = anim.index.wrapping_add(1);
            anim.next_at = clock + 1.0 / PREVIEW_FPS;
            (anim.id.clone(), anim.path.clone(), anim.token, time)
        };
        if !self.queue(Job::Frame {
            id,
            path,
            time,
            token,
        }) && let Some(anim) = self.anim.as_ref()
            && let Some(slot) = self.slots.get_mut(&anim.id)
        {
            slot.in_flight = false;
        }
        true
    }

    fn start_audio(&mut self, id: &AssetId, path: PathBuf) {
        let token = self.audio_token.fetch_add(1, Ordering::SeqCst) + 1;
        let current = Arc::clone(&self.audio_token);
        let engine = self.engine();
        let id = id.clone();
        self.audio_for = Some(id.clone());
        let spawned = thread::Builder::new()
            .name("ezdit-media-preview-audio".to_owned())
            .spawn(move || play_snippet(&engine, &id, &path, token, current));
        if let Err(error) = spawned {
            tracing::debug!(error = %error, "could not start the audio preview thread");
        }
    }

    /// Shares the editor's main media engine instead of owning a second one
    /// (with its own cache budget and decoder workers). The app calls this
    /// once at startup; isolated uses (tests) fall back to a small lazy
    /// engine in `engine()` below.
    pub(crate) fn set_engine(&mut self, engine: Arc<MediaEngine>) {
        self.engine = Some(engine);
    }

    fn engine(&mut self) -> Arc<MediaEngine> {
        self.engine
            .get_or_insert_with(|| {
                Arc::new(MediaEngine::new(MediaEngineOptions {
                    max_frame_bytes: THUMB_FRAME_BYTES,
                    max_frame_entries: THUMB_FRAME_ENTRIES,
                    look_ahead_frames: 0,
                }))
            })
            .clone()
    }

    fn queue(&mut self, job: Job) -> bool {
        if self.jobs.is_none() {
            self.start_worker();
        }
        let Some(jobs) = &self.jobs else {
            return false;
        };
        if jobs.send(job).is_ok() {
            return true;
        }
        self.jobs = None;
        self.results = None;
        false
    }

    fn start_worker(&mut self) {
        let (job_tx, job_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let engine = self.engine();
        let spawned = thread::Builder::new()
            .name("ezdit-media-thumbnails".to_owned())
            .spawn(move || work(job_rx, result_tx, engine));
        match spawned {
            Ok(_) => {
                self.jobs = Some(job_tx);
                self.results = Some(result_rx);
            }
            Err(error) => {
                tracing::debug!(error = %error, "could not start the thumbnail worker");
            }
        }
    }
}

fn push(frame_id: u64, slot: &mut Slot, frame: ThumbFrame) -> bool {
    let bytes = ByteFrame {
        width: frame.width,
        height: frame.height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [frame.bgra, Vec::new()],
    };
    if let Err(error) = slot.surface.push_bytes(bytes, frame_id) {
        tracing::debug!(error = %error, "a media thumbnail frame was rejected");
        return false;
    }
    true
}

fn work(jobs: Receiver<Job>, results: Sender<FrameResult>, engine: Arc<MediaEngine>) {
    let mut registered: HashSet<AssetId> = HashSet::new();
    while let Ok(job) = jobs.recv() {
        match job {
            Job::Still { id, path, time } => {
                let frame = decode(&engine, &mut registered, &id, &path, time);
                let _ = results.send(FrameResult {
                    id,
                    token: None,
                    frame,
                });
            }
            Job::Frame {
                id,
                path,
                time,
                token,
            } => {
                let frame = decode(&engine, &mut registered, &id, &path, time);
                let _ = results.send(FrameResult {
                    id,
                    token: Some(token),
                    frame,
                });
            }
        }
    }
}

fn decode(
    engine: &MediaEngine,
    registered: &mut HashSet<AssetId>,
    id: &AssetId,
    path: &PathBuf,
    time: f64,
) -> Option<ThumbFrame> {
    if !registered.contains(id) {
        let metadata = match engine.probe(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::debug!(asset = %id.as_str(), error = %error, "a media thumbnail could not be probed");
                return None;
            }
        };
        if let Err(error) = engine.register(id.clone(), path, metadata) {
            tracing::debug!(asset = %id.as_str(), error = %error, "a media thumbnail could not be registered");
            return None;
        }
        registered.insert(id.clone());
    }
    let lease = match engine.get_frame(id, time) {
        Ok(lease) => lease,
        Err(error) => {
            tracing::debug!(asset = %id.as_str(), error = %error, "a media thumbnail frame could not be decoded");
            return None;
        }
    };
    let pixels = lease.pixels.to_rgba8(&lease.color);
    let FramePixels::Rgba8 {
        width,
        height,
        pixels,
    } = pixels
    else {
        return None;
    };
    let (width, height, bgra) = shrink(&pixels, width, height);
    Some(ThumbFrame {
        width,
        height,
        bgra,
    })
}

/// Fits an RGBA frame inside the card budget and converts it to BGRA.
fn shrink(rgba: &[u8], width: u32, height: u32) -> (u32, u32, Vec<u8>) {
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        return (0, 0, Vec::new());
    }
    let scale = (f64::from(THUMB_MAX_WIDTH) / f64::from(width))
        .min(f64::from(THUMB_MAX_HEIGHT) / f64::from(height))
        .min(1.0);
    let out_width = ((f64::from(width) * scale).round() as u32).max(1);
    let out_height = ((f64::from(height) * scale).round() as u32).max(1);
    let mut out = Vec::with_capacity(out_width as usize * out_height as usize * 4);
    for row in 0..out_height {
        let source_row = (u64::from(row) * u64::from(height) / u64::from(out_height)) as u32;
        for column in 0..out_width {
            let source_column =
                (u64::from(column) * u64::from(width) / u64::from(out_width)) as u32;
            let at = ((source_row * width + source_column) * 4) as usize;
            let source = &rgba[at..at + 4];
            out.extend_from_slice(&[source[2], source[1], source[0], source[3]]);
        }
    }
    (out_width, out_height, out)
}

/// Plays a short, muted-on-leave snippet of an audio asset. Runs on its own thread and treats
/// every failure as "no preview" rather than an error the user has to dismiss.
fn play_snippet(
    engine: &MediaEngine,
    id: &AssetId,
    path: &PathBuf,
    token: u64,
    current: Arc<AtomicU64>,
) {
    if current.load(Ordering::SeqCst) != token {
        return;
    }
    let metadata = match engine.probe(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            tracing::debug!(asset = %id.as_str(), error = %error, "an audio preview could not be probed");
            return;
        }
    };
    if engine.register(id.clone(), path, metadata).is_err() {
        return;
    }
    let buffer = match engine.decode_audio(
        id,
        &AudioDecodeOptions {
            start: Some(0.0),
            end: Some(PREVIEW_SECONDS),
        },
    ) {
        Ok(buffer) => buffer,
        Err(error) => {
            tracing::debug!(asset = %id.as_str(), error = %error, "an audio preview could not be decoded");
            return;
        }
    };
    if current.load(Ordering::SeqCst) != token || buffer.samples.is_empty() {
        return;
    }
    let Ok((device, supported)) = ezdit_audio::device::default_output() else {
        tracing::debug!("no audio output device; skipping the media hover preview");
        return;
    };
    let device_format = supported.sample_rate();
    let device_channels = supported.channels();
    let samples = resample(&buffer, device_format, device_channels);
    if samples.is_empty() {
        return;
    }
    let samples = Arc::new(samples);
    let mut position = 0_usize;
    let stop = Arc::clone(&current);
    let stream_token = token;
    let stream = ezdit_audio::device::open_stream(&device, supported, move |out: &mut [f32]| {
        if stop.load(Ordering::Relaxed) != stream_token {
            out.fill(0.0);
            return;
        }
        for sample in out.iter_mut() {
            *sample = samples.get(position).copied().unwrap_or(0.0);
            position += 1;
        }
    });
    let Ok(stream) = stream else {
        tracing::debug!("could not open the audio output stream for a media preview");
        return;
    };
    let deadline = Instant::now() + Duration::from_secs_f64(PREVIEW_SECONDS + 0.25);
    while Instant::now() < deadline && current.load(Ordering::SeqCst) == token {
        thread::sleep(Duration::from_millis(10));
    }
    drop(stream);
}

/// Resamples decoded PCM to the output device's rate and channel count.
fn resample(buffer: &AudioBuffer, rate: u32, channels: u16) -> Vec<f32> {
    let in_channels = usize::from(buffer.channels.max(1));
    let out_channels = usize::from(channels.max(1));
    if buffer.sample_rate == 0 || buffer.samples.is_empty() {
        return Vec::new();
    }
    let in_frames = buffer.samples.len() / in_channels;
    let ratio = f64::from(buffer.sample_rate) / f64::from(rate.max(1));
    let out_frames = ((in_frames as f64) / ratio).ceil().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_frames * out_channels);
    for frame in 0..out_frames {
        let source = ((frame as f64) * ratio) as usize;
        let source = source.min(in_frames.saturating_sub(1));
        for channel in 0..out_channels {
            let sample = if channel < in_channels {
                buffer
                    .samples
                    .get(source * in_channels + channel)
                    .copied()
                    .unwrap_or(0.0)
            } else {
                buffer
                    .samples
                    .get(source * in_channels)
                    .copied()
                    .unwrap_or(0.0)
            };
            out.push((sample * AUDIO_GAIN).clamp(-1.0, 1.0));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinking_keeps_the_aspect_ratio_and_swaps_channels() {
        let rgba = vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ];
        let (width, height, bgra) = shrink(&rgba, 2, 2);
        assert_eq!((width, height), (2, 2));
        assert_eq!(&bgra[0..4], &[30, 20, 10, 255]);
    }

    #[test]
    fn shrinking_fits_inside_the_card_budget() {
        let rgba = vec![0; 1920 * 1080 * 4];
        let (width, height, _) = shrink(&rgba, 1920, 1080);
        assert!(width <= THUMB_MAX_WIDTH);
        assert!(height <= THUMB_MAX_HEIGHT);
        assert_eq!(
            (width, height),
            (THUMB_MAX_WIDTH, THUMB_MAX_WIDTH * 1080 / 1920)
        );
    }

    #[test]
    fn resampling_matches_the_device_layout() {
        let buffer = AudioBuffer {
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.5; 48_000 * 2],
        };
        let out = resample(&buffer, 48_000, 2);
        assert_eq!(out.len(), 48_000 * 2);
        assert!((out[0] - AUDIO_GAIN * 0.5).abs() < 1e-6);

        let mono = resample(&buffer, 24_000, 1);
        assert_eq!(mono.len(), 24_000);
    }

    #[test]
    fn the_cache_is_inert_until_a_still_arrives() {
        let cache = ThumbnailCache::default();
        assert!(cache.surface(&AssetId::from("x")).is_none());
    }
}
