//! Reference PNG tests for the overlay and post passes.
//!
//! Run with `UPDATE_RENDER_GOLDEN=1 cargo test -p ezdit-render --test overlay_golden` to refresh
//! the references after an intentional visual change.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ezdit_core::{AssetId, ClipId, CursorShape};
use ezdit_model::{
    BackgroundType, BlurBlock, BlurFollowMode, Caption, CaptionId, CaptionWord, CursorStyle,
    KeystrokeChip, KeystrokeId, KeystrokeKind,
};
use ezdit_render::compositor::Compositor;
use ezdit_render::targets::OffscreenTarget;
use ezdit_render::{CaptionTheme, FrameRef, FrameSource, Overlays, RenderOptions};
use ezdit_scene::{RenderCursor, Scene, SceneBackground, SceneLayer, SceneSpotlight};
use std::path::PathBuf;

struct Checker {
    pixels: Vec<u8>,
}

impl Checker {
    fn new() -> Self {
        let mut pixels = Vec::with_capacity(8 * 8 * 4);
        for y in 0..8 {
            for x in 0..8 {
                let value = if (x + y) % 2 == 0 { 230 } else { 40 };
                pixels.extend_from_slice(&[value, 255 - value, 120, 255]);
            }
        }
        Self { pixels }
    }
}

impl FrameSource for Checker {
    fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
        Some(FrameRef::rgba(&self.pixels, 8, 8))
    }

    fn frame_key(&self, _asset: &AssetId, _time: f64) -> Option<u64> {
        Some(1)
    }
}

fn scene(width: u32, height: u32) -> Scene {
    Scene {
        width,
        height,
        time: 0.5,
        background: SceneBackground {
            kind: BackgroundType::Color,
            from: String::from("#1b2430"),
            to: String::from("#1b2430"),
            angle: 0.0,
            preset: -1,
            radial: false,
            asset_id: None,
            source_time: 0.0,
            blur: 0.0,
            parallax_x: 0.0,
            parallax_y: 0.0,
            parallax_scale: 1.0,
            blur_boost: 0.0,
        },
        layers: Vec::new(),
        layer_count: 0,
        blackout: 0.0,
        motion_blur: 0.0,
        cursor_enabled: false,
        camera: ezdit_scene::Camera::centered(f64::from(width), f64::from(height)),
        spotlight: SceneSpotlight::default(),
        lens: ezdit_scene::SceneLens::default(),
    }
}

fn render(
    scene: &Scene,
    source: &dyn FrameSource,
    options: &RenderOptions<'_>,
) -> (u32, u32, Vec<u8>) {
    let context = ezdit_render::GpuContext::new().expect("headless adapter");
    let target = OffscreenTarget::new(
        &context.device,
        scene.width,
        scene.height,
        wgpu::TextureFormat::Rgba8Unorm,
    )
    .expect("target");
    let mut compositor = Compositor::new(context.device.clone(), context.queue.clone());
    compositor
        .resize(scene.width, scene.height)
        .expect("resize");
    compositor
        .render(scene, source, options, &target.render_target())
        .expect("render");
    let pixels = target.read_rgba(&context.device, &context.queue);
    (scene.width, scene.height, pixels)
}

fn compare(name: &str, width: u32, height: u32, pixels: &[u8]) {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
    let path = directory.join(format!("{name}.png"));
    if std::env::var_os("UPDATE_RENDER_GOLDEN").is_some() {
        std::fs::create_dir_all(&directory).expect("reference directory");
        image::save_buffer(&path, pixels, width, height, image::ColorType::Rgba8)
            .expect("write reference");
        return;
    }
    let reference = image::open(&path)
        .unwrap_or_else(|error| panic!("missing reference {}: {error}", path.display()))
        .to_rgba8();
    assert_eq!(reference.dimensions(), (width, height));
    let expected = reference.as_raw();
    assert_eq!(expected.len(), pixels.len());
    let total: u64 = expected
        .iter()
        .zip(pixels)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    let mean = total as f64 / pixels.len() as f64;
    assert!(
        mean <= 6.0,
        "{name}: mean absolute error {mean:.2} exceeds 6.0"
    );
}

#[test]
fn cursor_overlay_matches_reference() {
    let mut scene = scene(320, 180);
    scene.cursor_enabled = true;
    let cursor = RenderCursor {
        x: 0.35,
        y: 0.4,
        visible: true,
        opacity: 1.0,
        style: CursorStyle::Precise,
        shape: CursorShape::Arrow,
        size: 3.6,
        blur_active: true,
        blur_angle: 0.5,
        blur_strength: 0.8,
        blur_length: 0.5,
        ripple_active: true,
        ripple_x: 0.35,
        ripple_y: 0.4,
        ripple_progress: 0.5,
        ripple_opacity: 0.8,
        ..RenderCursor::default()
    };
    let options = RenderOptions {
        cursor: Some(&cursor),
        ..RenderOptions::default()
    };
    let (width, height, pixels) = render(&scene, &NoFrames, &options);
    compare("overlay_cursor", width, height, &pixels);
}

