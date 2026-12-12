//! Zero-copy preview compositor.
//!
//! Rune presents the window on its own `wgpu` device. The old preview created a second device
//! (often the discrete GPU while Rune ran on the integrated one), read every composited frame
//! back to the CPU and uploaded it again: an 8 MB PCIe round trip per frame. This compositor
//! renders `ezdit_render::Compositor` straight onto Rune's device, into a texture sized to the
//! preview slot, and blits it inside Rune's own frame.
//!
//! The preview stage reserves a slot with [`PREVIEW_MARK`]; [`PreviewCompositor`] finds it in
//! `Frame::effect_slot`, renders the scene offscreen and draws a fullscreen triangle into the
//! slot's viewport. No readback, no second `wgpu::Device`, no cross-GPU copy.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ezdit_autoedit::{
    CameraState, CursorOptions, CursorOverlay, CursorOverlayOptions, CursorOverlaySample,
    CursorPath, ZoomPlan, build_cursor_path, camera_at,
};
use ezdit_core::{AssetId, ClipId, TelemetryTrack, Viewport};
use ezdit_media::MediaEngine;
use ezdit_ml::ProjectMattes;
use ezdit_model::{Clip, ClipKind, CursorStyle, Project, timeline_to_source};
use ezdit_render::{
    CaptionTheme, Compositor, FrameSource, OffscreenTarget, Overlays, RenderOptions, RenderTarget,
};
use ezdit_scene::{BuildSceneOptions, Camera, RenderCursor, SceneBuilder, ZoomSpotlightSample};
use ezdit_storage::{BundlePaths, load_telemetry, parse_telemetry};
use rune::compose::{Compositor as RuneCompositor, DeviceKey, Frame};
use rune::render::EffectSite;
use rune::wgpu;

use crate::app::App;
use crate::preview::render::{CombinedSource, zoom_plan};
use crate::preview::viewport::cap_for_playback;

/// `El::effect` tag of the preview stage's canvas slot.
pub const PREVIEW_MARK: u32 = 0xE2D1_0001;

/// One frame's visual inputs, compared to skip redundant GPU passes.
///
/// Keyed on the project revision, presentation time quantized to milliseconds, the actual
/// render size and viewport, the decoded frame keys of every visible layer (so a late exact
/// frame re-renders while an unchanged frame does not), and quantized camera / spotlight /
/// cursor / caption state. A 120/144 Hz repaint or paused frame whose inputs all match simply
/// blits the cached composite target.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameSignature {
    project: usize,
    time_ms: i64,
    width: u32,
    height: u32,
    viewport: Option<[u64; 3]>,
    frames: u64,
    camera: [i64; 6],
    spotlight: [i64; 5],
    motion_blur: i64,
    blackout: i64,
    cursor: u64,
    /// Overlay digest ([`overlay_hash`]): captions (style incl. margin and
    /// placement), keystroke style/chips and blur blocks at this time.
    overlays: u64,
    /// Matte cache revision: a newly prepared segmentation must invalidate
    /// the cached composite or the paused preview never shows the blur.
    mattes: u64,
}

fn mix(mut hash: u64, value: u64) -> u64 {
    hash ^= value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    hash = hash.rotate_left(27).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash ^= hash >> 29;
    hash
}

fn quantize(value: f64, factor: f64) -> i64 {
    if value.is_finite() {
        (value * factor).round() as i64
    } else {
        0
    }
}

fn hash_asset_id(asset: &AssetId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    asset.hash(&mut hasher);
    hasher.finish()
}

/// Digest of everything the overlay passes paint at `time`: every caption
/// (text, timing, full style — including space-from-border — and drag
/// placement, via the caption pass's own fingerprint), the keystroke overlay
/// style (position, size, opacity, space-from-border) and chips, and the
/// blur blocks.
///
/// This is the paused-preview repaint oracle: the project `Arc` pointer is
/// not a revision (a sole-owner edit mutates it in place), so both the
/// quick gate in `render` and the full [`FrameSignature`] key on this digest
/// plus the playhead time. A margin-only drag changes the digest even though
/// neither the pointer nor the time moved.
fn overlay_hash(project: &Project, time: f64) -> u64 {
    let mut hash = 0u64;
    hash = mix(hash, u64::from(project.canvas.width.max(1)));
    hash = mix(hash, u64::from(project.canvas.height.max(1)));
    for caption in &project.captions {
        if time < caption.start || time >= caption.end {
            continue;
        }
        let word = ezdit_scene::active_word_index(caption, time);
        hash = mix(
            hash,
            ezdit_render::caption_pass::caption_fingerprint(caption, word),
        );
        let fade = quantize(ezdit_scene::caption_fade_alpha(caption, time, 0.12), 32.0);
        hash = mix(hash, fade as u64 ^ 0x4341_5054);
    }
    match &project.keystroke_style {
        Some(style) => {
            hash = mix(hash, style.enabled as u64 ^ 0x4b49_5953);
            hash = mix(hash, style.position.index9() as u64);
            hash = mix(hash, quantize(style.size, 1000.0) as u64);
            hash = mix(hash, quantize(style.opacity, 1000.0) as u64);
            hash = mix(hash, quantize(style.margin_value(), 1000.0) as u64);
        }
        None => hash = mix(hash, 0x4b49_5953),
    }
    if let Some(chips) = project.keystrokes.as_deref() {
        for chip in chips {
            if time < chip.start || time >= chip.end {
                continue;
            }
            hash = mix(hash, ezdit_render::keystroke_pass::chip_fingerprint(chip));
        }
    }
    if let Some(blurs) = project.blurs.as_deref() {
        for block in blurs {
            use std::hash::{Hash, Hasher};
            hash = mix(hash, quantize(block.start, 1000.0) as u64);
            hash = mix(hash, quantize(block.duration, 1000.0) as u64);
            hash = mix(hash, quantize(block.x, 1000.0) as u64);
            hash = mix(hash, quantize(block.y, 1000.0) as u64);
            hash = mix(hash, quantize(block.width, 1000.0) as u64);
            hash = mix(hash, quantize(block.height, 1000.0) as u64);
            hash = mix(hash, quantize(block.rotation, 1000.0) as u64);
            hash = mix(hash, quantize(block.strength, 1000.0) as u64);
            hash = mix(hash, quantize(block.feather, 1000.0) as u64);
            hash = mix(
                hash,
                block.radius.map_or(0, |radius| quantize(radius, 1000.0)) as u64,
            );
            hash = mix(
                hash,
                block.fade.map_or(0, |fade| quantize(fade, 1000.0)) as u64,
            );
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            std::mem::discriminant(&block.follow).hash(&mut hasher);
            hash = mix(hash, hasher.finish());
        }
    }
    hash
}

