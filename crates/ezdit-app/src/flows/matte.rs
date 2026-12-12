//! Webcam matte reconciliation for preview and offline preparation for export.
//!
//! Preview and export share the immutable [`ProjectMattes`] cache from `ezdit-ml`. The controller
//! keeps that cache in step with the project: a webcam clip with background blur enabled gets a
//! prepared segmentation cache (the background behind the speaker is blurred; the speaker is
//! never cut out), and disabling the effect, changing the clip's source range or replacing its
//! media drops the stale cache immediately so the layer renders sharp instead of blurred from
//! the wrong moment. [`MatteController::prewarm`] additionally prepares caches for webcam clips
//! whose blur is still off, on a low-priority background thread, so toggling blur on is instant.
//!
//! Preparation runs on a dedicated worker thread. `reconcile` only diffs the project and hands a
//! batch of jobs to the worker; `poll` applies finished caches on the UI thread. A newer reconcile
//! supersedes an in-flight one, so scrubbing the timeline never queues stale work.
//!
//! Export must not reuse the preview cache: it needs every sample at full mask fidelity. Build a
//! fresh source with [`MatteController::prepare_export`] before the frame loop and pass it to the
//! export pipeline's `matte_source`; the controller keeps the offline processor out of the UI
//! thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use ezdit_core::{AssetId, ClipId};
use ezdit_ml::{
    MATTE_MODEL_ID, MatteInputFrame, MatteOptions, MatteProcessor, MatteProgress,
    MatteSmoothingOptions, MlError, ModelManager, OnnxMatteProcessor, PrepareMatteOptions,
    PreparedMatte, ProjectMattes, prepare_matte_cache,
};
use ezdit_model::{Clip, ClipKind, Project};
use thiserror::Error;

/// Worker thread name, so a profiler groups matte work.
const WORKER_NAME: &str = "ezdit-matte";
/// Pre-warm worker name: same work at lazy priority (it never preempts the
/// reconcile worker above; a reconcile supersedes it by generation).
const PREWARM_WORKER_NAME: &str = "ezdit-matte-prewarm";

/// Matte flow errors. Every message is a sentence the UI can show as a toast.
#[derive(Debug, Error)]
pub enum MatteError {
    /// A clip marked for background blur has no media to segment.
    #[error("\"{name}\" needs a webcam recording before its background can be blurred.")]
    MissingMedia {
        /// Clip display name.
        name: String,
    },

    /// The ONNX model is not configured or not installed.
    #[error("Install the webcam matte model in Settings, then enable Background blur again.")]
    ModelMissing,

    /// The worker was cancelled before it finished.
    #[error("Background blur was cancelled.")]
    Cancelled,

    /// Decoding or inference failed.
    #[error("{0}")]
    Ml(#[from] MlError),

    /// The worker thread could not start.
    #[error("Could not start background blur: {message}")]
    Worker {
        /// Underlying reason.
        message: String,
    },
}

/// Settings for prepared mattes, resolved once when the shell starts.
#[derive(Clone, Debug, PartialEq)]
pub struct MatteSettings {
    /// Path to the MODNet portrait matting ONNX file.
    pub model_path: Option<PathBuf>,
    /// Samples per source second before the byte budget clamps it.
    pub fps: f64,
    /// Longest side of the stored alpha mask.
    pub mask_width: u32,
    /// Hard cap for one clip's alpha cache.
    pub max_clip_bytes: usize,
    /// Hard cap for the preview's combined caches.
    pub max_project_bytes: usize,
    /// Temporal and edge smoothing.
    pub smoothing: MatteSmoothingOptions,
}

impl Default for MatteSettings {
    fn default() -> Self {
        Self {
            model_path: None,
            fps: 24.0,
            mask_width: 256,
            max_clip_bytes: 64 * 1024 * 1024,
            max_project_bytes: 192 * 1024 * 1024,
            smoothing: MatteSmoothingOptions::default(),
        }
    }
}

/// Resolves matte settings for an app-data models folder.
///
/// The model path comes from `EZDIT_MATTE_MODEL` when set (development and
/// packaged builds that ship the file), else from the verified registry
/// download under `models_dir` ([`MATTE_MODEL_ID`]). `None` means background
/// blur cannot run yet; callers must surface that (panel status + download),
/// never silently render sharp.
#[must_use]
pub fn resolve_matte_settings(models_dir: &Path) -> MatteSettings {
    let env_path = std::env::var_os("EZDIT_MATTE_MODEL")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    resolve_matte_settings_from(models_dir, env_path)
}

/// [`resolve_matte_settings`] with the env override supplied explicitly
/// (tests pin both branches without mutating process env).
#[must_use]
fn resolve_matte_settings_from(models_dir: &Path, env_path: Option<PathBuf>) -> MatteSettings {
    let model_path = env_path.or_else(|| {
        ModelManager::new(models_dir)
            .model_path(MATTE_MODEL_ID)
            .ok()
    });
    if let Some(path) = &model_path {
        tracing::debug!(model = %path.display(), "webcam matte model resolved");
    }
    MatteSettings {
        model_path,
        ..MatteSettings::default()
    }
}

impl MatteSettings {
    /// Resolves to the ML layer's options for preview or export.
    fn options(&self, offline: bool) -> MatteOptions {
        MatteOptions {
            smoothing: Some(self.smoothing.smoothing),
            feather: Some(self.smoothing.feather),
            threshold: Some(self.smoothing.threshold),
            softness: Some(self.smoothing.softness),
            model_path: self
                .model_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            max_input_width: Some(512),
            max_fps: Some(self.fps),
            offline,
        }
    }