#[test]
fn spotlight_post_pass_matches_reference() {
    let mut scene = scene(320, 180);
    scene.background.kind = BackgroundType::Gradient;
    scene.background.from = String::from("#0b0f14");
    scene.background.to = String::from("#e0a030");
    scene.spotlight = SceneSpotlight {
        enabled: true,
        center_x: 128.0,
        center_y: 72.0,
        radius: 52.0,
        feather: 22.0,
        dim: 0.65,
    };
    let (width, height, pixels) = render(&scene, &NoFrames, &RenderOptions::default());
    compare("overlay_spotlight", width, height, &pixels);
}

#[test]
fn captions_and_keystrokes_match_reference() {
    let mut scene = scene(960, 540);
    scene.cursor_enabled = false;
    let captions = [Caption {
        id: CaptionId::from("c1"),
        start: 0.0,
        end: 5.0,
        text: String::from("Ship it with ezdit"),
        words: ["Ship", "it", "with", "ezdit"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| CaptionWord {
                text: String::from(text),
                start: index as f64 * 0.4,
                end: index as f64 * 0.4 + 0.4,
            })
            .collect(),
        style: None,
        extra: Default::default(),
    }];
    let keystrokes = [KeystrokeChip {
        id: KeystrokeId::from("k1"),
        start: 0.0,
        end: 5.0,
        text: String::from("Cmd+Shift+P"),
        kind: KeystrokeKind::Shortcut,
        keys: vec![
            String::from("Cmd"),
            String::from("Shift"),
            String::from("P"),
        ],
        modifiers: Default::default(),
        key_count: 3,
        extra: Default::default(),
    }];
    let keystroke_style = ezdit_model::KeystrokeOverlayStyle {
        enabled: true,
        ..ezdit_model::KeystrokeOverlayStyle::default()
    };
    let overlays = Overlays {
        captions: &captions,
        caption_theme: CaptionTheme::default(),
        keystrokes: &keystrokes,
        keystroke_style: Some(&keystroke_style),
        blurs: &[],
        canvas_width: 960.0,
        canvas_height: 540.0,
    };
    let options = RenderOptions {
        overlays: Some(&overlays),
        ..RenderOptions::default()
    };
    let (width, height, pixels) = render(&scene, &NoFrames, &options);
    compare("overlay_text", width, height, &pixels);
}

#[test]
fn redaction_blur_matches_reference() {
    let mut scene = scene(640, 360);
    let layer = SceneLayer {
        id: ClipId::from("clip"),
        asset_id: AssetId::from("checker"),
        source_time: 0.0,
        x: 80.0,
        y: 60.0,
        width: 480.0,
        height: 240.0,
        rotation: 0.0,
        radius: 8.0,
        opacity: 1.0,
        crop_x: 0.0,
        crop_y: 0.0,
        crop_width: 1.0,
        crop_height: 1.0,
        ..SceneLayer::default()
    };
    scene.layers.push(layer);
    scene.layer_count = 1;
    let blurs = [BlurBlock {
        id: ezdit_model::BlurBlockId::from("b1"),
        start: 0.0,
        duration: 5.0,
        x: 0.5,
        y: 0.5,
        width: 0.4,
        height: 0.3,
        rotation: 8.0,
        strength: 1.0,
        feather: 0.1,
        radius: Some(0.2),
        follow: BlurFollowMode::Fixed,
        fade: None,
        extra: Default::default(),
    }];
    let overlays = Overlays {
        blurs: &blurs,
        canvas_width: 640.0,
        canvas_height: 360.0,
        ..Overlays::default()
    };
    let options = RenderOptions {
        overlays: Some(&overlays),
        ..RenderOptions::default()
    };
    let source = Checker::new();
    let (width, height, pixels) = render(&scene, &source, &options);
    compare("overlay_redaction", width, height, &pixels);
}

#[test]
fn overlays_follow_the_viewport() {
    let mut scene = scene(320, 180);
    scene.cursor_enabled = true;
    let cursor = RenderCursor {
        x: 0.5,
        y: 0.5,
        visible: true,
        style: CursorStyle::Outline,
        shape: CursorShape::Arrow,
        ..RenderCursor::default()
    };
    let options = RenderOptions {
        cursor: Some(&cursor),
        viewport: Some(ezdit_core::Viewport {
            offset_x: 40.0,
            offset_y: 20.0,
            scale: 0.5,
        }),
        ..RenderOptions::default()
    };
    let (width, height, pixels) = render(&scene, &NoFrames, &options);
    compare("overlay_viewport", width, height, &pixels);
}

struct NoFrames;

impl FrameSource for NoFrames {
    fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
        None
    }
}