struct CachedCursorOverlay {
    asset_id: AssetId,
    style: CursorStyle,
    size: f64,
    overlay: CursorOverlay,
}

#[derive(Default)]
struct PreviewCursorState {
    telemetry: HashMap<AssetId, Option<TelemetryTrack>>,
    overlays: HashMap<ClipId, CachedCursorOverlay>,
}

impl PreviewCursorState {
    fn load_telemetry(
        &mut self,
        asset_id: &AssetId,
        project: &Project,
        engine: Option<&MediaEngine>,
    ) -> Option<&TelemetryTrack> {
        if !self.telemetry.contains_key(asset_id) {
            let loaded = find_telemetry(asset_id, project, engine);
            self.telemetry.insert(asset_id.clone(), loaded);
        }
        self.telemetry.get(asset_id).and_then(Option::as_ref)
    }

    fn clear(&mut self) {
        self.telemetry.clear();
        self.overlays.clear();
    }

    fn cursor_path_for_project(
        &mut self,
        project: &Project,
        engine: Option<&MediaEngine>,
    ) -> CursorPath {
        for track in &project.tracks {
            for clip in &track.clips {
                if clip.kind == ClipKind::Screen
                    && clip.effects.cursor_visible()
                    && let Some(asset_id) = clip.media_id.as_ref()
                    && let Some(telemetry) = self.load_telemetry(asset_id, project, engine)
                {
                    return build_cursor_path(telemetry, &CursorOptions::default());
                }
            }
        }
        CursorPath::default()
    }

    fn sample_for_project(
        &mut self,
        project: &Project,
        time: f64,
        engine: Option<&MediaEngine>,
    ) -> Option<RenderCursor> {
        let clip = active_screen_cursor_clip(project, time)?;
        let asset_id = clip.media_id.as_ref()?;
        let style = clip.effects.cursor_style.unwrap_or_default();
        let size = clip.effects.cursor_size.unwrap_or(1.0);

        let needs_rebuild = self.overlays.get(&clip.id).is_none_or(|cached| {
            &cached.asset_id != asset_id
                || cached.style != style
                || (cached.size - size).abs() > 1e-6
        });
        if needs_rebuild {
            let telemetry = self.load_telemetry(asset_id, project, engine)?.clone();
            let options = CursorOverlayOptions {
                style,
                size,
                clip_id: Some(clip.id.clone()),
                ..CursorOverlayOptions::default()
            };
            let overlay = CursorOverlay::new(&telemetry, &options);
            self.overlays.insert(
                clip.id.clone(),
                CachedCursorOverlay {
                    asset_id: asset_id.clone(),
                    style,
                    size,
                    overlay,
                },
            );
        }

        let source_time = timeline_to_source(clip, time);
        let cached = self.overlays.get_mut(&clip.id)?;
        let sample = cached.overlay.sample(source_time);
        Some(to_render_cursor(sample))
    }
}

fn active_screen_cursor_clip(project: &Project, time: f64) -> Option<&Clip> {
    project
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .find(|clip| {
            clip.kind == ClipKind::Screen
                && clip.effects.cursor_visible()
                && time >= clip.start
                && time < clip.start + clip.duration
        })
}

fn to_render_cursor(sample: &CursorOverlaySample) -> RenderCursor {
    RenderCursor {
        x: sample.x,
        y: sample.y,
        clip_id: sample.clip_id.clone(),
        force: false,
        visible: sample.visible,
        opacity: sample.opacity,
        style: sample.style,
        shape: sample.shape,
        size: sample.size,
        blur_active: sample.blur_active,
        blur_angle: sample.blur_angle,
        blur_strength: sample.blur_strength,
        blur_length: sample.blur_length,
        ripple_active: sample.ripple_active,
        ripple_x: sample.ripple_x,
        ripple_y: sample.ripple_y,
        ripple_progress: sample.ripple_progress,
        ripple_opacity: sample.ripple_opacity,
    }
}

fn find_telemetry(
    asset_id: &AssetId,
    project: &Project,
    engine: Option<&MediaEngine>,
) -> Option<TelemetryTrack> {
    let media_path = engine
        .and_then(|eng| eng.asset_path(asset_id))
        .or_else(|| {
            project
                .assets
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .find(|asset| &asset.id == asset_id)
                .and_then(|asset| asset.abs_path.as_ref().map(PathBuf::from))
        })?;

    load_telemetry_near_media(&media_path, asset_id)
}

fn load_telemetry_near_media(media_path: &Path, asset_id: &AssetId) -> Option<TelemetryTrack> {
    // Standard bundle layout: <bundle>/media/<file> -> <bundle>/telemetry/<assetId>.json
    if let Some(media_dir) = media_path.parent() {
        if let Some(bundle_root) = media_dir.parent()
            && let Ok(track) = load_telemetry(&BundlePaths::new(bundle_root), asset_id)
        {
            return Some(track);
        }
        if let Ok(track) = load_telemetry(&BundlePaths::new(media_dir), asset_id) {
            return Some(track);
        }
        let sibling = media_dir.join(format!("{}.json", asset_id.as_str()));
        if sibling.is_file()
            && let Ok(bytes) = std::fs::read(&sibling)
            && let Ok(track) = parse_telemetry(&bytes)
        {
            return Some(track);
        }
        // Takes whose sidecar lives next to the media as `<session>-telemetry.json`
        // (the capture session's own naming) never matched the canonical paths above.
        for candidate in telemetry_sibling_candidates(media_path, asset_id) {
            if candidate.is_file()
                && let Ok(bytes) = std::fs::read(&candidate)
                && let Ok(track) = parse_telemetry(&bytes)
            {
                return Some(track);
            }
        }
    }
    None
}

