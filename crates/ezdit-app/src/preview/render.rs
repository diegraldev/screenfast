//! Legacy readback renderer for headless thumbnails and tests.
//!
//! The live editor no longer uses this path: [`crate::preview::PreviewCompositor`] renders on
//! Rune's own GPU device and blits into the stage with zero readback. [`PreviewRenderer`] stays
//! for headless tooling that needs CPU pixels (and keeps the golden colour tests honest).
//!
//! Frames come from the shared [`ezdit_media::MediaEngine`] through [`CombinedSource`]: registered
//! media (imports, recordings, opened bundles) decodes through FFmpeg on the engine's own pump,
//! while clips that carry no `mediaId` fall back to `ezdit-media`'s procedural demo frames.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ezdit_autoedit::{CameraState, CursorPath, ZoomPlan, camera_at};
use ezdit_core::{AssetId, Viewport};
use ezdit_media::demo::DemoFrameSource;
use ezdit_media::{FramePixels, MediaEngine};
use ezdit_ml::ProjectMattes;
use ezdit_model::Project;
use ezdit_render::{
    CaptionTheme, Compositor, FrameRef, FrameSource, GpuContext, OffscreenTarget, Overlays,
    RenderError, RenderOptions, TargetReader,
};
use ezdit_scene::{BuildSceneOptions, Camera, SceneBuilder, ZoomSpotlightSample};
use rune::NativeSurface;

/// A lazily created, asynchronous preview compositor.
///
/// The renderer never touches the GPU on the UI thread after the first frame: a persistent worker
/// keeps its own device, compositor and readback buffer, and the UI thread only posts jobs and
/// presents finished frames.
#[derive(Default)]
pub struct PreviewRenderer {
    worker: Option<RenderWorker>,
    /// Shared media engine forwarded with each job.
    media_engine: Option<Arc<MediaEngine>>,
    /// Prepared webcam mattes forwarded with each job (background blur).
    matte_source: Option<ProjectMattes>,
    /// Jobs posted but not yet answered. Drives [`Self::busy`] so the shell keeps polling.
    outstanding: usize,
    frame_id: u64,
    /// Last render error, already phrased for a status line.
    pub error: Option<String>,
    /// Compositor plus readback cost of the last presented frame, in milliseconds.
    pub last_frame_ms: f64,
    /// Frames presented since start.
    pub frames: u64,
    /// Last presented pixels, for colour checks in tests.
    #[cfg(test)]
    last_bgra: Option<Vec<u8>>,
}

impl PreviewRenderer {
    /// Returns a renderer with no GPU resources until the first frame.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// True once the render worker exists.
    #[cfg(test)]
    #[must_use]
    pub fn ready(&self) -> bool {
        self.worker.is_some()
    }

    /// Wires the shared media engine as the real frame source.
    ///
    /// Demo clips keep their procedural frames; anything the engine has registered
    /// (imported, recorded or opened from a bundle) decodes through FFmpeg.
    pub fn set_media_engine(&mut self, engine: Arc<MediaEngine>) {
        self.media_engine = Some(engine);
    }

    /// Whether a real media engine is wired in.
    #[must_use]
    pub fn has_media_engine(&self) -> bool {
        self.media_engine.is_some()
    }

    /// Wires the prepared webcam mattes forwarded with each job.
    pub fn set_matte_source(&mut self, mattes: Option<ProjectMattes>) {
        self.matte_source = mattes;
    }