    fn prepare_options(&self) -> PrepareMatteOptions {
        PrepareMatteOptions {
            fps: self.fps,
            max_mask_width: self.mask_width,
            max_bytes: self.max_clip_bytes,
        }
    }
}

/// The frame seam the matte worker needs. The shell adapts its media engine to this trait; tests
/// substitute a procedural frame source.
pub trait MatteFrameSource: Send + Sync {
    /// Returns the RGBA frame displayed at `source_time` for `asset`.
    ///
    /// # Errors
    ///
    /// Returns an error when the asset is missing or the decoder fails; preparation stops and the
    /// clip stays unmasked.
    fn frame(&self, asset: &AssetId, source_time: f64) -> Result<MatteInputFrame, MatteError>;
}

/// Builds a matte processor for one preparation job.
///
/// A fresh processor per clip keeps temporal smoothing from bleeding across cuts. Tests inject a
/// fake factory so the flow runs without the ONNX runtime.
pub trait MatteProcessorFactory: Send + Sync {
    /// Creates a processor; `offline` disables the preview frame-rate throttle.
    ///
    /// # Errors
    ///
    /// Returns [`MlError`] when the model cannot be loaded.
    fn processor(&self, offline: bool) -> Result<Box<dyn MatteProcessor>, MlError>;
}

/// The production factory: loads MODNet (512px portrait matting, dynamic
/// aspect-preserving input) through ONNX Runtime.
struct OnnxFactory {
    settings: MatteSettings,
}

impl MatteProcessorFactory for OnnxFactory {
    fn processor(&self, offline: bool) -> Result<Box<dyn MatteProcessor>, MlError> {
        if self.settings.model_path.is_none() {
            return Err(MlError::ModelMissing {
                name: "webcam matte".to_owned(),
            });
        }
        let options = self.settings.options(offline);
        OnnxMatteProcessor::from_options(&options).map(|processor| Box::new(processor) as Box<_>)
    }
}

/// What reconciliation decided for this project snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MattePlan {
    /// Clips whose cache is current and can render masked now.
    pub ready: Vec<ClipId>,
    /// Clips queued for the worker.
    pub pending: Vec<ClipId>,
    /// Clips whose stale or disabled cache was dropped.
    pub dropped: Vec<ClipId>,
}

impl MattePlan {
    /// `true` when no clip is waiting for a matte.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.pending.is_empty()
    }
}

/// One prepared cache or progress update from the worker.
#[derive(Clone, Debug)]
pub enum MatteEvent {
    /// The worker is segmenting a clip.
    Progress(MatteProgress),
    /// A clip's cache is ready to render.
    Ready(Box<PreparedMatte>),
    /// A clip could not be prepared; `message` is safe to show.
    Failed {
        /// Clip that failed.
        clip_id: ClipId,
        /// Actionable reason.
        message: String,
    },
}

/// Identity of the work a clip's cache depends on.
#[derive(Clone, Debug, PartialEq)]
struct ClipSignature {
    media: Option<AssetId>,
    source_in: f64,
    duration: f64,
}

/// One clip queued for preparation.
#[derive(Clone, Debug)]
struct MatteJob {
    clip_id: ClipId,
    media: Option<AssetId>,
    name: String,
    signature: ClipSignature,
}