/// Sidecar filenames next to a media file, most specific first.
///
/// The screen asset of a take is `<session>-screen` while its telemetry file is
/// `<session>-telemetry.json`, so the asset suffix is stripped before appending.
fn telemetry_sibling_candidates(media_path: &Path, asset_id: &AssetId) -> Vec<PathBuf> {
    let Some(media_dir) = media_path.parent() else {
        return Vec::new();
    };
    let strip_kind = |name: &str| -> String {
        for suffix in ["-screen", "-webcam"] {
            if let Some(base) = name.strip_suffix(suffix) {
                return base.to_owned();
            }
        }
        name.to_owned()
    };
    let file_stem = media_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push = |base: String| {
        if !base.is_empty() {
            let path = media_dir.join(format!("{base}-telemetry.json"));
            if !candidates.contains(&path) {
                candidates.push(path);
            }
        }
    };
    push(strip_kind(&file_stem));
    push(strip_kind(asset_id.as_str()));
    push(file_stem);
    push(asset_id.as_str().to_owned());
    candidates
}

/// Rune compositor that draws the editor preview with `ezdit-render`.
pub struct PreviewCompositor {
    device_key: Option<DeviceKey>,
    compositor: Option<Compositor>,
    scene: Option<SceneBuilder>,
    scene_size: (u32, u32),
    source: CombinedSource,
    target: Option<OffscreenTarget>,
    blit: Option<Blit>,
    bind_group: Option<wgpu::BindGroup>,
    zoom_plan: ZoomPlan,
    camera_state: CameraState,
    cursor_state: PreviewCursorState,
    project_epoch: Option<usize>,
    signature: Option<FrameSignature>,
    size: (u32, u32),
    playing: bool,
    /// Whether the frame source still owes a decoded frame for the current scene.
    ///
    /// The source owns the pending policy (see `render.rs`): it reports pending until a
    /// first frame lands or a decode error surfaces, and bounds only the chase for a
    /// fresher frame once a picture is on screen. This compositor used to impose its own
    /// 1 s expiry on top, which permanently disarmed the redraw gate for a first frame
    /// that decoded slower than that — blank at t=0 until Play moved the playhead.
    pending_frames: bool,
    drew: bool,
    /// Whether the last `render_scene` actually ran the GPU passes (vs. blitting the cache).
    performed_render: bool,
    /// Adaptive playback resolution scale, stepped by `next_render_scale` on slow frames.
    render_scale: f64,
    scale_ema_ms: f64,
    frames_since_scale: u32,
}

impl PreviewCompositor {
    /// Creates an empty compositor; GPU resources are built on the first frame.
    #[must_use]
    pub fn new() -> Self {
        Self {
            device_key: None,
            compositor: None,
            scene: None,
            scene_size: (0, 0),
            source: CombinedSource::default(),
            target: None,
            blit: None,
            bind_group: None,
            zoom_plan: ZoomPlan {
                default_effect: ezdit_model::ZoomEffect::Classic,
                segments: Vec::new(),
                keyframes: Vec::new(),
                duration: 0.0,
                cursor: Default::default(),
            },
            camera_state: CameraState::default(),
            cursor_state: PreviewCursorState::default(),
            project_epoch: None,
            signature: None,
            size: (0, 0),
            playing: false,
            pending_frames: false,
            drew: false,
            performed_render: false,
            render_scale: 1.0,
            scale_ema_ms: 0.0,
            frames_since_scale: 0,
        }
    }

