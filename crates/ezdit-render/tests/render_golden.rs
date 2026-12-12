//! Headless render tests against reference PNGs.
//!
//! Run with `UPDATE_RENDER_GOLDEN=1 cargo test -p ezdit-render --test render_golden` to refresh the
//! references after an intentional visual change. Every other run compares with a per-channel mean
//! absolute error tolerance so driver rounding (lavapipe vs. hardware) does not flake.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ezdit_core::{AssetId, ClipId};
use ezdit_model::{BackgroundType, CursorStyle};
use ezdit_render::targets::OffscreenTarget;
use ezdit_render::{Compositor, FrameRef, FrameSource, RenderOptions};
use ezdit_scene::{Scene, SceneBackground, SceneLayer};
use std::path::PathBuf;
use std::time::Instant;

struct TestSource {
    rgba: Vec<u8>,
    nv12: Option<(Vec<u8>, Vec<u8>)>,
    width: u32,
    height: u32,
}

impl TestSource {
    fn checker() -> Self {
        let mut rgba = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                let value = if (x + y) % 2 == 0 { 240 } else { 24 };
                rgba.extend_from_slice(&[value, 255 - value, 128, 255]);
            }
        }
        Self {
            rgba,
            nv12: None,
            width: 4,
            height: 4,
        }
    }

    /// Deterministic high-frequency pattern: any neighbourhood average differs
    /// sharply from the texel itself, which is what a blur test needs.
    fn noise() -> Self {
        let mut rgba = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let value = if (x.wrapping_mul(31) ^ y.wrapping_mul(17) ^ (x * y * 7)) % 5 < 2 {
                    240
                } else {
                    24
                };
                rgba.extend_from_slice(&[value, 255 - value, 128, 255]);
            }
        }
        Self {
            rgba,
            nv12: None,
            width: 64,
            height: 64,
        }
    }

    fn nv12() -> Self {
        // Grey luma with neutral chroma: a flat mid-grey layer.
        Self {
            rgba: Vec::new(),
            nv12: Some((vec![128; 4 * 4], vec![128; 4 * 2])),
            width: 4,
            height: 4,
        }
    }
}

impl FrameSource for TestSource {
    fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
        if let Some((y, uv)) = &self.nv12 {
            Some(FrameRef::nv12(y, uv, 4, 4))
        } else {
            Some(FrameRef::rgba(&self.rgba, self.width, self.height))
        }
    }

    fn frame_key(&self, _asset: &AssetId, _time: f64) -> Option<u64> {
        Some(1)
    }
}

struct NoFrames;

impl FrameSource for NoFrames {
    fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
        None
    }
}

/// Per-asset patterns for the Lens/webcam test: a checker screen layer and a
/// striped webcam layer, so a warp of either is visible per-pixel.
struct LensSource {
    screen: Vec<u8>,
    webcam: Vec<u8>,
}

impl LensSource {
    fn new() -> Self {
        let mut screen = Vec::with_capacity(64 * 64 * 4);
        let mut webcam = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let value = if (x / 4 + y / 4) % 2 == 0 { 240 } else { 24 };
                screen.extend_from_slice(&[value, 255 - value, 128, 255]);
                let stripe = if (x / 2) % 2 == 0 { 230 } else { 30 };
                webcam.extend_from_slice(&[stripe, 90, 255 - stripe, 255]);
            }
        }
        Self { screen, webcam }
    }
}

impl FrameSource for LensSource {
    fn frame<'a>(&'a self, asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
        let pixels = if asset.as_str() == "webcam-asset" {
            &self.webcam
        } else {
            &self.screen
        };
        Some(FrameRef::rgba(pixels, 64, 64))
    }

    fn frame_key(&self, _asset: &AssetId, _time: f64) -> Option<u64> {
        Some(1)
    }
}