    /// True while a frame is queued or being rendered.
    ///
    /// The preview loop returns this to the shell so it keeps polling until the frame lands,
    /// without ever blocking the UI thread.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.outstanding > 0
    }

    /// Posts a frame to the render worker, replacing any job that has not started yet.
    ///
    /// Returns immediately. At most one job runs and at most one waits, so a fast playhead can
    /// never build a backlog of stale frames.
    pub fn submit(
        &mut self,
        project: &Arc<Project>,
        time: f64,
        pixels: [u32; 2],
        viewport: Option<Viewport>,
    ) -> Result<(), String> {
        let width = pixels[0].max(1);
        let height = pixels[1].max(1);
        let job = FrameJob {
            project: Arc::clone(project),
            time,
            width,
            height,
            viewport,
            engine: self.media_engine.clone(),
            mattes: self.matte_source.clone(),
        };
        let worker = self.ensure_worker()?;
        let replaced = worker.mailbox.post(job);
        if !replaced {
            self.outstanding = self.outstanding.saturating_add(1);
        }
        Ok(())
    }

    /// Drains finished frames and presents the newest one on `surface`.
    ///
    /// Returns `true` when a frame was presented. Never blocks except for the very first frame,
    /// where waiting once keeps the first paint deterministic instead of flashing empty.
    pub fn present(&mut self, surface: &NativeSurface) -> Result<bool, String> {
        let Some(worker) = self.worker.as_ref() else {
            return Ok(false);
        };
        let mut newest: Option<Presented> = None;
        let mut failure: Option<String> = None;
        let mut disconnected = false;
        loop {
            match worker.results.try_recv() {
                Ok(Finished::Frame(frame)) => {
                    self.outstanding = self.outstanding.saturating_sub(1);
                    newest = Some(frame);
                }
                Ok(Finished::Failed(error)) => {
                    self.outstanding = self.outstanding.saturating_sub(1);
                    failure = Some(error);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        // The first frame blocks once so the stage never flashes empty while shaders compile.
        if !disconnected
            && newest.is_none()
            && failure.is_none()
            && self.frames == 0
            && self.outstanding > 0
        {
            match worker.results.recv_timeout(Duration::from_millis(2_500)) {
                Ok(Finished::Frame(frame)) => {
                    self.outstanding = self.outstanding.saturating_sub(1);
                    newest = Some(frame);
                }
                Ok(Finished::Failed(error)) => {
                    self.outstanding = self.outstanding.saturating_sub(1);
                    failure = Some(error);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => disconnected = true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }

        if disconnected {
            // The worker died (a panic in a GPU driver, or a lost device). Drop it so the next
            // tick starts a fresh one instead of waiting forever on a dead channel.
            self.outstanding = 0;
            self.worker = None;
            let error = "The preview renderer stopped unexpectedly.".to_string();
            self.error = Some(error.clone());
            return Err(error);
        }

        if let Some(frame) = newest {
            self.last_frame_ms = frame.millis;
            crate::app::present_bgra(
                surface,
                frame.width,
                frame.height,
                frame.bgra,
                self.frame_id,
            )
            .map_err(|error| {
                self.error = Some(error.clone());
                tracing::error!(%error, "preview present failed");
                error
            })?;
            self.frame_id = self.frame_id.wrapping_add(1);
            self.frames = self.frames.saturating_add(1);
            self.error = None;
            return Ok(true);
        }
        if let Some(error) = failure {
            self.error = Some(error.clone());
            return Err(error);
        }
        Ok(false)
    }

    /// Blocks until this job is rendered and presented. Test and thumbnail helper only.
    #[cfg(test)]
    fn render(
        &mut self,
        project: &Arc<Project>,
        time: f64,
        pixels: [u32; 2],
        viewport: Option<Viewport>,
        surface: &NativeSurface,
    ) -> Result<f64, String> {
        self.submit(project, time, pixels, viewport)?;
        let mut queued = Vec::new();
        if let Some(worker) = self.worker.as_ref() {
            while let Ok(message) = worker.results.try_recv() {
                queued.push(message);
            }
        }
        let mut presented = false;
        for message in queued {
            self.outstanding = self.outstanding.saturating_sub(1);
            match message {
                Finished::Frame(frame) => {
                    self.show(surface, frame)?;
                    presented = true;
                }
                Finished::Failed(error) => return Err(error),
            }
        }
        if !presented {
            let message = self
                .worker
                .as_ref()
                .ok_or("The preview worker is not ready.")?
                .results
                .recv_timeout(Duration::from_secs(10));
            self.outstanding = self.outstanding.saturating_sub(1);
            match message {
                Ok(Finished::Frame(frame)) => self.show(surface, frame)?,
                Ok(Finished::Failed(error)) => return Err(error),
                Err(_) => return Err("The preview worker stopped responding.".to_string()),
            }
        }
        Ok(self.last_frame_ms)
    }

    #[cfg(test)]
    fn show(&mut self, surface: &NativeSurface, frame: Presented) -> Result<(), String> {
        self.last_frame_ms = frame.millis;
        crate::app::present_bgra(
            surface,
            frame.width,
            frame.height,
            frame.bgra.clone(),
            self.frame_id,
        )?;
        self.last_bgra = Some(frame.bgra);
        self.frame_id = self.frame_id.wrapping_add(1);
        self.frames = self.frames.saturating_add(1);
        self.error = None;
        Ok(())
    }

    #[cfg(test)]
    fn last_bgra(&self) -> Option<&[u8]> {
        self.last_bgra.as_deref()
    }

    fn ensure_worker(&mut self) -> Result<&mut RenderWorker, String> {
        if self.worker.is_none() {
            self.worker = Some(RenderWorker::spawn()?);
        }
        self.worker
            .as_mut()
            .ok_or_else(|| "The preview worker is not ready.".to_string())
    }
}

/// One frame request from the UI thread.
struct FrameJob {
    project: Arc<Project>,
    time: f64,
    width: u32,
    height: u32,
    viewport: Option<Viewport>,
    engine: Option<Arc<MediaEngine>>,
    mattes: Option<ProjectMattes>,
}

/// A finished frame, owned by the UI thread.
struct Presented {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    millis: f64,
}

enum Finished {
    Frame(Presented),
    Failed(String),
}

/// Coalescing mailbox between the UI thread and the render worker.
///
/// A new job overwrites one that has not started yet, so the worker always renders the newest
/// playhead instead of a queue of stale ones.
struct Mailbox {
    slot: Mutex<Option<FrameJob>>,
    wake: Condvar,
    stopped: AtomicBool,
}

impl Mailbox {
    fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
        }
    }

    /// Stores a job. Returns `true` when it replaced an unstarted one.
    fn post(&self, job: FrameJob) -> bool {
        let mut slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        let replaced = slot.is_some();
        *slot = Some(job);
        self.wake.notify_one();
        replaced
    }

    fn wait(&self) -> Option<FrameJob> {
        let mut slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        while slot.is_none() {
            if self.stopped.load(Ordering::Relaxed) {
                return None;
            }
            slot = self
                .wake
                .wait(slot)
                .unwrap_or_else(|error| error.into_inner());
        }
        if self.stopped.load(Ordering::Relaxed) {
            return None;
        }
        slot.take()
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }
}

/// The persistent render worker and its result channel.
struct RenderWorker {
    mailbox: Arc<Mailbox>,
    results: Receiver<Finished>,
    thread: Option<JoinHandle<()>>,
}

impl RenderWorker {
    fn spawn() -> Result<Self, String> {
        let mailbox = Arc::new(Mailbox::new());
        let (sender, results) = mpsc::channel();
        let shared = Arc::clone(&mailbox);
        let thread = thread::Builder::new()
            .name("ezdit-preview-render".to_string())
            .spawn(move || run_worker(shared, sender))
            .map_err(|error| format!("Could not start the preview renderer: {error}"))?;
        Ok(Self {
            mailbox,
            results,
            thread: Some(thread),
        })
    }
}

impl Drop for RenderWorker {
    fn drop(&mut self) {
        self.mailbox.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_worker(mailbox: Arc<Mailbox>, results: Sender<Finished>) {
    let mut state = WorkerState::default();
    while let Some(job) = mailbox.wait() {
        let outcome = state.render(&job);
        let message = match outcome {
            Ok(frame) => Finished::Frame(frame),
            Err(error) => Finished::Failed(error),
        };
        if results.send(message).is_err() {
            break;
        }
    }
    state.dispose();
}

/// GPU resources owned exclusively by the render worker.
#[derive(Default)]
struct WorkerState {
    gpu: Option<GpuContext>,
    compositor: Option<Compositor>,
    target: Option<OffscreenTarget>,
    reader: Option<TargetReader>,
    builder: Option<SceneBuilder>,
    source: CombinedSource,
    project_epoch: Option<usize>,
    zoom_plan: ZoomPlan,
    camera_state: CameraState,
    size: (u32, u32),
}

impl WorkerState {
    fn render(&mut self, job: &FrameJob) -> Result<Presented, String> {
        let started = Instant::now();
        self.ensure().map_err(render_error)?;
        self.resize(job.width, job.height).map_err(render_error)?;
        self.source.engine = job.engine.clone();
        self.prepare_source(&job.project)?;

        let project = job.project.as_ref();
        let (width, height) = self.size;
        let canvas_width = f64::from(project.canvas.width.max(1));
        let canvas_height = f64::from(project.canvas.height.max(1));
        let scale = f64::from(width) / canvas_width;
        let viewport = job.viewport.unwrap_or(Viewport {
            offset_x: 0.0,
            offset_y: 0.0,
            scale,
        });

        // Same camera and spotlight resolution the exporter uses, so preview zooms match the
        // final render frame for frame.
        camera_at(&self.zoom_plan, job.time, &mut self.camera_state);
        let zoomed = self.camera_state.scale > 1.0001;
        let camera = zoomed.then_some(Camera {
            scale: self.camera_state.scale,
            center_x: self.camera_state.cx * canvas_width,
            center_y: self.camera_state.cy * canvas_height,
            velocity_x: 0.0,
            velocity_y: 0.0,
            velocity_scale: 0.0,
            tilt_x: self.camera_state.tilt_x,
            tilt_y: self.camera_state.tilt_y,
            perspective: self.camera_state.perspective,
            tilt_z: self.camera_state.tilt_z,
            window_offset_x: self.camera_state.window_offset_x,
            window_offset_y: self.camera_state.window_offset_y,
            window_lift: self.camera_state.window_lift,
            shadow_offset_x: self.camera_state.shadow_offset_x,
            shadow_offset_y: self.camera_state.shadow_offset_y,
            shadow_lift: self.camera_state.shadow_lift,
            bg_offset_x: self.camera_state.bg_offset_x,
            bg_offset_y: self.camera_state.bg_offset_y,
            bg_scale: self.camera_state.bg_scale,
            bg_blur_boost: self.camera_state.bg_blur_boost,
            lens_distortion: self.camera_state.lens_distortion,
            lens_vignette: self.camera_state.lens_vignette,
        });
        let spotlight =
            (self.camera_state.spotlight.intensity > 0.0).then_some(ZoomSpotlightSample {
                intensity: self.camera_state.spotlight.intensity,
                radius: self.camera_state.spotlight.radius,
                feather: self.camera_state.spotlight.feather,
            });
        let build_options = BuildSceneOptions {
            camera,
            use_keyframe_camera: !zoomed,
            spotlight,
        };
        let overlays = Overlays {
            captions: &project.captions,
            caption_theme: CaptionTheme::default(),
            keystrokes: project.keystrokes.as_deref().unwrap_or(&[]),
            keystroke_style: project.keystroke_style.as_ref(),
            blurs: project.blurs.as_deref().unwrap_or(&[]),
            canvas_width,
            canvas_height,
        };
        let options = RenderOptions {
            viewport: Some(viewport),
            captions: true,
            keystrokes: true,
            overlays: Some(&overlays),
            fps: project.canvas.fps.max(1.0),
            matte_source: job
                .mattes
                .as_ref()
                .filter(|mattes| !mattes.is_empty())
                .map(|mattes| mattes as &dyn ezdit_scene::MatteSource),
            ..RenderOptions::default()
        };

        profiling::scope!("ezdit.scene_build");
        let scene = {
            let Some(builder) = self.builder.as_mut() else {
                return Err("The preview scene builder is not ready.".to_string());
            };
            builder.build(project, job.time, &build_options)
        };
        // Decode this frame's layers through the real engine first; demo
        // clips resolve to the procedural fixtures inside `prepare`.
        self.source.prepare_scene(scene);
        let Some(compositor) = self.compositor.as_mut() else {
            return Err("The preview compositor is not ready.".to_string());
        };
        let Some(target) = self.target.as_ref() else {
            return Err("The preview target is not ready.".to_string());
        };
        compositor
            .render(scene, &self.source, &options, &target.render_target())
            .map_err(render_error)?;

        let Some(gpu) = self.gpu.as_ref() else {
            return Err("The preview device is not ready.".to_string());
        };
        let Some(reader) = self.reader.as_mut() else {
            return Err("The preview readback buffer is not ready.".to_string());
        };
        // `Bgra8Unorm` memory order is B, G, R, A on every backend, which is exactly what
        // Rune's `Format::Bgra` surface import expects: no channel swap and no shift.
        let bgra = reader.read(&gpu.device, &gpu.queue, target);

        Ok(Presented {
            width,
            height,
            bgra,
            millis: started.elapsed().as_secs_f64() * 1000.0,
        })
    }

    fn ensure(&mut self) -> Result<(), RenderError> {
        if self.compositor.is_some() {
            return Ok(());
        }
        let gpu = match GpuContext::new() {
            Ok(gpu) => gpu,
            Err(primary) => GpuContext::new_software().map_err(|_| primary)?,
        };
        tracing::info!(adapter = %gpu.summary, "preview compositor ready");
        let (device, queue) = gpu.parts();
        self.compositor = Some(Compositor::new(device, queue));
        self.gpu = Some(gpu);
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        if self.size == (width, height) && self.target.is_some() {
            return Ok(());
        }
        let Some(compositor) = self.compositor.as_mut() else {
            return Err(RenderError::DeviceLost);
        };
        compositor.resize(width, height)?;
        let Some(gpu) = self.gpu.as_ref() else {
            return Err(RenderError::DeviceLost);
        };
        let target = OffscreenTarget::new(&gpu.device, width, height, rune_image_format())?;
        self.reader = Some(TargetReader::new(&gpu.device, &target)?);
        self.target = Some(target);
        self.size = (width, height);
        Ok(())
    }

    /// Rebuilds the demo fixtures and zoom plan when the project revision changes.
    fn prepare_source(&mut self, project: &Arc<Project>) -> Result<(), String> {
        let epoch = Arc::as_ptr(project) as usize;
        match self.project_epoch {
            None => {
                self.source.demo = Some(DemoFrameSource::new(project));
                self.source.demo_ready = true;
                self.zoom_plan = zoom_plan(project);
            }
            Some(previous) if previous != epoch => {
                if let Some(demo) = self.source.demo.as_mut() {
                    demo.update(project);
                }
                self.source.frames.clear();
                self.zoom_plan = zoom_plan(project);
            }
            Some(_) => {}
        }
        self.project_epoch = Some(epoch);
        if self.builder.is_none() {
            self.builder = Some(SceneBuilder::new(
                project.canvas.width.max(1),
                project.canvas.height.max(1),
            ));
        }
        Ok(())
    }

    fn dispose(&mut self) {
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.dispose();
        }
        self.reader = None;
        self.target = None;
    }
}

pub(crate) fn zoom_plan(project: &Project) -> ZoomPlan {
    ZoomPlan {
        default_effect: project.zoom_effect(),
        segments: project.zooms.clone().unwrap_or_default(),
        keyframes: Vec::new(),
        duration: project.duration(),
        cursor: CursorPath::default(),
    }
}

fn render_error(error: RenderError) -> String {
    error.to_string()
}

/// The target format Rune's surface imports on every platform.
///
/// The compositor works in display-encoded (sRGB-ish) values, so the target must stay
/// **non-sRGB**: an `*Srgb` target would gamma-encode the already-encoded scene, which is what
/// made previews look pale and washed out. `Bgra8Unorm` also matches Rune's `Format::Bgra`
/// bytes one-to-one.
fn rune_image_format() -> rune::wgpu::TextureFormat {
    rune::wgpu::TextureFormat::Bgra8Unorm
}

/// One prepared preview frame, owned by the renderer between prepare and draw.
///
/// Pixels are shared with the media engine's cache, so keeping a frame between ticks never
/// copies a 1080p buffer or blocks on a decode.
struct PreparedFrame {
    width: u32,
    height: u32,
    timestamp: f64,
    pixels: Arc<FramePixels>,
}

/// The preview's frame source: real media through the media engine, demo
/// fixtures for resume-clip placeholders.
///
/// [`CombinedSource::prepare_scene`] asks the engine for the current frame without blocking. The
/// engine returns the latest decoded RGBA frame (or `None` before the first one) and schedules
/// decoding on its own pump, so the render thread never waits on FFmpeg.
/// How long a paused preview keeps asking for a pending frame before it
/// stops. Without this bound a frame that never lands (`Ok(None)` forever,
/// e.g. a missing/damaged asset) kept `animating()` true: a 60 fps redraw
/// plus ~4 FFmpeg seeks/sec for the whole session, burning CPU while paused.
///
/// The bound applies only once a picture is already on screen (chasing the
/// exact frame for the playhead). While *no* frame for a wanted asset has
/// landed yet, the wait is unbounded: a first decode — decoder thread spawn,
/// container open, keyframe seek — legitimately outlives 1 s on a cold cache,
/// and expiring there left a freshly imported clip blank at t=0 until Play
/// happened to move the playhead (the deadline permanently disarmed the
/// pending key). A decode that can never land does not spin either: the
/// engine surfaces it as an error and `prepare` stops reporting pending.
const PENDING_FRAME_DEADLINE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct CombinedSource {
    engine: Option<Arc<MediaEngine>>,
    demo: Option<DemoFrameSource>,
    demo_ready: bool,
    frames: HashMap<AssetId, PreparedFrame>,
    wanted: std::collections::HashSet<AssetId>,
    pending_frames: bool,
    /// `(asset, source_time_ms)` pairs the current pending wait belongs to.
    /// A seek/scrub changes the key and restarts the deadline.
    pending_key: Option<Vec<(AssetId, i64)>>,
    /// When the current pending wait started (see [`PENDING_FRAME_DEADLINE`]).
    pending_since: Option<Instant>,
    /// Last decode failure, phrased for the preview status line. Cleared by
    /// the next successful frame so a transient error does not stick.
    decode_error: Option<String>,
}

impl CombinedSource {
    pub(crate) fn set_engine(&mut self, engine: Option<Arc<MediaEngine>>) {
        self.engine = engine;
    }

    pub(crate) fn clear_frames(&mut self) {
        self.frames.clear();
        self.pending_since = None;
        self.pending_key = None;
        self.decode_error = None;
    }

    /// Rebuilds the procedural demo fixtures for a new project.
    pub(crate) fn reset_demo(&mut self, project: &Arc<Project>) {
        self.demo = Some(DemoFrameSource::new(project));
        self.demo_ready = true;
        self.frames.clear();
        self.pending_since = None;
        self.pending_key = None;
        self.decode_error = None;
    }

    /// Updates the demo fixtures when an existing project's clips change.
    pub(crate) fn update_demo(&mut self, project: &Arc<Project>) {
        if let Some(demo) = self.demo.as_mut() {
            demo.update(project);
        }
        self.frames.clear();
    }

    /// Whether a wanted asset that the engine knows is registered still has no prepared
    /// frame at all — i.e. the layer is blank and its first decode is in flight (or has
    /// yet to surface). Unregistered assets do not count: project registration landing is
    /// bounded by [`PENDING_FRAME_DEADLINE`] like any other wait, so a clip pointing at a
    /// file that was never registered cannot spin the paused preview forever.
    fn waiting_for_first_frame(&self) -> bool {
        let Some(engine) = self.engine.as_ref() else {
            return false;
        };
        self.wanted
            .iter()
            .any(|asset| !self.frames.contains_key(asset) && engine.asset_metadata(asset).is_some())
    }

    pub(crate) fn has_pending_frames(&self) -> bool {
        if !self.pending_frames {
            return false;
        }
        // First frames outlive the deadline (see `PENDING_FRAME_DEADLINE`): expiring the
        // wait while the layer is still blank left the preview permanently empty until
        // the playhead moved.
        if self.waiting_for_first_frame() {
            return true;
        }
        // Bounded wait: once the deadline for this (asset, time) request
        // expires, stop reporting pending so `animating()` goes false and
        // the paused preview stops redrawing/seeking at display rate. A
        // seek changes `pending_key` in `prepare_scene` and rearms it.
        self.pending_since
            .is_none_or(|since| since.elapsed() < PENDING_FRAME_DEADLINE)
    }

    /// The last decode failure, already phrased for a status line.
    pub(crate) fn decode_error(&self) -> Option<&str> {
        self.decode_error.as_deref()
    }

    pub(crate) fn prepare_scene(&mut self, scene: &ezdit_scene::Scene) {
        // Keep the cache to the current frame's layers; a scrub session would otherwise grow it
        // without bound.
        self.pending_frames = false;
        self.wanted.clear();
        if let Some(asset) = scene.background.asset_id.as_ref() {
            self.wanted.insert(asset.clone());
        }
        for layer in scene.active_layers() {
            self.wanted.insert(layer.asset_id.clone());
        }
        self.frames.retain(|asset, _| self.wanted.contains(asset));

        // Restart the pending deadline whenever the requested frames change
        // (seek, scrub, scene cut); a paused playhead keeps the same key, so
        // its wait is bounded by PENDING_FRAME_DEADLINE.
        let mut key: Vec<(AssetId, i64)> = Vec::new();
        if let Some(asset) = scene.background.asset_id.as_ref() {
            key.push((
                asset.clone(),
                (scene.background.source_time * 1000.0) as i64,
            ));
        }
        for layer in scene.active_layers() {
            key.push((layer.asset_id.clone(), (layer.source_time * 1000.0) as i64));
        }
        if self.pending_key.as_ref() != Some(&key) {
            self.pending_key = Some(key);
            self.pending_since = None;
        }

        if let Some(asset) = scene.background.asset_id.as_ref() {
            self.prepare(asset, scene.background.source_time);
        }
        for layer in scene.active_layers() {
            self.prepare(&layer.asset_id, layer.source_time);
        }

        if self.pending_frames {
            let elapsed = {
                let since = self.pending_since.get_or_insert_with(Instant::now);
                since.elapsed()
            };
            // The deadline bounds only the chase for a fresher frame once a picture is
            // on screen; a layer with no frame at all keeps waiting for its first decode
            // (or the error that replaces it).
            if elapsed >= PENDING_FRAME_DEADLINE && !self.waiting_for_first_frame() {
                self.pending_frames = false;
            }
        } else {
            self.pending_since = None;
        }
    }

    fn prepare(&mut self, asset: &AssetId, source_time: f64) {
        // Real media first: anything the engine has registered decodes in the background.
        if let Some(engine) = self.engine.as_ref()
            && engine.asset_metadata(asset).is_some()
        {
            match engine.preview_frame(asset, source_time) {
                Ok(Some(lease)) if lease.timestamp > source_time + 1e-3 => {
                    // A frame from *after* the playhead (e.g. the frame left over from before a
                    // seek backwards while the exact frame is still decoding) must not be shown:
                    // keeping it froze the layer on the pre-seek picture until playback reached
                    // it again. Drop it and let the pending decode land instead.
                    self.frames.remove(asset);
                    self.pending_frames = true;
                }
                Ok(Some(lease)) => {
                    self.decode_error = None;
                    if !lease.exact {
                        self.pending_frames = true;
                    }
                    let (width, height) = lease.size();
                    let replace = self.frames.get(asset).is_none_or(|existing| {
                        (existing.timestamp - lease.timestamp).abs() > 1e-6
                            || existing.width != width
                            || existing.height != height
                    });
                    if replace {
                        self.frames.insert(
                            asset.clone(),
                            PreparedFrame {
                                width,
                                height,
                                timestamp: lease.timestamp,
                                pixels: Arc::clone(&lease.pixels),
                            },
                        );
                    }
                }
                Ok(None) => {
                    self.pending_frames = true;
                    // No frame at or before the playhead yet: a prepared frame from later in
                    // the file (left over from before a seek backwards) would freeze the layer
                    // on the pre-seek picture, so drop it until the decode lands.
                    if self
                        .frames
                        .get(asset)
                        .is_some_and(|existing| existing.timestamp > source_time + 1e-3)
                    {
                        self.frames.remove(asset);
                    }
                }
                Err(error) => {
                    // Never swallow a decode failure silently: it used to
                    // leave a black frame with no explanation. Surface it
                    // (the GPU compositor mirrors it into `preview.status`)
                    // and do not mark pending — a missing/damaged asset will
                    // not heal by redrawing at 60 fps.
                    tracing::warn!(asset = %asset, %error, "preview frame decode failed");
                    let message = format!(
                        "Could not show {asset}: {error}. The clip may be missing or damaged."
                    );
                    if self.decode_error.as_deref() != Some(message.as_str()) {
                        self.decode_error = Some(message);
                    }
                }
            }
            return;
        }
        // Demo clips (no mediaId) keep their procedural fixtures.
        if self.frames.contains_key(asset) {
            return;
        }
        if let Some(demo) = self.demo.as_ref()
            && let Some(frame) = demo.get_frame(asset)
        {
            self.frames.insert(
                asset.clone(),
                PreparedFrame {
                    width: frame.width,
                    height: frame.height,
                    timestamp: 0.0,
                    pixels: Arc::new(FramePixels::Rgba8 {
                        width: frame.width,
                        height: frame.height,
                        pixels: frame.pixels.clone(),
                    }),
                },
            );
            return;
        }
        // Neither registered with the engine (yet) nor fixture-backed: keep the preview
        // polling within the pending deadline so late project registration (opened or
        // recorded projects register assets on a worker) is picked up and its first
        // frame kicked off, instead of the layer staying blank until Play. The deadline
        // still bounds a clip whose file was never registered at all.
        self.pending_frames = true;
    }
}

impl FrameSource for CombinedSource {
    fn frame<'a>(&'a self, asset: &AssetId, source_time: f64) -> Option<FrameRef<'a>> {
        let _ = source_time;
        let prepared = self.frames.get(asset)?;
        match prepared.pixels.as_ref() {
            FramePixels::Rgba8 {
                width,
                height,
                pixels,
            } => Some(FrameRef::rgba(pixels, *width, *height)),
            FramePixels::Nv12 {
                width,
                height,
                y,
                uv,
            } => Some(FrameRef::nv12(y, uv, *width, *height)),
        }
    }

    fn frame_key(&self, asset: &AssetId, source_time: f64) -> Option<u64> {
        let _ = source_time;
        let prepared = self.frames.get(asset)?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        asset.hash(&mut hasher);
        prepared.timestamp.to_bits().hash(&mut hasher);
        prepared.width.hash(&mut hasher);
        prepared.height.hash(&mut hasher);
        Some(hasher.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_model::{ClipId, ClipKind, ProjectId, Store};
    use rune::native_surface::Format;

    fn store() -> Store {
        let mut project = Project::blank(ProjectId::from("preview-test"), "Preview test");
        project.tracks = vec![ezdit_model::Track {
            id: ezdit_model::TrackId::from("track-screen"),
            kind: ezdit_model::TrackKind::Video,
            name: "Screen".to_string(),
            muted: false,
            locked: false,
            clips: vec![ezdit_model::Clip {
                id: ClipId::from("clip-screen"),
                name: "Screen".to_string(),
                kind: ClipKind::Screen,
                start: 0.0,
                duration: 4.0,
                source_in: 0.0,
                media_id: None,
                transform: ezdit_model::Transform {
                    x: 160.0,
                    y: 90.0,
                    width: 1600.0,
                    height: 900.0,
                    ..ezdit_model::Transform::default()
                },
                keyframes: Default::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: Default::default(),
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Default::default(),
            }],
            extra: Default::default(),
        }];
        Store::new(project)
    }

    #[test]
    fn a_pending_first_frame_outlives_the_stale_frame_deadline() {
        // Regression: the 1 s pending deadline permanently disarmed the wait for a first
        // frame that decoded slower than 1 s, leaving a freshly imported clip blank at
        // t=0 until Play moved the playhead. While no frame for a registered asset has
        // landed, pending must survive the deadline; once a picture is on screen, the
        // deadline bounds only the chase for the exact frame.
        use ezdit_model::{AssetMetadata, MediaKind};

        let engine = Arc::new(MediaEngine::new(ezdit_media::MediaEngineOptions::default()));
        let asset = AssetId::from("asset-pending");
        engine
            .register(
                asset.clone(),
                "/tmp/ezdit-never-decoded.mp4",
                AssetMetadata {
                    kind: MediaKind::Video,
                    duration: 4.0,
                    width: 640,
                    height: 360,
                    fps: Some(30.0),
                    video_codec: Some("h264".to_owned()),
                    audio_codec: None,
                    has_video: true,
                    has_audio: false,
                    rotation: 0,
                    sample_rate: None,
                    channels: None,
                    bitrate: None,
                    file_size: 0,
                    mime_type: "video/mp4".to_owned(),
                },
            )
            .expect("register pending asset");

        let mut source = CombinedSource::default();
        source.set_engine(Some(engine));
        source.wanted.insert(asset.clone());
        source.pending_frames = true;
        source.pending_since = Some(
            Instant::now()
                .checked_sub(Duration::from_secs(10))
                .expect("ten seconds ago"),
        );
        assert!(
            source.has_pending_frames(),
            "a registered asset with no frame yet keeps waiting past the deadline"
        );

        source.frames.insert(
            asset,
            PreparedFrame {
                width: 2,
                height: 2,
                timestamp: 0.0,
                pixels: Arc::new(FramePixels::Rgba8 {
                    width: 2,
                    height: 2,
                    pixels: vec![0; 16],
                }),
            },
        );
        assert!(
            !source.has_pending_frames(),
            "with a frame on screen the deadline bounds the exact-frame chase"
        );
    }

    #[test]
    fn renders_a_demo_frame_onto_the_surface() {
        let store = store();
        let project = Arc::new(store.project().clone());
        let surface = rune::NativeSurface::new();
        let mut renderer = PreviewRenderer::new();
        let millis = renderer
            .render(&project, 0.0, [640, 360], None, &surface)
            .expect("the demo scene renders");
        assert!(millis.is_finite());
        assert!(renderer.ready());
        assert!(renderer.error.is_none());
        let latest = surface.latest().expect("a frame was presented");
        assert_eq!(latest.format, Format::Bgra);
        assert!(latest.size[0] >= 640);
    }

    #[test]
    fn solid_background_keeps_exact_bgra_channels() {
        let mut project = Project::blank(ProjectId::from("colour"), "Colour");
        project.tracks.clear();
        project.background.kind = ezdit_model::BackgroundType::Color;
        project.background.from = "#336699".to_string();
        let project = Arc::new(project);
        let surface = rune::NativeSurface::new();
        let mut renderer = PreviewRenderer::new();
        renderer
            .render(&project, 0.0, [64, 64], None, &surface)
            .expect("a solid background renders");

        let latest = surface.latest().expect("a frame was presented");
        assert_eq!(latest.format, Format::Bgra);
        let bytes = renderer.last_bgra().expect("the frame was read back");
        let centre = (32 * 64 + 32) * 4;
        // #336699 is R=0x33 G=0x66 B=0x99. A non-sRGB target leaves the display-encoded
        // values untouched, so the byte order in memory is exactly BGRA.
        assert_eq!(&bytes[centre..centre + 4], [0x99, 0x66, 0x33, 0xff]);
    }

    #[test]
    fn submit_never_blocks_and_presents_when_ready() {
        let store = store();
        let project = Arc::new(store.project().clone());
        let surface = rune::NativeSurface::new();
        let mut renderer = PreviewRenderer::new();
        renderer
            .submit(&project, 0.0, [320, 180], None)
            .expect("the job is posted");
        assert!(renderer.busy(), "the worker still owns a frame");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !renderer.present(&surface).expect("presenting works") {
            assert!(
                Instant::now() < deadline,
                "the worker never delivered a frame"
            );
            std::thread::yield_now();
        }
        assert!(!renderer.busy());
        assert_eq!(renderer.frames, 1);
    }

    #[test]
    fn demo_scene_renders_at_sixty_fps_on_average() {
        let store = store();
        let project = Arc::new(store.project().clone());
        let surface = rune::NativeSurface::new();
        let mut renderer = PreviewRenderer::new();
        let software = software_adapter();
        // Warm up shader compilation and texture uploads.
        for step in 0..3 {
            renderer
                .render(
                    &project,
                    f64::from(step) * 0.016,
                    [960, 540],
                    None,
                    &surface,
                )
                .expect("warm-up frame");
        }
        let frames = 24;
        let started = Instant::now();
        for step in 0..frames {
            renderer
                .render(
                    &project,
                    f64::from(step) * 1.0 / 60.0,
                    [960, 540],
                    None,
                    &surface,
                )
                .expect("steady frame");
        }
        let average = started.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
        // Debug builds run the compositor unoptimised; the release budget is the card's 16.6 ms.
        // A CPU rasteriser (WARP on Windows CI, lavapipe/SwiftShader elsewhere) has no frame-rate
        // contract at all and runs at a few hundred milliseconds per frame, so it only gets a
        // runaway-regression guard; the real 60 fps budget stays on hardware adapters.
        let budget = if software {
            1000.0
        } else if cfg!(debug_assertions) {
            60.0
        } else {
            16.6
        };
        assert!(
            average < budget,
            "average frame took {average:.2} ms, budget {budget:.1} ms (software adapter: {software})"
        );
    }

    /// Whether [`PreviewRenderer`]'s worker will pick a CPU adapter.
    ///
    /// The worker uses [`GpuContext::new`] and only falls back to `new_software` when that fails,
    /// so probing the same constructor reports the adapter the measurement actually runs on.
    /// [`GpuContext::summary`] ends with `", Cpu)"` for software device types.
    fn software_adapter() -> bool {
        GpuContext::new().map_or(true, |gpu| gpu.summary.ends_with(", Cpu)"))
    }

    #[test]
    #[ignore = "real 1080p60 end-to-end preview benchmark against /tmp/test_1080p60.mp4"]
    fn bench_1080p60_compositor_playback() {
        let path = std::path::Path::new("/tmp/test_1080p60.mp4");
        if !path.is_file() {
            eprintln!("missing /tmp/test_1080p60.mp4");
            return;
        }
        let engine = Arc::new(ezdit_media::MediaEngine::new(
            ezdit_media::MediaEngineOptions::default(),
        ));
        let (asset_id, meta) = engine.import(path).expect("import 1080p60");

        let mut project = Project::blank(ProjectId::from("bench"), "Bench");
        project.tracks = vec![ezdit_model::Track {
            id: ezdit_model::TrackId::from("track-screen"),
            kind: ezdit_model::TrackKind::Video,
            name: "Screen".to_string(),
            muted: false,
            locked: false,
            clips: vec![ezdit_model::Clip {
                id: ClipId::from("clip-screen"),
                name: "Screen".to_string(),
                kind: ClipKind::Screen,
                start: 0.0,
                duration: meta.duration,
                source_in: 0.0,
                media_id: Some(asset_id.clone()),
                transform: ezdit_model::Transform {
                    x: 0.0,
                    y: 0.0,
                    width: 1920.0,
                    height: 1080.0,
                    ..ezdit_model::Transform::default()
                },
                keyframes: Default::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: Default::default(),
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Default::default(),
            }],
            extra: Default::default(),
        }];
        let project = Arc::new(project);

        let gpu = match GpuContext::new() {
            Ok(gpu) => gpu,
            Err(_) => GpuContext::new_software().expect("software gpu"),
        };
        eprintln!("GPU adapter: {}", gpu.summary);
        let (device, queue) = gpu.parts();
        let mut compositor = Compositor::new(device.clone(), queue);
        let target =
            OffscreenTarget::new(&device, 1280, 720, rune::wgpu::TextureFormat::Rgba8Unorm)
                .expect("target");
        let mut builder = SceneBuilder::new(1920, 1080);
        let mut source = CombinedSource::default();
        source.set_engine(Some(Arc::clone(&engine)));

        let viewport = Viewport {
            offset_x: 0.0,
            offset_y: 0.0,
            scale: 1280.0 / 1920.0,
        };
        let overlays = Overlays {
            captions: &project.captions,
            caption_theme: CaptionTheme::default(),
            keystrokes: project.keystrokes.as_deref().unwrap_or(&[]),
            keystroke_style: project.keystroke_style.as_ref(),
            blurs: project.blurs.as_deref().unwrap_or(&[]),
            canvas_width: 1920.0,
            canvas_height: 1080.0,
        };
        let options = RenderOptions {
            viewport: Some(viewport),
            captions: true,
            keystrokes: true,
            overlays: Some(&overlays),
            fps: 60.0,
            ..RenderOptions::default()
        };

        // Warm up GPU pipelines
        let scene0 = builder.build(&project, 0.0, &BuildSceneOptions::default());
        source.prepare_scene(scene0);
        compositor
            .render(scene0, &source, &options, &target.render_target())
            .expect("warmup");

        let frames = 120usize;
        let dt = 1.0 / 60.0;
        let mut prepare_ms = Vec::with_capacity(frames);
        let mut render_ms = Vec::with_capacity(frames);
        let mut total_ms = Vec::with_capacity(frames);
        let mut unique_frames = std::collections::HashSet::new();

        let wall_start = Instant::now();
        for i in 0..frames {
            let target_wall = wall_start + Duration::from_secs_f64(i as f64 * dt);
            let now = Instant::now();
            if target_wall > now {
                std::thread::sleep(target_wall - now);
            }
            let t = 0.5 + i as f64 * dt;
            let t0 = Instant::now();
            let scene = builder.build(&project, t, &BuildSceneOptions::default());
            source.prepare_scene(scene);
            let t_prep = t0.elapsed().as_secs_f64() * 1000.0;
            if let Some(key) = source.frame_key(&asset_id, t) {
                unique_frames.insert(key);
            }
            let t1 = Instant::now();
            compositor
                .render(scene, &source, &options, &target.render_target())
                .expect("render");
            let t_ren = t1.elapsed().as_secs_f64() * 1000.0;
            prepare_ms.push(t_prep);
            render_ms.push(t_ren);
            total_ms.push(t_prep + t_ren);
        }
        prepare_ms.sort_by(f64::total_cmp);
        render_ms.sort_by(f64::total_cmp);
        total_ms.sort_by(f64::total_cmp);
        let avg_prep = prepare_ms.iter().sum::<f64>() / frames as f64;
        let avg_ren = render_ms.iter().sum::<f64>() / frames as f64;
        let avg_tot = total_ms.iter().sum::<f64>() / frames as f64;
        let p95_tot = total_ms[(frames as f64 * 0.95) as usize];
        let max_tot = total_ms.last().copied().unwrap_or(0.0);
        eprintln!(
            "BENCH 1080p60 compositor (from t=0.5s): frames={frames} unique_frames={} prep_avg={avg_prep:.3}ms render_avg={avg_ren:.3}ms total_avg={avg_tot:.3}ms p95={p95_tot:.3}ms max={max_tot:.3}ms",
            unique_frames.len()
        );
    }
}