    fn drop_gpu(&mut self) {
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.dispose();
        }
        self.compositor = None;
        self.scene = None;
        self.scene_size = (0, 0);
        self.source.clear_frames();
        self.pending_frames = false;
        self.target = None;
        self.blit = None;
        self.bind_group = None;
        self.signature = None;
        self.size = (0, 0);
        self.device_key = None;
    }

    fn ensure_gpu(&mut self, f: &Frame<'_, App>) -> Result<(), String> {
        let key = f.device_key();
        if self.device_key == Some(key) && self.compositor.is_some() {
            return Ok(());
        }
        self.drop_gpu();
        self.compositor = Some(Compositor::new(f.device.clone(), f.queue.clone()));
        self.blit = Some(Blit::new(f.device));
        self.device_key = Some(key);
        Ok(())
    }

    fn ensure_target(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        if self.size == (width, height) && self.target.is_some() && self.bind_group.is_some() {
            return Ok(());
        }
        let target = OffscreenTarget::new(device, width, height, wgpu::TextureFormat::Rgba8Unorm)
            .map_err(|error| error.to_string())?;
        let bind = self
            .blit
            .as_ref()
            .map(|blit| blit.bind(device, &target.view));
        self.target = Some(target);
        self.bind_group = bind;
        self.size = (width, height);
        self.signature = None;
        Ok(())
    }

    /// Renders one composited frame into the internal target.
    #[allow(clippy::too_many_arguments)]
    fn render_scene(
        &mut self,
        device: &wgpu::Device,
        project: &Arc<Project>,
        time: f64,
        pixels: [u32; 2],
        viewport: Option<Viewport>,
        engine: Option<Arc<MediaEngine>>,
        mattes: &ProjectMattes,
        matte_revision: u64,
    ) -> Result<(), String> {
        let (width, height) = (pixels[0].max(1), pixels[1].max(1));
        self.ensure_target(device, width, height)?;
        let engine_ref = engine.as_deref();

        let epoch = Arc::as_ptr(project) as usize;
        match self.project_epoch {
            None => {
                self.source.reset_demo(project);
                let mut plan = zoom_plan(project);
                plan.cursor = self
                    .cursor_state
                    .cursor_path_for_project(project, engine_ref);
                self.zoom_plan = plan;
            }
            Some(previous) if previous != epoch => {
                self.source.update_demo(project);
                self.cursor_state.overlays.clear();
                let mut plan = zoom_plan(project);
                plan.cursor = self
                    .cursor_state
                    .cursor_path_for_project(project, engine_ref);
                self.zoom_plan = plan;
            }
            Some(_) => {}
        }
        self.project_epoch = Some(epoch);

        let render_cursor = self
            .cursor_state
            .sample_for_project(project, time, engine_ref);
        self.source.set_engine(engine);

        let canvas_width = f64::from(project.canvas.width.max(1));
        let canvas_height = f64::from(project.canvas.height.max(1));
        let scale = f64::from(width) / canvas_width;
        let viewport = viewport.unwrap_or(Viewport {
            offset_x: 0.0,
            offset_y: 0.0,
            scale,
        });

        camera_at(&self.zoom_plan, time, &mut self.camera_state);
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
            cursor: render_cursor.as_ref(),
            captions: true,
            keystrokes: true,
            overlays: Some(&overlays),
            fps: project.canvas.fps.max(1.0),
            matte_source: if mattes.is_empty() {
                None
            } else {
                Some(mattes)
            },
            ..RenderOptions::default()
        };

        let builder_size = (project.canvas.width.max(1), project.canvas.height.max(1));
        if self.scene.is_none() || self.scene_size != builder_size {
            self.scene = Some(SceneBuilder::new(builder_size.0, builder_size.1));
            self.scene_size = builder_size;
        }
        let scene = self
            .scene
            .as_mut()
            .ok_or_else(|| "The preview scene builder is not ready.".to_string())?
            .build(project, time, &build_options);
        self.source.prepare_scene(scene);
        // The source owns how long a pending frame may drive redraws (first frames wait
        // until they land or error; stale-frame chases are deadline-bounded there).
        self.pending_frames = self.source.has_pending_frames();
        self.performed_render = false;

        // Full visual-input signature: skip the GPU passes entirely when nothing that
        // affects pixels changed (paused repaints, high-refresh duplicates, unchanged
        // decoded frames), blitting the cached composite instead.
        let signature = Self::frame_signature(
            &self.source,
            project,
            scene,
            time,
            width,
            height,
            viewport,
            &render_cursor,
            matte_revision,
        );
        if self.signature == Some(signature) && self.target.is_some() {
            return Ok(());
        }

        let compositor = self
            .compositor
            .as_mut()
            .ok_or_else(|| "The preview compositor is not ready.".to_string())?;
        let target = self
            .target
            .as_ref()
            .ok_or_else(|| "The preview target is not ready.".to_string())?;
        let render_target: RenderTarget<'_> = target.render_target();
        compositor
            .render(scene, &self.source, &options, &render_target)
            .map_err(|error| error.to_string())?;
        self.performed_render = true;
        self.signature = Some(signature);
        Ok(())
    }

    /// Builds the composite-cache signature from the just-prepared scene inputs.
    #[allow(clippy::too_many_arguments)]
    fn frame_signature(
        source: &CombinedSource,
        project: &Project,
        scene: &ezdit_scene::Scene,
        time: f64,
        width: u32,
        height: u32,
        viewport: Viewport,
        cursor: &Option<RenderCursor>,
        matte_revision: u64,
    ) -> FrameSignature {
        // Order-independent combine of decoded frame identities.
        let mut frames = 0u64;
        if let Some(asset) = scene.background.asset_id.as_ref()
            && let Some(key) = source.frame_key(asset, scene.background.source_time)
        {
            frames = frames.wrapping_add(mix(hash_asset_id(asset), key));
        }
        for layer in scene.active_layers() {
            if let Some(key) = source.frame_key(&layer.asset_id, layer.source_time) {
                frames = frames.wrapping_add(mix(hash_asset_id(&layer.asset_id), key));
            }
        }

        let mut cursor_hash = 0u64;
        if let Some(cursor) = cursor {
            cursor_hash = mix(cursor_hash, quantize(cursor.x, 4.0) as u64);
            cursor_hash = mix(cursor_hash, quantize(cursor.y, 4.0) as u64);
            cursor_hash = mix(cursor_hash, cursor.visible as u64);
            cursor_hash = mix(cursor_hash, quantize(cursor.opacity, 1024.0) as u64);
            cursor_hash = mix(cursor_hash, quantize(cursor.size, 256.0) as u64);
            cursor_hash = mix(cursor_hash, quantize(cursor.ripple_progress, 256.0) as u64);
            cursor_hash = mix(cursor_hash, quantize(cursor.blur_angle, 256.0) as u64);
        }

        FrameSignature {
            project: std::ptr::from_ref(project) as usize,
            time_ms: quantize(time, 1000.0),
            width,
            height,
            viewport: Some([
                viewport.offset_x.to_bits(),
                viewport.offset_y.to_bits(),
                viewport.scale.to_bits(),
            ]),
            frames,
            camera: [
                quantize(scene.camera.scale, 4096.0),
                quantize(scene.camera.center_x, 64.0),
                quantize(scene.camera.center_y, 64.0),
                quantize(scene.camera.velocity_x, 64.0),
                quantize(scene.camera.velocity_y, 64.0),
                quantize(scene.camera.velocity_scale, 4096.0),
            ],
            spotlight: [
                i64::from(scene.spotlight.enabled),
                quantize(scene.spotlight.center_x, 64.0),
                quantize(scene.spotlight.center_y, 64.0),
                quantize(scene.spotlight.radius, 64.0),
                quantize(scene.spotlight.dim, 1024.0),
            ],
            motion_blur: quantize(scene.motion_blur, 1024.0),
            blackout: quantize(scene.blackout, 1024.0),
            cursor: cursor_hash,
            overlays: overlay_hash(project, time),
            mattes: matte_revision,
        }
    }

    /// Whether a decoded frame is still owed for the current scene.
    ///
    /// While true, `render` rebuilds the scene instead of blitting the cached composite
    /// and `animating()` keeps Rune repainting while paused, so a frame that lands late
    /// (a slow first decode right after import) paints as soon as it arrives instead of
    /// waiting for Play to move the playhead.
    fn pending_active(&self) -> bool {
        self.pending_frames
    }

    /// Tracks compositor submit cost and steps the adaptive playback scale every 30 frames.
    fn update_render_scale(&mut self, ms: f64) {
        if !self.performed_render || !ms.is_finite() {
            return;
        }
        self.scale_ema_ms = if self.scale_ema_ms > 0.0 {
            self.scale_ema_ms * 0.9 + ms * 0.1
        } else {
            ms
        };
        self.frames_since_scale += 1;
        if self.frames_since_scale >= 30 {
            self.frames_since_scale = 0;
            self.render_scale =
                ezdit_render::next_render_scale(self.render_scale, self.scale_ema_ms);
        }
    }
}