fn scene(width: u32, height: u32) -> Scene {
    Scene {
        width,
        height,
        time: 0.0,
        background: SceneBackground {
            kind: BackgroundType::Color,
            from: String::from("#000000"),
            to: String::from("#000000"),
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
        camera: ezdit_scene::Camera::identity(),
        spotlight: ezdit_scene::SceneSpotlight::default(),
        lens: ezdit_scene::SceneLens::default(),
    }
}

fn layer(asset: &str) -> SceneLayer {
    SceneLayer {
        id: ClipId::from("clip"),
        asset_id: AssetId::from(asset),
        source_time: 0.0,
        x: 40.0,
        y: 13.0,
        width: 80.0,
        height: 64.0,
        rotation: 0.12,
        radius: 14.0,
        opacity: 1.0,
        shadow_opacity: 0.35,
        shadow_blur: 12.0,
        shadow_offset_y: 4.0,
        mask_kind: 0,
        mask_next_kind: 0,
        mask_morph: 0.0,
        mask_radius: 14.0,
        mask_feather: 1.5,
        frame: 0,
        frame_pad: 0.0,
        frame_color: String::from("#0b0f14"),
        border_width: 0.0,
        border_color: String::from("#ffffff"),
        matte: false,
        matte_softness: 0.35,
        cursor_style: CursorStyle::Precise,
        cursor_size: 1.0,
        ..SceneLayer::default()
    }
}

fn render(scene: &Scene, source: &dyn FrameSource) -> (u32, u32, Vec<u8>) {
    render_with(scene, source, &RenderOptions::default())
}

fn render_with(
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
    let total: u64 = reference
        .as_raw()
        .iter()
        .zip(pixels)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    let mean = total as f64 / pixels.len() as f64;
    assert!(
        mean <= 6.0,
        "{name}: mean absolute error {mean:.2} exceeds 6.0 (update the reference only for \
         intentional visual changes)"
    );
}

#[test]
fn solid_background_matches_the_authored_colour() {
    let mut scene = scene(160, 90);
    scene.background.from = String::from("#3366cc");
    let (width, height, pixels) = render(&scene, &NoFrames);
    compare("solid_background", width, height, &pixels);
    // The vignette leaves the centre at the authored colour.
    let centre = ((height / 2 * width + width / 2) * 4) as usize;
    let pixel = &pixels[centre..centre + 4];
    for (channel, expected) in [51i16, 102, 204].into_iter().enumerate() {
        assert!(
            (i16::from(pixel[channel]) - expected).abs() <= 1,
            "channel {channel}"
        );
    }
}

#[test]
fn gradient_background_matches_reference() {
    let mut scene = scene(160, 90);
    scene.background.kind = BackgroundType::Gradient;
    scene.background.from = String::from("#000000");
    scene.background.to = String::from("#ffffff");
    scene.background.angle = 0.4;
    let (width, height, pixels) = render(&scene, &NoFrames);
    compare("gradient_background", width, height, &pixels);
}

#[test]
fn animated_preset_matches_reference() {
    let mut scene = scene(160, 90);
    scene.time = 1.5;
    scene.background.kind = BackgroundType::Gradient;
    scene.background.from = String::from("#101820");
    scene.background.to = String::from("#f0a020");
    scene.background.preset = 0;
    let (width, height, pixels) = render(&scene, &NoFrames);
    compare("preset_aurora", width, height, &pixels);
}

#[test]
fn sdf_layer_matches_reference() {
    let mut scene = scene(160, 90);
    scene.layers.push(layer("asset-a"));
    scene.layer_count = 1;
    let source = TestSource::checker();
    let (width, height, pixels) = render(&scene, &source);
    compare("sdf_layer", width, height, &pixels);
}

#[test]
fn nv12_layer_matches_reference() {
    let mut scene = scene(160, 90);
    scene.layers.push(layer("asset-nv12"));
    scene.layer_count = 1;
    let source = TestSource::nv12();
    let (width, height, pixels) = render(&scene, &source);
    compare("nv12_layer", width, height, &pixels);
}

#[test]
fn black_fade_dims_the_frame() {
    let mut scene = scene(160, 90);
    scene.background.from = String::from("#ffffff");
    scene.blackout = 0.5;
    let (width, height, pixels) = render(&scene, &NoFrames);
    let centre = ((height / 2 * width + width / 2) * 4) as usize;
    let pixel = &pixels[centre..centre + 4];
    for (channel, value) in pixel.iter().take(3).enumerate() {
        assert!((i16::from(*value) - 128).abs() <= 2, "channel {channel}");
    }
}

#[test]
fn blurred_media_background_matches_reference() {
    let mut scene = scene(160, 90);
    scene.background.kind = BackgroundType::Video;
    scene.background.asset_id = Some(AssetId::from("asset-bg"));
    scene.background.blur = 60.0;
    let source = TestSource::checker();
    let (width, height, pixels) = render(&scene, &source);
    compare("blurred_media_background", width, height, &pixels);
}

struct TestMatte {
    frame: ezdit_scene::MatteFrame,
}

impl ezdit_scene::MatteSource for TestMatte {
    fn matte(&self, _clip: &ClipId, _source_time: f64) -> Option<&ezdit_scene::MatteFrame> {
        Some(&self.frame)
    }
}

#[test]
fn matte_background_blur_keeps_speaker_sharp_and_blurs_background() {
    fn green_stddev(pixels: &[u8], width: u32) -> f64 {
        // Sample the layer interior (layer at x=40, y=13, 80x64, no rotation
        // overrides below keep the sample region inside the layer).
        let mut values = Vec::new();
        for y in 25..65u32 {
            for x in 50..110u32 {
                values.push(f64::from(pixels[((y * width + x) * 4 + 1) as usize]));
            }
        }
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        (values
            .iter()
            .map(|value| (value - mean).powi(2))
            .sum::<f64>()
            / values.len() as f64)
            .sqrt()
    }

    let make_scene = |alpha: u8| {
        let mut scene = scene(160, 90);
        scene.background.from = String::from("#3366cc");
        let mut layer = layer("asset-a");
        layer.matte = true;
        layer.background_blur = true;
        layer.background_blur_strength = 1.0;
        layer.matte_softness = 0.1;
        layer.rotation = 0.0;
        layer.radius = 0.0;
        scene.layers.push(layer);
        scene.layer_count = 1;
        let matte = TestMatte {
            frame: ezdit_scene::MatteFrame {
                width: 4,
                height: 4,
                alpha: vec![alpha; 16],
            },
        };
        (scene, matte)
    };
    let source = TestSource::noise();

    // Person everywhere (alpha 255): the speaker stays pixel-sharp, identical
    // to rendering without any matte, and keeps the source's full contrast.
    let (scene, matte) = make_scene(255);
    let options = RenderOptions {
        matte_source: Some(&matte),
        ..RenderOptions::default()
    };
    let (width, _height, sharp_pixels) = render_with(&scene, &source, &options);
    let (_, _, plain_pixels) = render_with(&scene, &source, &RenderOptions::default());
    assert_eq!(
        sharp_pixels, plain_pixels,
        "the speaker must render sharp under background blur"
    );
    let sharp = green_stddev(&sharp_pixels, width);

    // No person anywhere (alpha 0): the background is blurred, not cut out —
    // contrast collapses toward the local average instead of showing the
    // scene background colour.
    let (scene, matte) = make_scene(0);
    let options = RenderOptions {
        matte_source: Some(&matte),
        ..RenderOptions::default()
    };
    let (width, _height, blurred_pixels) = render_with(&scene, &source, &options);
    let blurred = green_stddev(&blurred_pixels, width);
    assert!(
        blurred < sharp * 0.6,
        "background should blur (stddev {blurred:.1} < sharp {sharp:.1} x 0.6)"
    );
}

#[test]
fn lens_warp_never_touches_webcam_layers() {
    fn make_scene(lens: ezdit_scene::SceneLens) -> Scene {
        let mut scene = scene(200, 120);
        scene.lens = lens;
        let mut screen = layer("screen-asset");
        screen.x = 0.0;
        screen.y = 0.0;
        screen.width = 200.0;
        screen.height = 120.0;
        screen.rotation = 0.0;
        screen.radius = 0.0;
        screen.shadow_opacity = 0.0;
        let mut webcam = layer("webcam-asset");
        webcam.is_webcam = true;
        webcam.x = 150.0;
        webcam.y = 10.0;
        webcam.width = 40.0;
        webcam.height = 30.0;
        webcam.rotation = 0.0;
        webcam.radius = 0.0;
        webcam.mask_radius = 0.0;
        webcam.shadow_opacity = 0.0;
        scene.layers = vec![screen, webcam];
        scene.layer_count = 2;
        scene
    }
    fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let start = ((y * width + x) * 4) as usize;
        pixels[start..start + 4].try_into().expect("pixel")
    }

    let source = LensSource::new();
    let plain = make_scene(ezdit_scene::SceneLens::default());
    // Lens centred on the opposite corner: the webcam sits where the warp
    // (and vignette) would be strongest if it were applied to it.
    let lensed = make_scene(ezdit_scene::SceneLens {
        distortion: 0.45,
        vignette: 0.8,
        center_x: 0.0,
        center_y: 0.0,
    });
    let (width, _height, plain_pixels) = render(&plain, &source);
    let (_, _, lensed_pixels) = render(&lensed, &source);

    // The webcam interior is pixel-identical with and without the lens: it
    // is drawn after the post pass, undistorted (allow 1 LSB for the extra
    // identity copy on the plain path).
    let mut max_diff = 0i32;
    for y in 16..34u32 {
        for x in 158..182u32 {
            let plain = pixel(&plain_pixels, width, x, y);
            let lensed = pixel(&lensed_pixels, width, x, y);
            for channel in 0..4 {
                max_diff =
                    max_diff.max((i32::from(plain[channel]) - i32::from(lensed[channel])).abs());
            }
        }
    }
    assert!(
        max_diff <= 1,
        "webcam pixels must not be lens-warped (max channel diff {max_diff})"
    );

    // Sanity: the lens really did warp the screen underneath, away from the
    // webcam, otherwise the assertion above would be vacuous.
    let mut differing = 0u32;
    let mut sampled = 0u32;
    for y in (50..90u32).step_by(4) {
        for x in (10..60u32).step_by(4) {
            sampled += 1;
            let plain = pixel(&plain_pixels, width, x, y);
            let lensed = pixel(&lensed_pixels, width, x, y);
            if plain
                .iter()
                .zip(lensed.iter())
                .any(|(a, b)| (*a as i32 - *b as i32).abs() > 8)
            {
                differing += 1;
            }
        }
    }
    assert!(
        differing > sampled / 2,
        "lens must warp the screen layer ({differing}/{sampled} samples differ)"
    );
}