/// An in-flight preview worker.
struct Worker {
    generation: u64,
    rx: mpsc::Receiver<(u64, MatteEvent)>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn stop(mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        // Do not join: the worker checks the flag before every sample and exits after the frame
        // it is already segmenting. Dropping the handle detaches it, keeping the UI thread free.
        if let Some(handle) = self.handle.take() {
            drop(handle);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Per-clip matte state for the inspector's background-blur row.
#[derive(Clone, Debug, PartialEq)]
pub enum MatteClipStatus {
    /// A cache is prepared and the clip renders blurred now.
    Ready,
    /// Segmentation is running; `Some(fraction)` once the worker reports.
    Preparing(Option<f64>),
    /// No model is installed, so blur cannot run until one is downloaded.
    MissingModel,
    /// The last preparation attempt failed; carries the actionable reason.
    Failed(String),
    /// Nothing requested (blur off, not prewarmed, model present).
    Idle,
}

/// Reconciled webcam mattes for the preview, plus the offline export hook.
pub struct MatteController {
    settings: MatteSettings,
    factory: Arc<dyn MatteProcessorFactory>,
    caches: HashMap<ClipId, Arc<PreparedMatte>>,
    signatures: HashMap<ClipId, ClipSignature>,
    worker: Option<Worker>,
    generation: u64,
    last_error: Option<String>,
    last_progress: Option<MatteProgress>,
    /// Clips the current worker batch is segmenting.
    pending: HashSet<ClipId>,
    /// Latest failure per clip (cleared on the next attempt or success).
    failed: HashMap<ClipId, String>,
}

impl MatteController {
    /// Builds a controller that loads the ONNX model from `settings.model_path`.
    #[must_use]
    pub fn new(settings: MatteSettings) -> Self {
        let factory = Arc::new(OnnxFactory {
            settings: settings.clone(),
        });
        Self::with_factory(settings, factory)
    }

    /// Builds a controller with a custom processor factory, used by tests and alternate backends.
    #[must_use]
    pub fn with_factory(settings: MatteSettings, factory: Arc<dyn MatteProcessorFactory>) -> Self {
        Self {
            settings,
            factory,
            caches: HashMap::new(),
            signatures: HashMap::new(),
            worker: None,
            generation: 0,
            last_error: None,
            last_progress: None,
            pending: HashSet::new(),
            failed: HashMap::new(),
        }
    }

    /// The current cache snapshot, cheap to clone across threads.
    #[must_use]
    pub fn source(&self) -> ProjectMattes {
        ProjectMattes::from_shared(Arc::new(self.caches.clone()))
    }

    /// The resolved ONNX model path, when one is installed.
    #[must_use]
    pub fn model_path(&self) -> Option<&Path> {
        self.settings.model_path.as_deref()
    }

    /// The resolved settings (model path included), for export workers that
    /// must prepare mattes off the UI thread with identical configuration.
    #[must_use]
    pub fn settings(&self) -> &MatteSettings {
        &self.settings
    }

    /// Inspector-facing state for one clip: ready, preparing, missing model,
    /// failed (with reason), or idle.
    #[must_use]
    pub fn clip_status(&self, clip_id: &ClipId) -> MatteClipStatus {
        if self.caches.contains_key(clip_id) {
            return MatteClipStatus::Ready;
        }
        if self.pending.contains(clip_id) {
            let progress = self
                .last_progress
                .as_ref()
                .filter(|progress| &progress.clip_id == clip_id)
                .map(|progress| progress.progress);
            return MatteClipStatus::Preparing(progress);
        }
        if let Some(message) = self.failed.get(clip_id) {
            return MatteClipStatus::Failed(message.clone());
        }
        if self.settings.model_path.is_none() {
            return MatteClipStatus::MissingModel;
        }
        MatteClipStatus::Idle
    }

    /// `true` while a worker is preparing a clip.
    #[must_use]
    pub fn is_preparing(&self) -> bool {
        self.worker.is_some()
    }

    /// The latest worker failure, if a clip could not be prepared.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// The latest progress update, if a worker has reported one.
    #[must_use]
    pub fn last_progress(&self) -> Option<&MatteProgress> {
        self.last_progress.as_ref()
    }

    /// Diffs the project against the prepared caches and drops stale or disabled entries.
    ///
    /// This never decodes or segments; call [`MatteController::reconcile`] to also start the
    /// worker. Returns what is ready, queued and dropped.
    pub fn plan(&mut self, project: &Project) -> MattePlan {
        let jobs = self.jobs(project);
        let prewarm_jobs = self.prewarm_jobs(project);
        let mut plan = MattePlan::default();

        // A cache is stale only when its clip vanished, stopped being a webcam
        // clip with media, or changed source range. Prewarmed caches for
        // blur-off clips are retained (they are the whole point of prewarm).
        let stale: Vec<ClipId> = self
            .signatures
            .iter()
            .filter(|(clip_id, signature)| {
                let current = jobs
                    .iter()
                    .chain(prewarm_jobs.iter())
                    .find(|job| &job.clip_id == *clip_id);
                current.is_none_or(|job| &job.signature != *signature)
            })
            .map(|(clip_id, _)| clip_id.clone())
            .collect();
        for clip_id in stale {
            self.signatures.remove(&clip_id);
            if self.caches.remove(&clip_id).is_some() {
                plan.dropped.push(clip_id);
            }
        }

        for job in jobs {
            self.signatures
                .insert(job.clip_id.clone(), job.signature.clone());
            if self.caches.contains_key(&job.clip_id) {
                plan.ready.push(job.clip_id);
            } else {
                plan.pending.push(job.clip_id);
            }
        }
        plan
    }

    /// Reconciles the preview caches and starts preparing any missing clip in the background.
    ///
    /// A previous batch is cancelled; only the newest project snapshot reaches the screen.
    pub fn reconcile(&mut self, project: &Project, frames: Arc<dyn MatteFrameSource>) -> MattePlan {
        self.last_error = None;
        self.last_progress = None;
        let plan = self.plan(project);
        if let Some(worker) = self.worker.take() {
            worker.stop();
        }
        // The superseded batch no longer counts as preparing; `start_worker`
        // repopulates `pending` for the newest snapshot.
        self.pending.clear();
        if plan.pending.is_empty() {
            return plan;
        }
        if self.settings.model_path.is_none() {
            // Never fail silently: the panel reads `clip_status` and the
            // shell toasts `last_error`, both driven by this branch.
            tracing::warn!(
                clips = plan.pending.len(),
                "background blur requested but no webcam matte model is installed"
            );
            self.last_error = Some(MatteError::ModelMissing.to_string());
            return plan;
        }
        for clip_id in &plan.pending {
            self.failed.remove(clip_id);
        }

        let jobs: Vec<MatteJob> = self
            .jobs(project)
            .into_iter()
            .filter(|job| plan.pending.contains(&job.clip_id))
            .collect();
        self.start_worker(jobs, frames, WORKER_NAME);
        plan
    }

    /// Lazily pre-warms segmentation caches for every webcam clip in the
    /// project — including clips whose background blur is still off — so
    /// toggling "Background blur" on later shows the blurred background
    /// immediately instead of after a segmentation pass.
    ///
    /// This is strictly best-effort background work: it never blocks the
    /// caller, does nothing when the segmentation model is unavailable, does
    /// not preempt an in-flight (higher-priority) reconcile worker, and stays
    /// inside the same byte budgets as the preview cache (see `insert`).
    /// Calling it repeatedly is cheap — clips with a current cache are skipped.
    pub fn prewarm(&mut self, project: &Project, frames: Arc<dyn MatteFrameSource>) -> MattePlan {
        if self.settings.model_path.is_none() || self.worker.is_some() {
            return MattePlan::default();
        }
        let enabled = self.jobs(project);
        let mut plan = MattePlan::default();
        let mut jobs = Vec::new();
        for job in self.prewarm_jobs(project) {
            self.signatures
                .insert(job.clip_id.clone(), job.signature.clone());
            if self.caches.contains_key(&job.clip_id) {
                if enabled.iter().any(|ready| ready.clip_id == job.clip_id) {
                    plan.ready.push(job.clip_id);
                }
            } else {
                plan.pending.push(job.clip_id.clone());
                jobs.push(job);
            }
        }
        if !jobs.is_empty() {
            self.start_worker(jobs, frames, PREWARM_WORKER_NAME);
        }
        plan
    }

    /// Spawns the background segmentation worker for `jobs`, superseding any
    /// previous batch. Failures land in `last_error`; the UI thread never waits.
    fn start_worker(
        &mut self,
        jobs: Vec<MatteJob>,
        frames: Arc<dyn MatteFrameSource>,
        thread_name: &'static str,
    ) {
        self.pending = jobs.iter().map(|job| job.clip_id.clone()).collect();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let factory = Arc::clone(&self.factory);
        let settings = self.settings.clone();
        let handle = std::thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                for job in jobs {
                    if worker_cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let event = prepare_job(
                        &job,
                        &*frames,
                        &*factory,
                        &settings,
                        false,
                        &worker_cancel,
                        |progress| {
                            let _ = tx.send((generation, MatteEvent::Progress(progress)));
                        },
                    );
                    match event {
                        Ok(matte) => {
                            if tx
                                .send((generation, MatteEvent::Ready(Box::new(matte))))
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(MatteError::Cancelled) => break,
                        Err(error) => {
                            let _ = tx.send((
                                generation,
                                MatteEvent::Failed {
                                    clip_id: job.clip_id,
                                    message: error.to_string(),
                                },
                            ));
                        }
                    }
                }
            })
            .map_err(|error| MatteError::Worker {
                message: error.to_string(),
            });
        match handle {
            Ok(handle) => {
                self.worker = Some(Worker {
                    generation,
                    rx,
                    cancel,
                    handle: Some(handle),
                });
            }
            Err(error) => {
                tracing::warn!(%error, "background blur worker could not start");
                self.pending.clear();
                self.last_error = Some(error.to_string());
            }
        }
    }

    /// Applies finished background work. Call once per UI frame before rendering the preview.
    pub fn poll(&mut self) -> Vec<MatteEvent> {
        let mut events = Vec::new();
        let Some(worker) = self.worker.take() else {
            return events;
        };
        let mut finished = false;
        loop {
            match worker.rx.try_recv() {
                Ok((generation, event)) => {
                    if generation != worker.generation {
                        continue;
                    }
                    match &event {
                        MatteEvent::Progress(progress) => {
                            self.last_progress = Some(progress.clone());
                        }
                        MatteEvent::Ready(matte) => {
                            self.pending.remove(matte.clip_id());
                            self.failed.remove(matte.clip_id());
                            self.insert((**matte).clone());
                        }
                        MatteEvent::Failed { clip_id, message } => {
                            tracing::warn!(clip = %clip_id, %message, "webcam matte preparation failed");
                            self.pending.remove(clip_id);
                            self.failed.insert(clip_id.clone(), message.clone());
                            self.last_error = Some(message.clone());
                        }
                    }
                    events.push(event);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        if !finished {
            self.worker = Some(worker);
        } else {
            // The batch ended (finished or cancelled) without new work queued.
            self.pending.clear();
        }
        events
    }

    /// Cancels any in-flight preview work and drops every cache.
    pub fn clear(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.stop();
        }
        self.caches.clear();
        self.signatures.clear();
        self.pending.clear();
        self.failed.clear();
        self.last_error = None;
        self.last_progress = None;
    }

    /// Prepares every enabled webcam clip for export with a fresh offline processor.
    ///
    /// The returned source is independent of the preview; drop it when the export ends.
    ///
    /// # Errors
    ///
    /// Returns a user-readable [`MatteError`] when a clip has no media, the model is missing, the
    /// decoder fails or `cancel` is set.
    pub fn prepare_export(
        &self,
        project: &Project,
        frames: &dyn MatteFrameSource,
        cancel: &Arc<AtomicBool>,
        mut on_progress: impl FnMut(MatteProgress),
    ) -> Result<ProjectMattes, MatteError> {
        let jobs = self.jobs(project);
        if jobs.is_empty() {
            // Nothing to segment: an absent model must not fail the export.
            return Ok(ProjectMattes::default());
        }
        if self.settings.model_path.is_none() {
            tracing::warn!(
                clips = jobs.len(),
                "export requested background blur but no webcam matte model is installed"
            );
            return Err(MatteError::ModelMissing);
        }
        let mut caches = Vec::with_capacity(jobs.len());
        for job in jobs {
            if cancel.load(Ordering::Relaxed) {
                return Err(MatteError::Cancelled);
            }
            let matte = prepare_job(
                &job,
                frames,
                &*self.factory,
                &self.settings,
                true,
                cancel,
                &mut on_progress,
            )?;
            caches.push(matte);
        }
        Ok(ProjectMattes::new(caches, self.settings.max_project_bytes))
    }

    fn jobs(&self, project: &Project) -> Vec<MatteJob> {
        project
            .clips()
            .filter(|clip| needs_matte(clip))
            .map(Self::job_for)
            .collect()
    }

    /// Every webcam clip with media, whether its blur is on or not — the
    /// pre-warm working set.
    fn prewarm_jobs(&self, project: &Project) -> Vec<MatteJob> {
        project
            .clips()
            .filter(|clip| clip.kind == ClipKind::Webcam && clip.media_id.is_some())
            .map(Self::job_for)
            .collect()
    }

    fn job_for(clip: &Clip) -> MatteJob {
        MatteJob {
            clip_id: clip.id.clone(),
            media: clip.media_id.clone(),
            name: clip.name.clone(),
            signature: ClipSignature {
                media: clip.media_id.clone(),
                source_in: clip.source_in,
                duration: clip.duration,
            },
        }
    }

    fn insert(&mut self, matte: PreparedMatte) {
        let clip_id = matte.clip_id().clone();
        let bytes = matte.byte_len();
        self.caches.insert(clip_id.clone(), Arc::new(matte));
        // Keep the combined cache under budget by dropping the oldest clip that is no longer
        // current. The clip being inserted is always kept when it fits on its own.
        while self
            .caches
            .values()
            .map(|cache| cache.byte_len())
            .sum::<usize>()
            > self.settings.max_project_bytes
        {
            let victim = self
                .caches
                .keys()
                .find(|candidate| **candidate != clip_id)
                .cloned();
            match victim {
                Some(victim) => {
                    self.caches.remove(&victim);
                }
                None => break,
            }
        }
        if self
            .caches
            .get(&clip_id)
            .is_some_and(|cache| cache.byte_len() == bytes)
        {
            self.last_error = None;
        }
    }
}

/// `true` when a clip is a webcam layer with background blur enabled.
///
/// Legacy documents that only stored the cutout flag (`matte: true`) count as
/// blur-enabled via [`ClipEffects::background_blur_enabled`].
#[must_use]
pub fn needs_matte(clip: &Clip) -> bool {
    clip.kind == ClipKind::Webcam && clip.effects.background_blur_enabled()
}

fn prepare_job<P>(
    job: &MatteJob,
    frames: &dyn MatteFrameSource,
    factory: &dyn MatteProcessorFactory,
    settings: &MatteSettings,
    offline: bool,
    cancel: &Arc<AtomicBool>,
    mut on_progress: P,
) -> Result<PreparedMatte, MatteError>
where
    P: FnMut(MatteProgress),
{
    let Some(media) = &job.media else {
        return Err(MatteError::MissingMedia {
            name: job.name.clone(),
        });
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(MatteError::Cancelled);
    }
    let mut processor = factory.processor(offline)?;
    let options = settings.prepare_options();
    let result = prepare_matte_cache(
        job.clip_id.clone(),
        job.signature.source_in,
        job.signature.duration,
        &options,
        |source_time| {
            if cancel.load(Ordering::Relaxed) {
                return Err(MlError::Cancelled);
            }
            frames
                .frame(media, source_time)
                .map_err(|error| MlError::Matte {
                    message: error.to_string(),
                })
        },
        &mut *processor,
        |progress| on_progress(progress.clone()),
    );
    processor.dispose();
    match result {
        Ok(matte) => Ok(matte),
        Err(MlError::Cancelled) => Err(MatteError::Cancelled),
        Err(error) => Err(MatteError::Ml(error)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    use ezdit_ml::{Mask, MatteProcessor};
    use ezdit_model::{
        AssetId, ClipEffects, ClipKeyframes, Extra, Track, TrackId, TrackKind, Transform,
    };

    use super::*;

    struct FakeFrames {
        calls: AtomicUsize,
    }

    impl FakeFrames {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl MatteFrameSource for FakeFrames {
        fn frame(
            &self,
            _asset: &AssetId,
            _source_time: f64,
        ) -> Result<MatteInputFrame, MatteError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(MatteInputFrame {
                width: 8,
                height: 8,
                rgba: vec![128; 8 * 8 * 4],
            })
        }
    }

    struct FakeProcessor;

    impl MatteProcessor for FakeProcessor {
        fn process(&mut self, frame: &MatteInputFrame, time: f64) -> Result<Mask, MlError> {
            Ok(Mask {
                width: frame.width,
                height: frame.height,
                alpha: vec![0.8; (frame.width * frame.height) as usize],
                timestamp: time,
            })
        }

        fn dispose(&mut self) {}
    }

    struct FakeFactory {
        offline: Arc<AtomicBool>,
    }

    impl MatteProcessorFactory for FakeFactory {
        fn processor(&self, offline: bool) -> Result<Box<dyn MatteProcessor>, MlError> {
            self.offline.store(offline, Ordering::Relaxed);
            Ok(Box::new(FakeProcessor))
        }
    }

    fn controller() -> (MatteController, Arc<AtomicBool>, Arc<FakeFrames>) {
        let offline = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(FakeFrames::new());
        let settings = MatteSettings {
            model_path: Some(PathBuf::from("/models/selfie.onnx")),
            fps: 4.0,
            mask_width: 64,
            max_clip_bytes: 1024 * 1024,
            max_project_bytes: 4 * 1024 * 1024,
            ..MatteSettings::default()
        };
        let controller = MatteController::with_factory(
            settings,
            Arc::new(FakeFactory {
                offline: Arc::clone(&offline),
            }),
        );
        (controller, offline, frames)
    }

    fn project(matte: bool, duration: f64) -> Project {
        let mut project = Project::blank(ezdit_model::ProjectId::from("p"), "Project");
        project.tracks.push(Track {
            id: TrackId::from("track-webcam"),
            kind: TrackKind::Video,
            name: "Webcam".to_owned(),
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::from("clip-webcam"),
                name: "Webcam".to_owned(),
                kind: ClipKind::Webcam,
                start: 0.0,
                duration,
                source_in: 0.0,
                media_id: Some(AssetId::from("asset-webcam")),
                transform: Transform::default(),
                keyframes: ClipKeyframes::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: ClipEffects {
                    matte: Some(matte),
                    ..ClipEffects::default()
                },
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Extra::new(),
            }],
            extra: Extra::new(),
        });
        project
    }

    fn wait(controller: &mut MatteController) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            controller.poll();
            if !controller.is_preparing() && !controller.source().is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("matte worker did not finish");
    }

    #[test]
    fn only_enabled_webcam_clips_need_a_matte() {
        assert!(needs_matte(
            &project(true, 4.0).clips().next().unwrap().clone()
        ));
        assert!(!needs_matte(
            &project(false, 4.0).clips().next().unwrap().clone()
        ));
    }

    #[test]
    fn reconcile_retains_a_disabled_cache_for_instant_reenable() {
        let (mut controller, _, frames) = controller();
        let plan = controller.reconcile(&project(true, 4.0), frames.clone());
        assert_eq!(plan.pending, vec![ClipId::from("clip-webcam")]);
        wait(&mut controller);

        // Blur off: the cache is retained (prewarm semantics) so turning blur
        // back on is instant, but it no longer counts as "ready".
        let plan = controller.plan(&project(false, 4.0));
        assert!(!plan.dropped.contains(&ClipId::from("clip-webcam")));
        assert!(plan.ready.is_empty());
        assert_eq!(controller.source().len(), 1);

        // A source-range change still invalidates the retained cache.
        let plan = controller.plan(&project(false, 6.0));
        assert!(plan.dropped.contains(&ClipId::from("clip-webcam")));
        assert!(controller.source().is_empty());
    }

    #[test]
    fn prewarm_prepares_blur_off_webcam_clips_in_the_background() {
        let (mut controller, _, frames) = controller();
        // Blur is off, yet prewarm segments the webcam clip anyway.
        let plan = controller.prewarm(&project(false, 2.0), frames.clone());
        assert_eq!(plan.pending, vec![ClipId::from("clip-webcam")]);
        wait(&mut controller);
        assert_eq!(controller.source().len(), 1);

        // Toggling blur on now finds the cache ready with no new work queued.
        let plan = controller.plan(&project(true, 2.0));
        assert_eq!(plan.ready, vec![ClipId::from("clip-webcam")]);
        assert!(plan.pending.is_empty());
    }

    #[test]
    fn prewarm_without_a_model_is_a_silent_noop() {
        let mut controller = MatteController::new(MatteSettings::default());
        let frames = Arc::new(FakeFrames::new());
        let plan = controller.prewarm(&project(false, 2.0), frames);
        assert!(plan.pending.is_empty());
        assert!(!controller.is_preparing());
        assert!(controller.source().is_empty());
    }

    #[test]
    fn background_blur_flag_drives_needs_matte_including_legacy_matte() {
        let mut clip = project(false, 2.0).clips().next().unwrap().clone();
        assert!(!needs_matte(&clip));
        clip.effects.background_blur = Some(true);
        assert!(needs_matte(&clip), "explicit blur on needs segmentation");
        clip.effects.background_blur = Some(false);
        clip.effects.matte = Some(true);
        assert!(
            !needs_matte(&clip),
            "explicit blur off wins over the legacy cutout flag"
        );
        clip.effects.background_blur = None;
        assert!(needs_matte(&clip), "legacy matte=true maps onto blur");
    }

    #[test]
    fn changing_the_source_range_invalidates_the_cache() {
        let (mut controller, _, frames) = controller();
        controller.reconcile(&project(true, 4.0), frames.clone());
        wait(&mut controller);

        let edited = project(true, 6.0);
        let plan = controller.plan(&edited);
        assert!(plan.dropped.contains(&ClipId::from("clip-webcam")));
        assert_eq!(plan.pending, vec![ClipId::from("clip-webcam")]);
    }

    #[test]
    fn preview_worker_fills_the_source_in_the_background() {
        let (mut controller, _, frames) = controller();
        controller.reconcile(&project(true, 2.0), frames.clone());
        wait(&mut controller);

        let source = controller.source();
        assert_eq!(source.len(), 1);
        assert!(frames.calls.load(Ordering::Relaxed) > 0);
        let clip_id = ClipId::from("clip-webcam");
        assert!(source.get(&clip_id).is_some());
    }

    #[test]
    fn export_uses_a_fresh_offline_processor_and_skips_disabled_clips() {
        let (controller, offline, frames) = controller();
        let enabled = project(true, 2.0);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut progress = Vec::new();
        let source = controller
            .prepare_export(&enabled, &*frames, &cancel, |update| progress.push(update))
            .unwrap();
        assert!(offline.load(Ordering::Relaxed));
        assert_eq!(source.len(), 1);
        assert!(!progress.is_empty());
        assert!(progress.last().is_some_and(|last| last.progress >= 1.0));

        let exported = controller
            .prepare_export(&project(false, 2.0), &*frames, &cancel, |_| {})
            .unwrap();
        assert!(exported.is_empty());
    }

    #[test]
    fn cancelling_export_is_reported() {
        let (controller, _, frames) = controller();
        let cancel = Arc::new(AtomicBool::new(true));
        let error = controller
            .prepare_export(&project(true, 2.0), &*frames, &cancel, |_| {})
            .unwrap_err();
        assert!(matches!(error, MatteError::Cancelled));
    }

    struct FailingFactory;

    impl MatteProcessorFactory for FailingFactory {
        fn processor(&self, _offline: bool) -> Result<Box<dyn MatteProcessor>, MlError> {
            Err(MlError::Matte {
                message: "model file is corrupt".to_owned(),
            })
        }
    }

    fn wait_idle(controller: &mut MatteController) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            controller.poll();
            if !controller.is_preparing() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("matte worker did not finish");
    }

    #[test]
    fn missing_model_is_reported_in_status_and_last_error_never_silently() {
        let mut controller = MatteController::new(MatteSettings::default());
        let frames = Arc::new(FakeFrames::new());
        let clip_id = ClipId::from("clip-webcam");
        let plan = controller.reconcile(&project(true, 2.0), frames);
        assert_eq!(plan.pending, vec![clip_id.clone()]);
        assert!(
            !controller.is_preparing(),
            "no worker starts without a model"
        );
        assert_eq!(
            controller.clip_status(&clip_id),
            MatteClipStatus::MissingModel
        );
        let error = controller.last_error().expect("missing model surfaces");
        assert!(error.contains("Install the webcam matte model"), "{error}");
    }

    #[test]
    fn worker_failure_lands_in_per_clip_status() {
        let settings = MatteSettings {
            model_path: Some(PathBuf::from("/models/selfie.onnx")),
            fps: 4.0,
            mask_width: 64,
            max_clip_bytes: 1024 * 1024,
            max_project_bytes: 4 * 1024 * 1024,
            ..MatteSettings::default()
        };
        let mut controller = MatteController::with_factory(settings, Arc::new(FailingFactory));
        let frames = Arc::new(FakeFrames::new());
        let clip_id = ClipId::from("clip-webcam");
        controller.reconcile(&project(true, 2.0), frames);
        wait_idle(&mut controller);
        match controller.clip_status(&clip_id) {
            MatteClipStatus::Failed(message) => {
                assert!(message.contains("model file is corrupt"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert!(controller.last_error().is_some());
        assert!(controller.source().is_empty());
    }

    #[test]
    fn ready_cache_reports_ready_status() {
        let (mut controller, _, frames) = controller();
        let clip_id = ClipId::from("clip-webcam");
        controller.reconcile(&project(true, 2.0), frames.clone());
        assert!(
            matches!(
                controller.clip_status(&clip_id),
                MatteClipStatus::Preparing(_)
            ),
            "queued clip reports Preparing, got {:?}",
            controller.clip_status(&clip_id)
        );
        wait(&mut controller);
        assert_eq!(controller.clip_status(&clip_id), MatteClipStatus::Ready);
    }

    #[test]
    fn export_without_blur_needs_no_model() {
        let controller = MatteController::new(MatteSettings::default());
        let frames = FakeFrames::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let source = controller
            .prepare_export(&project(false, 2.0), &frames, &cancel, |_| {})
            .expect("blur-off export must not require the model");
        assert!(source.is_empty());
    }

    #[test]
    fn resolve_settings_finds_the_registered_download() {
        use std::io::Write;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("ezdit-matte-resolve-{stamp}"));
        std::fs::create_dir_all(&dir).expect("temp models dir");
        let settings = resolve_matte_settings_from(&dir, None);
        assert_eq!(settings.model_path, None, "empty dir has no model");

        let model = dir.join("model.onnx");
        let mut file = std::fs::File::create(&model).expect("model file");
        file.set_len(25_888_640).expect("pinned size");
        file.flush().expect("flush");
        drop(file);
        let settings = resolve_matte_settings_from(&dir, None);
        assert_eq!(settings.model_path.as_deref(), Some(model.as_path()));

        // The env override wins over the registry download.
        let custom = dir.join("custom.onnx");
        let settings = resolve_matte_settings_from(&dir, Some(custom.clone()));
        assert_eq!(settings.model_path.as_deref(), Some(custom.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Full-chain check with the real ONNX model and real FFmpeg decode:
    /// bundled ocean footage in, prepared alpha cache out. Ignored by
    /// default (the model is not checked in); run with
    /// `EZDIT_MATTE_MODEL=/path/to/model.onnx cargo test -p ezdit-app --lib real_onnx -- --ignored`.
    #[test]
    #[ignore = "needs a real ONNX matte model in EZDIT_MATTE_MODEL"]
    fn real_onnx_prepares_a_cache_for_a_bundled_clip() {
        let Ok(model_path) = std::env::var("EZDIT_MATTE_MODEL") else {
            return;
        };
        let engine = Arc::new(ezdit_media::MediaEngine::new(Default::default()));
        let base = std::env::temp_dir().join(format!(
            "ezdit-matte-e2e-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        crate::engines::ensure_bundled_backgrounds_registered(&engine, &base)
            .expect("bundled clip registered");

        let settings = MatteSettings {
            model_path: Some(PathBuf::from(model_path)),
            fps: 4.0,
            mask_width: 64,
            max_clip_bytes: 1024 * 1024,
            max_project_bytes: 4 * 1024 * 1024,
            ..MatteSettings::default()
        };
        let mut controller = MatteController::new(settings);
        let frames: Arc<dyn MatteFrameSource> =
            Arc::new(crate::engines::EngineMatteFrames::new(Arc::clone(&engine)));
        let mut project = project(true, 2.0);
        for track in &mut project.tracks {
            for clip in &mut track.clips {
                clip.media_id = Some(AssetId::from("bg-vid-aurora-flow"));
            }
        }
        controller.reconcile(&project, frames);
        wait(&mut controller);

        let clip_id = ClipId::from("clip-webcam");
        assert_eq!(controller.clip_status(&clip_id), MatteClipStatus::Ready);
        let source = controller.source();
        let cache = source.get(&clip_id).expect("prepared cache");
        assert!(!cache.is_empty());
        let frame = cache.frame_at(0.0).expect("first matte frame");
        assert_eq!(
            frame.alpha.len(),
            frame.width as usize * frame.height as usize,
            "alpha buffer matches its dimensions"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_model_fails_before_starting_work() {
        let settings = MatteSettings::default();
        let controller = MatteController::new(settings);
        let frames = FakeFrames::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let error = controller
            .prepare_export(&project(true, 1.0), &frames, &cancel, |_| {})
            .unwrap_err();
        assert!(matches!(error, MatteError::ModelMissing));
    }
}