impl Default for PreviewCompositor {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a project has nothing for the GPU compositor to draw: no clips
/// and no background media. Pure state reads only — the empty stage's welcome
/// hero (Record/Import) covers the slot in that case.
fn project_is_visually_empty(app: &App) -> bool {
    let project = app.store.project();
    project.clips().next().is_none() && project.background.asset_id.is_none()
}

impl RuneCompositor<App> for PreviewCompositor {
    fn render(&mut self, f: &mut Frame<'_, App>) {
        // Copy the slot geometry out before borrowing app state mutably.
        let Some(rect) = f.effect_slot(PREVIEW_MARK).map(|slot| slot.rect) else {
            self.playing = f.rt.state.transport.is_playing();
            self.drew = false;
            f.draw_ui();
            return;
        };

        // Cold start: an empty project has nothing to composite (the welcome
        // hero covers the stage), so do not compile the whole wgpu pipeline
        // set (background/layer/blur/cursor/caption/keystroke/post/present)
        // before the first frame paints. GPU resources are created lazily by
        // `ensure_gpu` on the first non-empty frame instead.
        if self.compositor.is_none() && project_is_visually_empty(&f.rt.state) {
            self.playing = f.rt.state.transport.is_playing();
            self.drew = false;
            f.draw_ui();
            return;
        }

        if let Err(error) = self.ensure_gpu(f) {
            f.rt.state.preview.status = Some(error);
            self.drew = false;
            f.draw_ui();
            return;
        }

        let clear = f.rt.clear_color();
        let (project, time, playing, render_pixels, viewport, engine, mattes, matte_revision) = {
            let app = &f.rt.state;
            let playing = app.transport.is_playing();
            let time = app.presentation_time();
            let requested = [
                rect[2].round().max(16.0) as u32,
                rect[3].round().max(16.0) as u32,
            ];
            let capped = if playing {
                cap_for_playback(requested)
            } else {
                requested
            };
            // Adaptive playback resolution: step down when compositor work runs long.
            let render_pixels = if playing && self.render_scale < 1.0 {
                [
                    (f64::from(capped[0]) * self.render_scale).round().max(16.0) as u32,
                    (f64::from(capped[1]) * self.render_scale).round().max(16.0) as u32,
                ]
            } else {
                capped
            };
            let viewport = app.preview.pixel_viewport(render_pixels);
            (
                app.store.project_arc(),
                time,
                playing,
                render_pixels,
                viewport,
                Some(Arc::clone(&app.media_engine)),
                app.matte_snapshot.clone(),
                app.matte_revision,
            )
        };
        self.playing = playing;
        if !playing {
            // Paused previews render at full quality again.
            self.render_scale = 1.0;
            self.frames_since_scale = 0;
        }

        // Quick gate: the same project revision, presentation time (ms), render size and
        // viewport with no decoded frame pending repaints the cached composite target
        // directly. Anything else rebuilds the scene, where the full visual signature in
        // `render_scene` decides whether the GPU passes must run at all. The overlay
        // digest is part of the gate because the project pointer alone is not a
        // revision: a sole-owner edit can mutate the same Arc in place, and a
        // space-from-border drag changes neither the pointer nor the time.
        let time_ms = quantize(time, 1000.0);
        let overlays = overlay_hash(&project, time);
        let quick_match = self.signature.is_some_and(|stored| {
            stored.project == Arc::as_ptr(&project) as usize
                && stored.time_ms == time_ms
                && stored.width == render_pixels[0]
                && stored.height == render_pixels[1]
                && stored.overlays == overlays
                && stored.mattes == matte_revision
                && stored.viewport
                    == viewport.map(|v| {
                        [
                            v.offset_x.to_bits(),
                            v.offset_y.to_bits(),
                            v.scale.to_bits(),
                        ]
                    })
        });
        if !quick_match || self.target.is_none() || self.pending_active() {
            let started = std::time::Instant::now();
            if let Err(error) = self.render_scene(
                f.device,
                &project,
                time,
                render_pixels,
                viewport,
                engine,
                &mattes,
                matte_revision,
            ) {
                f.rt.state.preview.status = Some(error);
                self.signature = None;
                self.pending_frames = false;
                self.drew = false;
                f.draw_ui();
                return;
            }
            self.update_render_scale(started.elapsed().as_secs_f64() * 1000.0);
        }
        if f.rt.state.preview.status.is_some() {
            f.rt.state.preview.status = None;
        }
        // Surface decode failures recorded by the frame source instead of
        // leaving a silent black frame. Cleared on the next good frame.
        if let Some(error) = self.source.decode_error() {
            f.rt.state.preview.status = Some(error.to_owned());
        }

        // Build the blit pipeline for the frame's target and Rune's isolated-layer format.
        if let Some(blit) = self.blit.as_mut() {
            blit.ensure_pipeline(f.device, f.format);
            blit.ensure_pipeline(f.device, wgpu::TextureFormat::Rgba16Float);
        }
        let target_view = self.target.as_ref().map(|target| &target.view);
        let blit = self.blit.as_ref();
        let bind = self.bind_group.as_ref();
        let frame_format = f.format;

        f.ui.set_fade_stops(f.rt.fade_stops());
        f.ui.prepare(
            f.device,
            f.queue,
            &mut f.rt.text.atlas,
            &f.rt.instances,
            f.size,
        );
        let mut drew = false;
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
            if site.mark != PREVIEW_MARK {
                return;
            }
            let (Some(blit), Some(bind), Some(target_view)) = (blit, bind, target_view) else {
                return;
            };
            let format = if site.in_layer {
                wgpu::TextureFormat::Rgba16Float
            } else {
                frame_format
            };
            blit.draw(pass, site, bind, target_view, format);
            drew = true;
        });
        self.drew = drew;
    }

    fn release_gpu(&mut self) {
        self.cursor_state.clear();
        self.drop_gpu();
    }

    fn animating(&self) -> bool {
        self.playing || self.pending_active()
    }

    fn draws_own(&self) -> bool {
        self.drew
    }
}