#[test]
fn spotlight_never_dims_webcam_layers() {
    fn make_scene(spotlight: ezdit_scene::SceneSpotlight) -> Scene {
        let mut scene = scene(200, 120);
        scene.spotlight = spotlight;
        let mut screen = layer("screen-asset");
        screen.x = 0.0;
        screen.y = 0.0;
        screen.width = 200.0;
        screen.height = 120.0;
        screen.rotation = 0.0;
        screen.radius = 0.0;
        screen.shadow_opacity = 0.0;
        let mut webcam = layer("webcam-asset");
        webcam.is_webcam = true;
        webcam.x = 150.0;
        webcam.y = 10.0;
        webcam.width = 40.0;
        webcam.height = 30.0;
        webcam.rotation = 0.0;
        webcam.radius = 0.0;
        webcam.mask_radius = 0.0;
        webcam.shadow_opacity = 0.0;
        scene.layers = vec![screen, webcam];
        scene.layer_count = 2;
        scene
    }
    fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let start = ((y * width + x) * 4) as usize;
        pixels[start..start + 4].try_into().expect("pixel")
    }

    let source = LensSource::new();
    let plain = make_scene(ezdit_scene::SceneSpotlight::default());
    // Spotlight centred on the opposite corner with a small radius, so the
    // webcam sits deep in the dimmed surround if it were ever dimmed.
    let spotted = make_scene(ezdit_scene::SceneSpotlight {
        enabled: true,
        center_x: 0.0,
        center_y: 0.0,
        radius: 25.0,
        feather: 15.0,
        dim: 0.85,
    });
    let (width, _height, plain_pixels) = render(&plain, &source);
    let (_, _, spotted_pixels) = render(&spotted, &source);

    // The webcam interior is pixel-identical with and without the spotlight:
    // it is drawn after the post pass, bright and un-dimmed (allow 1 LSB for
    // the extra identity copy on the plain path).
    let mut max_diff = 0i32;
    for y in 16..34u32 {
        for x in 158..182u32 {
            let plain = pixel(&plain_pixels, width, x, y);
            let spotted = pixel(&spotted_pixels, width, x, y);
            for channel in 0..4 {
                max_diff =
                    max_diff.max((i32::from(plain[channel]) - i32::from(spotted[channel])).abs());
            }
        }
    }
    assert!(
        max_diff <= 1,
        "webcam pixels must not be spotlight-dimmed (max channel diff {max_diff})"
    );

    // Sanity: the spotlight really did dim the screen underneath, away from
    // the webcam, otherwise the assertion above would be vacuous.
    let mut differing = 0u32;
    let mut sampled = 0u32;
    for y in (60..110u32).step_by(4) {
        for x in (80..140u32).step_by(4) {
            sampled += 1;
            let plain = pixel(&plain_pixels, width, x, y);
            let spotted = pixel(&spotted_pixels, width, x, y);
            if plain
                .iter()
                .zip(spotted.iter())
                .any(|(a, b)| (*a as i32 - *b as i32).abs() > 8)
            {
                differing += 1;
            }
        }
    }
    assert!(
        differing > sampled / 2,
        "spotlight must dim the screen layer ({differing}/{sampled} samples differ)"
    );
}

