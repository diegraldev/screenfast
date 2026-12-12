#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

//! Counting-allocator guard for the steady-state scene builder.
//!
//! The preview and export loops must not allocate per frame: the layer pool, background strings
//! and mask scratch are all reused. This test builds a scene once to warm the pool, then asserts
//! that further builds at changing times allocate nothing.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ezdit_model::{
    Canvas, Clip, ClipEffects, ClipKeyframes, ClipKind, MaskShape, MaskStyle, Project, ProjectId,
    Track, TrackKind, Transform,
};
use ezdit_scene::{BuildSceneOptions, SceneBuilder};

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static COUNTING: AtomicBool = AtomicBool::new(false);

struct CountingAllocator;

// SAFETY: delegates every allocation to the system allocator and only increments a counter.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: `layout` comes straight from the allocator contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` was allocated by `System` with the same layout.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: forwarded verbatim to the system allocator.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn transform(x: f64, y: f64, width: f64, height: f64) -> Transform {
    Transform {
        x,
        y,
        width,
        height,
        scale: 1.0,
        rotation: 0.0,
        opacity: 1.0,
        radius: 18.0,
    }
}

fn clip(id: &str, kind: ClipKind, start: f64, duration: f64) -> Clip {
    Clip {
        id: id.into(),
        name: id.into(),
        kind,
        start,
        duration,
        source_in: 0.0,
        media_id: None,
        transform: transform(120.0, 90.0, 1600.0, 900.0),
        keyframes: ClipKeyframes::default(),
        volume: 1.0,
        fade_in: 0.0,
        fade_out: 0.0,
        video_fade_in: 0.2,
        video_fade_out: 0.2,
        crossfade: None,
        muted: false,
        effects: ClipEffects {
            cursor: true,
            motion_blur: 0.5,
            ..ClipEffects::default()
        },
        shadow: None,
        crop: None,
        mask: Some(MaskStyle {
            shape: MaskShape::Rounded,
            radius: Some(24.0),
            feather: Some(3.0),
            border_width: Some(2.0),
            border_color: Some("#ffffff".into()),
            keyframes: None,
        }),
        frame: None,
        extra: serde_json::Map::new(),
    }
}

fn project() -> Project {
    Project {
        version: ezdit_model::PROJECT_VERSION,
        id: ProjectId::from("alloc"),
        name: "Alloc".into(),
        created_at: String::new(),
        updated_at: String::new(),
        canvas: Canvas {
            width: 1920,
            height: 1080,
            fps: 60.0,
        },
        background: ezdit_model::Background::default(),
        tracks: vec![
            Track {
                id: "video".into(),
                kind: TrackKind::Video,
                name: "Video".into(),
                muted: false,
                locked: false,
                clips: vec![
                    clip("first", ClipKind::Screen, 0.0, 4.0),
                    clip("second", ClipKind::Webcam, 4.0, 4.0),
                ],
                extra: serde_json::Map::new(),
            },
            Track {
                id: "audio".into(),
                kind: TrackKind::Audio,
                name: "Audio".into(),
                muted: false,
                locked: false,
                clips: vec![clip("narration", ClipKind::Audio, 0.0, 8.0)],
                extra: serde_json::Map::new(),
            },
        ],
        captions: Vec::new(),
        zooms: None,
        blurs: None,
        camera_focus: Vec::new(),
        keystrokes: None,
        keystroke_style: None,
        assets: None,
        extra: serde_json::Map::new(),
    }
}

#[test]
fn scene_builder_does_not_allocate_in_steady_state() {
    let project = project();
    let options = BuildSceneOptions::default();
    let mut builder = SceneBuilder::new(project.canvas.width, project.canvas.height);

    // Warm up the layer pool and every reusable string at each clip boundary.
    for step in 0..32 {
        builder.build(&project, f64::from(step) * 0.25, &options);
    }

    let before = ALLOCATIONS.load(Ordering::Relaxed);
    COUNTING.store(true, Ordering::Relaxed);
    for step in 0..100 {
        let time = 4.5 + f64::from(step) * 0.03;
        let scene = builder.build(&project, time, &options);
        assert!(scene.layer_count <= scene.layers.len());
    }
    COUNTING.store(false, Ordering::Relaxed);
    let allocated = ALLOCATIONS.load(Ordering::Relaxed) - before;

    assert_eq!(
        allocated, 0,
        "scene build allocated {allocated} times in steady state"
    );
}
