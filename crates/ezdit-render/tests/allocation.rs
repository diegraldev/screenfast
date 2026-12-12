//! Steady-state allocation guard for the compositor's CPU-side frame inputs.
//!
//! `Compositor::render` itself allocates inside wgpu (command encoders, bind groups), which is
//! outside our control. What we own is everything it reads: cursor uniforms, caption/chip
//! fingerprints and the post-pass samples. Those run once per displayed frame, so this test
//! asserts they reuse their buffers over 300 frames.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ezdit_core::Viewport;
use ezdit_model::{BlurBlock, Caption, KeystrokeChip};
use ezdit_render::caption_pass::caption_fingerprint;
use ezdit_render::cursor_pass::CursorDrawInput;
use ezdit_render::keystroke_pass::chip_fingerprint;
use ezdit_scene::blur::{BlurContext, BlurSample, write_blur_sample};
use ezdit_scene::math::{MotionBlurSample, write_motion_blur_sample};
use ezdit_scene::{Camera, RenderCursor, Scene, SceneLayer};

struct CountingAllocator;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every method forwards to `System` unchanged; the counter is a relaxed atomic bump.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn allocations() -> usize {
    ALLOCATIONS.load(Ordering::Relaxed)
}

fn caption() -> Caption {
    serde_json::from_str(
        r#"{
            "id": "caption-1",
            "start": 0.0,
            "end": 6.0,
            "text": "Ship the demo without leaving the editor",
            "words": [
                { "text": "Ship", "start": 0.0, "end": 0.4 },
                { "text": "the", "start": 0.4, "end": 0.6 },
                { "text": "demo", "start": 0.6, "end": 1.0 }
            ],
            "style": { "size": 44.0, "highlightWord": true }
        }"#,
    )
    .expect("the caption fixture is valid")
}

fn chip() -> KeystrokeChip {
    serde_json::from_str(
        r#"{
            "id": "key-1",
            "start": 0.0,
            "end": 2.0,
            "text": "Cmd + Shift + 5",
            "kind": "shortcut",
            "keys": ["Cmd", "Shift", "5"]
        }"#,
    )
    .expect("the keystroke fixture is valid")
}

fn blur() -> BlurBlock {
    serde_json::from_str(
        r#"{
            "id": "blur-1",
            "start": 0.0,
            "duration": 4.0,
            "x": 0.2,
            "y": 0.3,
            "width": 0.4,
            "height": 0.25,
            "strength": 0.8,
            "feather": 12.0,
            "follow": "cursor"
        }"#,
    )
    .expect("the blur fixture is valid")
}

fn scene() -> Scene {
    Scene {
        width: 1920,
        height: 1080,
        time: 1.0,
        background: Default::default(),
        layers: vec![SceneLayer::default()],
        layer_count: 1,
        blackout: 0.0,
        motion_blur: 0.5,
        cursor_enabled: true,
        camera: Camera::identity(),
        spotlight: Default::default(),
        lens: Default::default(),
    }
}

#[test]
fn three_hundred_frames_of_cpu_inputs_do_not_allocate() {
    let scene = scene();
    let viewport = Viewport {
        offset_x: 0.0,
        offset_y: 0.0,
        scale: 0.5,
    };
    let mut cursor = RenderCursor {
        x: 960.0,
        y: 540.0,
        blur_active: true,
        blur_length: 0.2,
        ripple_active: true,
        ..RenderCursor::default()
    };
    let caption = caption();
    let chip = chip();
    let block = blur();
    let context = BlurContext {
        width: 1920.0,
        height: 1080.0,
        cursor: None,
        zoom_focus: Some(ezdit_core::Point::new(0.5, 0.5)),
    };
    let mut cursor_input = CursorDrawInput::default();
    let mut blur_sample = BlurSample::default();
    let mut motion = MotionBlurSample::default();

    // Warm every scratch buffer and String in the inputs.
    for step in 0..30 {
        let time = f64::from(step) / 60.0;
        cursor.x = 900.0 + f64::from(step);
        cursor_input.write(&scene, viewport, &cursor, 1920, 1080);
        std::hint::black_box(caption_fingerprint(&caption, step % 4));
        std::hint::black_box(chip_fingerprint(&chip));
        write_blur_sample(&mut blur_sample, &block, time, &context);
        write_motion_blur_sample(
            &mut motion,
            &scene.camera,
            1.0 / 60.0,
            viewport.scale,
            viewport.scale,
            1920.0,
            1080.0,
            scene.motion_blur,
        );
    }

    let before = allocations();
    for step in 0..300 {
        let time = f64::from(step) / 60.0;
        cursor.x = 900.0 + f64::from(step);
        cursor_input.write(&scene, viewport, &cursor, 1920, 1080);
        std::hint::black_box(caption_fingerprint(&caption, step % 4));
        std::hint::black_box(chip_fingerprint(&chip));
        write_blur_sample(&mut blur_sample, &block, time, &context);
        write_motion_blur_sample(
            &mut motion,
            &scene.camera,
            1.0 / 60.0,
            viewport.scale,
            viewport.scale,
            1920.0,
            1080.0,
            scene.motion_blur,
        );
    }
    let allocated = allocations() - before;

    assert_eq!(
        allocated, 0,
        "CPU frame inputs allocated {allocated} times over 300 steady-state frames"
    );
}