#[test]
fn frame_time_bench() {
    let mut scene = scene(640, 360);
    scene.layers.push(layer("asset-a"));
    scene.layer_count = 1;
    let source = TestSource::checker();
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
    // Warm pipelines and uploads, then measure 30 frames.
    for _ in 0..5 {
        compositor
            .render(
                &scene,
                &source,
                &RenderOptions::default(),
                &target.render_target(),
            )
            .expect("warmup");
    }
    let _ = context.device.poll(wgpu::PollType::wait_indefinitely());
    let started = Instant::now();
    let frames = 30;
    for _ in 0..frames {
        compositor
            .render(
                &scene,
                &source,
                &RenderOptions::default(),
                &target.render_target(),
            )
            .expect("frame");
    }
    let _ = context.device.poll(wgpu::PollType::wait_indefinitely());
    let average = started.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
    println!("ezdit-render 640x360: {average:.2} ms per frame");
    assert!(average.is_finite() && average > 0.0);
}

#[test]
fn unsupported_target_formats_are_reported() {
    let scene = scene(16, 16);
    let context = ezdit_render::GpuContext::new().expect("headless adapter");
    let target = OffscreenTarget::new(&context.device, 16, 16, wgpu::TextureFormat::Rgba8Unorm)
        .expect("target");
    let mut compositor = Compositor::new(context.device.clone(), context.queue.clone());
    let mut render_target = target.render_target();
    render_target.format = wgpu::TextureFormat::Rgba32Float;
    let error = compositor
        .render(&scene, &NoFrames, &RenderOptions::default(), &render_target)
        .expect_err("unsupported format");
    assert!(error.to_string().contains("not supported"));
}