/// Fullscreen blit used to put the offscreen preview into Rune's slot.
struct Blit {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    module: wgpu::ShaderModule,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl Blit {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-preview-blit"),
            source: wgpu::ShaderSource::Wgsl(include_str!("preview_blit.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-preview-blit-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-preview-blit-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            layout,
            sampler,
            module,
            pipelines: HashMap::new(),
        }
    }

    fn ensure_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.contains_key(&format) {
            return;
        }
        let entry = if format.is_srgb() {
            "fs_srgb"
        } else {
            "fs_main"
        };
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-preview-blit-pipeline-layout"),
            bind_group_layouts: &[Some(&self.layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-preview-blit-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &self.module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.insert(format, pipeline);
    }

    fn bind(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ezdit-preview-blit-bind"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        site: &EffectSite<'_>,
        bind: &wgpu::BindGroup,
        _target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
    ) {
        let Some(pipeline) = self.pipelines.get(&format) else {
            return;
        };
        let rect = site.instance.rect;
        pass.set_viewport(
            rect[0] - site.origin[0],
            rect[1] - site.origin[1],
            rect[2],
            rect[3],
            0.0,
            1.0,
        );
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
        pass.set_viewport(0.0, 0.0, site.size[0] as f32, site.size[1] as f32, 0.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_project_defers_the_gpu_compositor() {
        use ezdit_model::{ProjectId, Store as DocStore};
        // The shipped empty project (no clips, no background media) must not
        // force wgpu pipeline compilation before the first frame: the welcome
        // hero covers the stage. The demo fixture (with clips) is not empty,
        // and a background asset makes even a clipless project worth drawing.
        let mut app = App::new();
        assert!(
            !project_is_visually_empty(&app),
            "the demo fixture has clips to composite"
        );
        app.store = DocStore::new(Project::blank(ProjectId::from("empty"), "Untitled"));
        assert!(
            project_is_visually_empty(&app),
            "no clips and no background media is visually empty"
        );
        app.store.execute(
            "Set background",
            Box::new(|project| {
                project.background.asset_id = Some(AssetId::from("bg-img-sonoma-mesh"));
                true
            }),
        );
        assert!(
            !project_is_visually_empty(&app),
            "a background asset is worth compositing"
        );
    }

    #[test]
    fn signature_quantization_is_stable_within_one_quantum() {
        // Sub-millisecond jitter must not bust the composite cache; a full millisecond must.
        assert_eq!(quantize(1.0004, 1000.0), quantize(1.0001, 1000.0));
        assert_ne!(quantize(1.0012, 1000.0), quantize(1.0001, 1000.0));
        assert_eq!(quantize(f64::NAN, 1000.0), 0);
        assert_ne!(mix(0, 1), mix(0, 2));
        assert_eq!(mix(0, 1), mix(0, 1));
    }

    #[test]
    fn changing_caption_and_keystroke_margin_repaints_the_paused_preview() {
        // Regression: dragging "Space from border" while paused must move the
        // caption block / keystroke chips on the very next frame. The project
        // Arc is mutated in place (same allocation, same playhead time), so
        // only the overlay signature and the text-pass cache keys can detect
        // the change — a pointer/time-only signature blits the stale composite
        // and a margin-blind caption fingerprint reuses the old texture.
        use ezdit_model::{
            Caption, CaptionId, CaptionStyle, CaptionWord, Extra, KeystrokeChip, KeystrokeId,
            KeystrokeKind, KeystrokeOverlayStyle, KeystrokePosition, ProjectId,
        };
        use ezdit_render::TargetReader;

        let styled_caption = |margin: f64| Caption {
            id: CaptionId::from("cap-margin"),
            start: 0.0,
            end: 2.0,
            text: "Hello world".to_owned(),
            words: vec![
                CaptionWord {
                    text: "Hello".to_owned(),
                    start: 0.0,
                    end: 1.0,
                },
                CaptionWord {
                    text: "world".to_owned(),
                    start: 1.0,
                    end: 2.0,
                },
            ],
            style: Some(CaptionStyle {
                margin: Some(margin),
                ..CaptionStyle::default()
            }),
            extra: Extra::new(),
        };
        let chip = KeystrokeChip {
            id: KeystrokeId::from("key-margin"),
            start: 0.0,
            end: 2.0,
            text: "Cmd+P".to_owned(),
            kind: KeystrokeKind::Shortcut,
            keys: vec!["Cmd".to_owned(), "P".to_owned()],
            modifiers: Default::default(),
            key_count: 2,
            extra: Extra::new(),
        };

        let mut project = Project::blank(ProjectId::from("margin-preview"), "Margin preview");
        project.background.kind = ezdit_model::BackgroundType::Color;
        project.background.from = "#203040".to_string();
        project.captions = vec![styled_caption(0.0)];
        project.keystrokes = Some(vec![chip]);
        project.keystroke_style = Some(KeystrokeOverlayStyle {
            enabled: true,
            position: KeystrokePosition::BottomLeft,
            size: 30.0,
            opacity: 1.0,
            margin: Some(0.0),
        });
        let mut project = Arc::new(project);

        let gpu = match ezdit_render::GpuContext::new() {
            Ok(gpu) => gpu,
            Err(_) => ezdit_render::GpuContext::new_software().expect("software gpu"),
        };
        let (device, queue) = gpu.parts();

        let mut preview = PreviewCompositor::new();
        preview.compositor = Some(Compositor::new(device.clone(), queue.clone()));
        let render_pixels = |preview: &mut PreviewCompositor, project: &Arc<Project>| {
            preview
                .render_scene(
                    &device,
                    project,
                    0.5,
                    [640, 360],
                    None,
                    None,
                    &ProjectMattes::default(),
                    0,
                )
                .expect("render preview scene");
            assert!(
                preview.performed_render,
                "the paused preview must re-run the GPU passes after a margin change"
            );
            let target = preview.target.as_ref().expect("target");
            let mut reader = TargetReader::new(&device, target).expect("reader");
            reader.read(&device, &queue, target)
        };
        let diff_pixels = |left: &[u8], right: &[u8]| {
            left.as_chunks::<4>()
                .0
                .iter()
                .zip(right.as_chunks::<4>().0.iter())
                .filter(|(a, b)| (0..4).any(|c| a[c].abs_diff(b[c]) > 6))
                .count()
        };

        let at_edge = render_pixels(&mut preview, &project);

        // Same Arc allocation, same time: only `margin` changes, exactly like
        // a "Space from border" drag on the paused canvas.
        let mutable = Arc::get_mut(&mut project).expect("preview holds no project Arc");
        mutable.captions = vec![styled_caption(ezdit_model::MAX_EDGE_MARGIN)];
        let far_captions = render_pixels(&mut preview, &project);
        let caption_diff = diff_pixels(&at_edge, &far_captions);
        assert!(
            caption_diff > 200,
            "raising the caption space-from-border must move the block while paused (diff_pixels={caption_diff})"
        );

        let mutable = Arc::get_mut(&mut project).expect("preview holds no project Arc");
        mutable.keystroke_style = Some(KeystrokeOverlayStyle {
            enabled: true,
            position: KeystrokePosition::BottomLeft,
            size: 30.0,
            opacity: 1.0,
            margin: Some(ezdit_model::MAX_EDGE_MARGIN),
        });
        let far_keystrokes = render_pixels(&mut preview, &project);
        let keystroke_diff = diff_pixels(&far_captions, &far_keystrokes);
        assert!(
            keystroke_diff > 100,
            "raising the keystroke space-from-border must move the chips while paused (diff_pixels={keystroke_diff})"
        );
    }

    #[test]
    fn overlay_hash_tracks_caption_and_keystroke_margin_and_placement() {
        // The paused-preview signature must change on a space-from-border drag
        // even at the same playhead time, and must be stable when nothing moved.
        use ezdit_model::{
            Caption, CaptionId, CaptionStyle, CaptionWord, Extra, KeystrokeChip, KeystrokeId,
            KeystrokeKind, KeystrokeOverlayStyle, KeystrokePosition, ProjectId, TextPlacement,
        };

        let mut project = Project::blank(ProjectId::from("overlay-hash"), "Overlay hash");
        project.captions = vec![Caption {
            id: CaptionId::from("cap-1"),
            start: 0.0,
            end: 2.0,
            text: "Hello world".to_owned(),
            words: vec![CaptionWord {
                text: "Hello".to_owned(),
                start: 0.0,
                end: 2.0,
            }],
            style: Some(CaptionStyle {
                margin: Some(0.0),
                ..CaptionStyle::default()
            }),
            extra: Extra::new(),
        }];
        project.keystrokes = Some(vec![KeystrokeChip {
            id: KeystrokeId::from("key-1"),
            start: 0.0,
            end: 2.0,
            text: "Cmd+P".to_owned(),
            kind: KeystrokeKind::Shortcut,
            keys: vec!["Cmd".to_owned()],
            modifiers: Default::default(),
            key_count: 1,
            extra: Extra::new(),
        }]);
        let keystroke_style = |margin: f64| {
            Some(KeystrokeOverlayStyle {
                enabled: true,
                position: KeystrokePosition::BottomLeft,
                size: 30.0,
                opacity: 1.0,
                margin: Some(margin),
            })
        };
        project.keystroke_style = keystroke_style(0.0);

        let base = overlay_hash(&project, 0.5);
        assert_eq!(
            base,
            overlay_hash(&project, 0.5),
            "unchanged inputs hash equally"
        );

        project.captions[0].style = Some(CaptionStyle {
            margin: Some(ezdit_model::MAX_EDGE_MARGIN),
            ..CaptionStyle::default()
        });
        let caption_far = overlay_hash(&project, 0.5);
        assert_ne!(
            base, caption_far,
            "caption space-from-border busts the signature"
        );

        project.keystroke_style = keystroke_style(ezdit_model::MAX_EDGE_MARGIN);
        let keystroke_far = overlay_hash(&project, 0.5);
        assert_ne!(
            caption_far, keystroke_far,
            "keystroke space-from-border busts the signature"
        );

        project.captions[0] = project.captions[0]
            .clone()
            .with_placement(Some(TextPlacement {
                x: 0.25,
                y: 0.75,
                scale: 1.0,
            }));
        assert_ne!(
            keystroke_far,
            overlay_hash(&project, 0.5),
            "a caption drag placement busts the signature"
        );
    }

    #[test]
    fn blit_pipelines_build_for_the_frame_and_layer_formats() {
        let gpu = ezdit_render::GpuContext::new().expect("headless device");
        let mut blit = Blit::new(&gpu.device);
        blit.ensure_pipeline(&gpu.device, wgpu::TextureFormat::Bgra8Unorm);
        blit.ensure_pipeline(&gpu.device, wgpu::TextureFormat::Rgba16Float);
        assert_eq!(blit.pipelines.len(), 2);
    }

    #[test]
    fn telemetry_sibling_candidates_find_the_take_sidecar() {
        // A real take: media `rec-1-screen.mp4`, asset `rec-1-screen`, sidecar written by the
        // capture session as `rec-1-telemetry.json` in the same folder.
        let media = Path::new("/tmp/Project.ezdit/media/rec-1-screen.mp4");
        let candidates = telemetry_sibling_candidates(media, &AssetId::from("rec-1-screen"));
        assert_eq!(
            candidates.first(),
            Some(&PathBuf::from(
                "/tmp/Project.ezdit/media/rec-1-telemetry.json"
            ))
        );

        // And a take-level load actually finds it via the sibling candidates.
        let dir = tempfile::tempdir().expect("tempdir");
        let media_dir = dir.path().join("media");
        std::fs::create_dir_all(&media_dir).expect("media dir");
        let media_file = media_dir.join("rec-9-screen.mp4");
        std::fs::write(&media_file, b"").expect("placeholder media");
        let mut track = TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 640, 360);
        track.events.push(ezdit_core::TelemetryEvent::Move {
            t: 0.0,
            x: 0.25,
            y: 0.5,
        });
        std::fs::write(
            media_dir.join("rec-9-telemetry.json"),
            serde_json::to_vec(&track).expect("track json"),
        )
        .expect("sidecar");
        let loaded = load_telemetry_near_media(&media_file, &AssetId::from("rec-9-screen"))
            .expect("sidecar telemetry loads");
        assert_eq!(loaded.events.len(), 1);
    }

    #[test]
    fn custom_cursor_renders_visibly_in_preview_from_telemetry() {
        use ezdit_core::{TelemetryEvent, TelemetrySource};
        use ezdit_model::{Clip, ClipEffects, ProjectId, Track, TrackId, TrackKind, Transform};
        use ezdit_render::TargetReader;

        let dir = tempfile::tempdir().expect("tempdir");
        let bundle = ezdit_storage::BundlePaths::new(dir.path());
        std::fs::create_dir_all(bundle.media_dir()).expect("media dir");

        let asset_id = AssetId::from("rec-1");
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events.push(TelemetryEvent::Move {
            t: 0.0,
            x: 0.5,
            y: 0.5,
        });
        track.events.push(TelemetryEvent::Move {
            t: 1.0,
            x: 0.5,
            y: 0.5,
        });
        ezdit_storage::save_telemetry(&bundle, &asset_id, &track).expect("save telemetry");

        let media_file = bundle.media_dir().join("rec-1.mp4");
        std::fs::write(&media_file, b"").expect("placeholder media");

        let mut project = Project::blank(ProjectId::from("cursor-preview"), "Cursor preview");
        project.background.kind = ezdit_model::BackgroundType::Color;
        project.background.from = "#102030".to_string();
        project.assets = Some(vec![ezdit_model::ProjectAsset {
            id: asset_id.clone(),
            name: "rec-1.mp4".to_string(),
            rel_path: Some("media/rec-1.mp4".to_string()),
            abs_path: Some(media_file.display().to_string()),
            fingerprint: String::new(),
            metadata: ezdit_model::AssetMetadata::image(1920, 1080, "video/mp4"),
            extra: Default::default(),
        }]);
        project.tracks = vec![Track {
            id: TrackId::from("track-screen"),
            kind: TrackKind::Video,
            name: "Screen".to_string(),
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::from("clip-screen"),
                name: "Screen".to_string(),
                kind: ClipKind::Screen,
                start: 0.0,
                duration: 2.0,
                source_in: 0.0,
                media_id: Some(asset_id),
                transform: Transform {
                    x: 0.0,
                    y: 0.0,
                    width: 1920.0,
                    height: 1080.0,
                    ..Transform::default()
                },
                keyframes: Default::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: ClipEffects {
                    cursor: true,
                    cursor_style: Some(CursorStyle::Precise),
                    cursor_size: Some(2.0),
                    ..ClipEffects::default()
                },
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Default::default(),
            }],
            extra: Default::default(),
        }];

        let gpu = match ezdit_render::GpuContext::new() {
            Ok(gpu) => gpu,
            Err(_) => ezdit_render::GpuContext::new_software().expect("software gpu"),
        };
        let (device, queue) = gpu.parts();

        let render_with_cursor = |cursor_on: bool| -> Vec<u8> {
            let mut p = project.clone();
            p.tracks[0].clips[0].effects.cursor = cursor_on;
            let p = Arc::new(p);
            let mut preview = PreviewCompositor::new();
            preview.compositor = Some(Compositor::new(device.clone(), queue.clone()));
            preview
                .render_scene(
                    &device,
                    &p,
                    0.5,
                    [640, 360],
                    None,
                    None,
                    &ProjectMattes::default(),
                    0,
                )
                .expect("render preview scene");
            let target = preview.target.as_ref().expect("target");
            let mut reader = TargetReader::new(&device, target).expect("reader");
            reader.read(&device, &queue, target)
        };

        let without_cursor = render_with_cursor(false);
        let with_cursor = render_with_cursor(true);
        let diff_pixels = without_cursor
            .as_chunks::<4>()
            .0
            .iter()
            .zip(with_cursor.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_pixels > 20,
            "expected custom cursor to render visibly in preview (diff_pixels={diff_pixels})"
        );
    }
}
