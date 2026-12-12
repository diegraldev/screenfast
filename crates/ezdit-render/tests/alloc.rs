//! Counting-allocator guard for the overlay pass planning path.
//!
//! The GPU command encoder and text rasterisation legitimately allocate, but the steady-state
//! per-frame overlay work must not: cursor metrics, post uniforms, blur geometry and caption/chip
//! fingerprints all run 300 frames in a row with zero heap traffic.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ezdit_core::CursorShape;
use ezdit_model::{
    BlurBlock, BlurBlockId, BlurFollowMode, Caption, CaptionId, CaptionWord, CursorStyle,
    KeystrokeChip, KeystrokeId, KeystrokeKind,
};
use ezdit_render::blur_pass::BlurDraw;
use ezdit_render::cursor_pass::CursorDrawInput;
use ezdit_render::post::PostParams;
use ezdit_scene::blur::BlurContext;
use ezdit_scene::math::{MotionBlurSample, write_motion_blur_sample};
use ezdit_scene::{
    BlurSample, RenderCursor, Scene, SceneBackground, SceneSpotlight, write_blur_sample,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

struct CountingAllocator;

// SAFETY: delegates every allocation to the system allocator and only increments a counter.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `layout` comes straight from the allocator contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` was allocated by `System` with the same layout.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: forwarded verbatim to the system allocator.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn scene() -> Scene {
    Scene {
        width: 1920,
        height: 1080,
        time: 1.0,
        background: SceneBackground::default(),
        layers: Vec::new(),
        layer_count: 0,
        blackout: 0.0,
        motion_blur: 0.6,
        cursor_enabled: true,
        camera: ezdit_scene::Camera {
            scale: 1.4,
            center_x: 900.0,
            center_y: 500.0,
            velocity_x: 120.0,
            velocity_y: -80.0,
            velocity_scale: 0.1,
            tilt_x: 0.0,
            tilt_y: 0.0,
            perspective: 0.0,
            tilt_z: 0.0,
            window_offset_x: 0.0,
            window_offset_y: 0.0,
            window_lift: 0.0,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            shadow_lift: 0.0,
            bg_offset_x: 0.0,
            bg_offset_y: 0.0,
            bg_scale: 1.0,
            bg_blur_boost: 0.0,
            lens_distortion: 0.0,
            lens_vignette: 0.0,
        },
        lens: ezdit_scene::SceneLens::default(),
        spotlight: SceneSpotlight {
            enabled: true,
            center_x: 800.0,
            center_y: 450.0,
            radius: 300.0,
            feather: 90.0,
            dim: 0.5,
        },
    }
}

fn caption() -> Caption {
    Caption {
        id: CaptionId::from("c1"),
        start: 0.0,
        end: 5.0,
        text: String::from("steady state"),
        words: vec![
            CaptionWord {
                text: String::from("steady"),
                start: 0.0,
                end: 1.0,
            },
            CaptionWord {
                text: String::from("state"),
                start: 1.0,
                end: 2.0,
            },
        ],
        style: None,
        extra: Default::default(),
    }
}

fn chip() -> KeystrokeChip {
    KeystrokeChip {
        id: KeystrokeId::from("k1"),
        start: 0.0,
        end: 5.0,
        text: String::from("Cmd+P"),
        kind: KeystrokeKind::Shortcut,
        keys: vec![String::from("Cmd"), String::from("P")],
        modifiers: Default::default(),
        key_count: 2,
        extra: Default::default(),
    }
}

fn blur_block() -> BlurBlock {
    BlurBlock {
        id: BlurBlockId::from("b1"),
        start: 0.0,
        duration: 5.0,
        x: 0.4,
        y: 0.5,
        width: 0.3,
        height: 0.2,
        rotation: 4.0,
        strength: 1.0,
        feather: 0.1,
        radius: Some(0.2),
        follow: BlurFollowMode::Fixed,
        fade: None,
        extra: Default::default(),
    }
}

#[test]
fn overlay_planning_does_not_allocate_over_300_frames() {
    let scene = scene();
    let caption = caption();
    let chip = chip();
    let block = blur_block();
    let cursor = RenderCursor {
        x: 0.4,
        y: 0.45,
        visible: true,
        style: CursorStyle::Precise,
        shape: CursorShape::Arrow,
        blur_active: true,
        blur_angle: 0.4,
        blur_strength: 0.8,
        blur_length: 0.4,
        ripple_active: true,
        ripple_x: 0.4,
        ripple_y: 0.45,
        ripple_progress: 0.5,
        ripple_opacity: 0.7,
        ..RenderCursor::default()
    };
    let viewport = ezdit_core::Viewport {
        offset_x: 0.0,
        offset_y: 0.0,
        scale: 1.0,
    };
    let mut input = CursorDrawInput::default();
    let mut params = PostParams::default();
    let mut sample = MotionBlurSample::default();
    let mut blur = BlurSample::default();
    let mut draw = BlurDraw::default();
    let mut context = BlurContext {
        width: 1920.0,
        height: 1080.0,
        cursor: Some(ezdit_core::Point::new(0.4, 0.45)),
        zoom_focus: Some(ezdit_core::Point::new(0.47, 0.46)),
    };

    // Warm every buffer and cached string before measuring.
    input.write(&scene, viewport, &cursor, 1920, 1080);
    write_motion_blur_sample(
        &mut sample,
        &scene.camera,
        1.0 / 60.0,
        1.0,
        1.0,
        1920.0,
        1080.0,
        scene.motion_blur,
    );
    params.write_motion_blur(&sample, 1920, 1080);
    params.write_spotlight(&scene.spotlight, 0.0, 0.0, 1.0);
    write_blur_sample(&mut blur, &block, scene.time, &context);
    draw.write(&blur, 0.0, 0.0, 1.0, 1920, 1080);
    let _ = ezdit_render::caption_pass::caption_fingerprint(&caption, 1);
    let _ = ezdit_render::keystroke_pass::chip_fingerprint(&chip);

    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for frame in 0..300 {
        let time = 1.0 + f64::from(frame) * 0.001;
        input.write(&scene, viewport, &cursor, 1920, 1080);
        write_motion_blur_sample(
            &mut sample,
            &scene.camera,
            1.0 / 60.0,
            1.0,
            1.0,
            1920.0,
            1080.0,
            scene.motion_blur,
        );
        params.write_motion_blur(&sample, 1920, 1080);
        params.write_spotlight(&scene.spotlight, 0.0, 0.0, 1.0);
        context.cursor = Some(ezdit_core::Point::new(0.4, 0.45));
        write_blur_sample(&mut blur, &block, time, &context);
        draw.write(&blur, 0.0, 0.0, 1.0, 1920, 1080);
        let _ = ezdit_render::caption_pass::caption_fingerprint(&caption, 1);
        let _ = ezdit_render::keystroke_pass::chip_fingerprint(&chip);
    }
    let allocated = ALLOCATIONS.load(Ordering::Relaxed) - before;
    assert_eq!(
        allocated, 0,
        "overlay planning allocated {allocated} times over 300 frames"
    );
}
