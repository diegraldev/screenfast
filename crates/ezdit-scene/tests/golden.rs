#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

//! Golden fixtures captured from the TypeScript reference implementation.
//!
//! Each fixture is an array of `{ name, input, output }` cases. This harness rebuilds the output
//! for every named case and compares it with an absolute numeric tolerance of `1e-6`.

use std::path::PathBuf;

use ezdit_core::Point;
use ezdit_model::{
    Background, BackgroundType, Canvas, Clip, ClipEffects, ClipKeyframes, ClipKind,
    DeviceFrameKind, Easing, Keyframe, MaskShape, MaskStyle, Project, ProjectId, Shadow, Track,
    TrackKind, Transform,
};
use ezdit_scene::blur::{
    BlurBlockInit, BlurContext, BlurSample, DEFAULT_BLUR_RADIUS, create_blur_block,
    normalize_blur_block, resolve_blur_follow, sample_blur_at, smooth_follow_point,
    write_blur_bounds, write_blur_sample,
};
use ezdit_scene::captions::{
    CaptionLayoutOptions, active_word_index, caption_at, caption_block_font, caption_fade_alpha,
    captions_at, captions_opacity_at, layout_caption_blocks, layout_caption_lines,
    resolve_caption_style,
};
use ezdit_scene::keystrokes::{
    DEFAULT_KEYSTROKE_OPACITY, DEFAULT_KEYSTROKE_THEME, KEYSTROKE_FONT_STACK,
    KEYSTROKE_REFERENCE_WIDTH, KeystrokeLayoutOptions, active_keystrokes, display_keystroke_text,
    keystroke_font, keystrokes_opacity_at, layout_keystroke_chips, resolve_keystroke_style,
};
use ezdit_scene::layout::{
    MaskResolution, clip_alpha_at, clip_blackout_at, crossfade_duration, crossfade_window,
    device_frame_index, fit_cover_uv, frame_pad_for, mask_kind_index, padding_scale,
    select_camera_clip, write_mask_resolution, write_spotlight,
};
use ezdit_scene::math::MotionBlurSample;
use ezdit_scene::math::{
    Interpolation, camera_from_keyframes, ease_in_out, evaluate_keyframes, log_lerp,
    motion_blur_sample, smoothstep, write_camera, write_motion_blur_sample,
};
use ezdit_scene::{
    BuildSceneOptions, Camera, ClipPlacement, Scene, ZoomSpotlightSample, build_scene,
    write_clip_placement,
};
use serde_json::{Value, json};

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("golden")
        .join(format!("{name}.json"))
}

fn fixture(name: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(fixture_path(name))
        .unwrap_or_else(|error| panic!("read {name} fixture: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {name} fixture: {error}"))
}

fn case<'a>(fixture: &'a [Value], name: &str) -> &'a Value {
    fixture
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("missing golden case `{name}`"))
        .get("output")
        .unwrap_or_else(|| panic!("golden case `{name}` has no output"))
}

fn assert_close(path: &str, expected: &Value, actual: &Value) {
    match (expected, actual) {
        (Value::Number(left), Value::Number(right)) => {
            let left = left.as_f64().unwrap_or(f64::NAN);
            let right = right.as_f64().unwrap_or(f64::NAN);
            assert!(
                (left - right).abs() <= 1e-6,
                "{path}: expected {left}, got {right}"
            );
        }
        (Value::String(left), Value::String(right)) => {
            assert_eq!(left, right, "{path}: string mismatch");
        }
        (Value::Bool(left), Value::Bool(right)) => {
            assert_eq!(left, right, "{path}: bool mismatch");
        }
        (Value::Null, Value::Null) => {}
        (Value::Array(left), Value::Array(right)) => {
            assert_eq!(left.len(), right.len(), "{path}: length mismatch");
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                assert_close(&format!("{path}[{index}]"), left, right);
            }
        }
        (Value::Object(left), Value::Object(right)) => {
            let mut left_keys: Vec<&String> = left.keys().collect();
            let mut right_keys: Vec<&String> = right.keys().collect();
            left_keys.sort();
            right_keys.sort();
            assert_eq!(left_keys, right_keys, "{path}: key mismatch");
            for key in left_keys {
                assert_close(&format!("{path}.{key}"), &left[key], &right[key]);
            }
        }
        _ => panic!("{path}: shape mismatch: expected {expected}, got {actual}"),
    }
}

fn check(name: &str, case_name: &str, actual: &Value) {
    let fixture = fixture(name);
    let expected = case(&fixture, case_name);
    assert_close(&format!("{name}/{case_name}"), expected, actual);
}

fn demo_project() -> Project {
    let transform = |x: f64, y: f64, width: f64, height: f64, radius: f64| Transform {
        x,
        y,
        width,
        height,
        scale: 1.0,
        rotation: 0.0,
        opacity: 1.0,
        radius,
    };
    let clip = |id: &str,
                name: &str,
                kind: ClipKind,
                duration: f64,
                transform: Transform,
                extras: (Option<MaskStyle>, Option<Shadow>)| Clip {
        id: id.into(),
        name: name.into(),
        kind,
        start: 0.0,
        duration,
        source_in: 0.0,
        media_id: None,
        transform,
        keyframes: ClipKeyframes::default(),
        volume: 1.0,
        fade_in: 0.15,
        fade_out: 0.15,
        video_fade_in: 0.0,
        video_fade_out: 0.0,
        crossfade: None,
        muted: false,
        effects: ClipEffects {
            cursor: kind == ClipKind::Screen,
            ..ClipEffects::default()
        },
        shadow: extras.1,
        crop: None,
        mask: extras.0,
        frame: None,
        extra: serde_json::Map::new(),
    };

    Project {
        version: ezdit_model::PROJECT_VERSION,
        id: ProjectId::from("demo"),
        name: "Demo — Ship faster".into(),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        canvas: Canvas {
            width: 1920,
            height: 1080,
            fps: 60.0,
        },
        background: Background {
            kind: BackgroundType::Gradient,
            from: "#151513".into(),
            to: "#10100f".into(),
            angle: 135.0,
            blur: 0.0,
            padding: Some(0.0),
            ..Background::default()
        },
        tracks: vec![
            Track {
                id: "track-webcam".into(),
                kind: TrackKind::Video,
                name: "Webcam".into(),
                muted: false,
                locked: false,
                clips: vec![clip(
                    "clip-webcam",
                    "Webcam",
                    ClipKind::Webcam,
                    27.0,
                    transform(1512.0, 672.0, 360.0, 360.0, 18.0),
                    (
                        Some(MaskStyle {
                            shape: MaskShape::Circle,
                            radius: None,
                            feather: Some(2.0),
                            border_width: Some(3.0),
                            border_color: Some("#ffffff".into()),
                            keyframes: None,
                        }),
                        Some(Shadow {
                            opacity: Some(0.45),
                            blur: None,
                            offset_y: None,
                        }),
                    ),
                )],
                extra: serde_json::Map::new(),
            },
            Track {
                id: "track-screen".into(),
                kind: TrackKind::Video,
                name: "Screen".into(),
                muted: false,
                locked: false,
                clips: vec![clip(
                    "clip-screen",
                    "Screen recording",
                    ClipKind::Screen,
                    27.0,
                    transform(0.0, 0.0, 1920.0, 1080.0, 0.0),
                    (None, None),
                )],
                extra: serde_json::Map::new(),
            },
            Track {
                id: "track-mic".into(),
                kind: TrackKind::Audio,
                name: "Microphone".into(),
                muted: false,
                locked: false,
                clips: vec![clip(
                    "clip-mic",
                    "Narration",
                    ClipKind::Audio,
                    27.0,
                    transform(0.0, 0.0, 0.0, 0.0, 18.0),
                    (None, None),
                )],
                extra: serde_json::Map::new(),
            },
            Track {
                id: "track-system".into(),
                kind: TrackKind::Audio,
                name: "System audio".into(),
                muted: true,
                locked: false,
                clips: Vec::new(),
                extra: serde_json::Map::new(),
            },
        ],
        captions: Vec::new(),
        zooms: Some(Vec::new()),
        blurs: None,
        camera_focus: Vec::new(),
        keystrokes: None,
        keystroke_style: None,
        assets: None,
        extra: serde_json::Map::new(),
    }
}

fn keyframe(time: f64, value: f64) -> Keyframe {
    Keyframe {
        time,
        value,
        easing: None,
    }
}

fn camera_keys() -> ClipKeyframes {
    ClipKeyframes {
        scale: Some(vec![keyframe(0.0, 1.0), keyframe(1.0, 2.0)]),
        x: Some(vec![keyframe(0.0, 0.0), keyframe(1.0, 100.0)]),
        y: Some(vec![keyframe(0.0, 100.0), keyframe(1.0, 200.0)]),
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_else(|error| panic!("serialise golden value: {error}"))
}

#[test]
fn render_math_fixture() {
    check(
        "render-math",
        "primitives",
        &json!({
            "easeInOut": ([0.0, 0.5, 1.0, 1.5].map(ease_in_out)),
            "smoothstep": smoothstep(0.0, 1.0, 0.25),
            "logLerp": [log_lerp(1.0, 4.0, 0.5), log_lerp(2.0, 2.0, 0.7)],
        }),
    );

    let track = [keyframe(0.0, 1.0), keyframe(1.0, 3.0), keyframe(2.0, 5.0)];
    let scaling = [keyframe(0.0, 1.0), keyframe(1.0, 9.0)];
    let eased = [
        Keyframe {
            time: 0.0,
            value: 0.0,
            easing: Some(Easing::EaseInOut),
        },
        keyframe(1.0, 10.0),
    ];
    check(
        "render-math",
        "evaluateKeyframes",
        &json!({
            "fallback": evaluate_keyframes(None, 0.5, 7.0, Interpolation::Linear),
            "clamped": ([-1.0, 9.0].map(|time| evaluate_keyframes(Some(&track), time, 0.0, Interpolation::Linear))),
            "scaling": [
                evaluate_keyframes(Some(&scaling), 0.5, 1.0, Interpolation::Linear),
                evaluate_keyframes(Some(&scaling), 0.5, 1.0, Interpolation::Log),
            ],
            "eased": evaluate_keyframes(Some(&eased), 0.25, 0.0, Interpolation::Linear),
        }),
    );

    let keys = camera_keys();
    let camera = camera_from_keyframes(Some(&keys), 0.5, 1920.0, 1080.0, None);
    let velocity = camera_from_keyframes(Some(&keys), 0.5, 1920.0, 1080.0, Some(0.25));
    let mut written = Camera::centered(960.0, 540.0);
    write_camera(&mut written, Some(&keys), 0.5, 1920.0, 1080.0, Some(0.25));
    check(
        "render-math",
        "camera",
        &json!({
            "camera": to_value(&camera),
            "velocity": to_value(&velocity),
            "written": to_value(&written),
        }),
    );

    check(
        "render-math",
        "motionBlur",
        &json!({
            "motionBlurSample": to_value(&motion_blur_sample(&velocity, 1.0 / 60.0, 1.0, 1.0, 1920.0, 1080.0, 1.0)),
            "still": to_value(&motion_blur_sample(&Camera::centered(960.0, 540.0), 1.0 / 60.0, 1.0, 1.0, 1920.0, 1080.0, 1.0)),
            "gain": to_value(&motion_blur_sample(&velocity, 1.0 / 60.0, 1.0, 1.0, 1920.0, 1080.0, 0.25)),
        }),
    );
}

#[test]
fn render_layout_fixture() {
    let crop = ezdit_model::CropRect {
        x: 0.0,
        y: 0.0,
        width: 0.5,
        height: 1.0,
    };
    check(
        "render-layout",
        "cover",
        &json!({
            "cover": to_value(&fit_cover_uv(1600.0, 900.0, 900.0, 900.0, None)),
            "crop": to_value(&fit_cover_uv(1600.0, 900.0, 900.0, 900.0, Some(&crop))),
            "invalid": to_value(&fit_cover_uv(0.0, 0.0, 100.0, 100.0, None)),
        }),
    );

    check(
        "render-layout",
        "paddingAndIds",
        &json!({
            "padding": [padding_scale(None), padding_scale(Some(50.0)), padding_scale(Some(100.0))],
            "masks": [
                mask_kind_index(MaskShape::Rounded),
                mask_kind_index(MaskShape::Circle),
                mask_kind_index(MaskShape::Square),
                mask_kind_index(MaskShape::Rectangle),
                mask_kind_index(MaskShape::Full),
            ],
            "frames": [
                device_frame_index(None),
                device_frame_index(Some(DeviceFrameKind::Macos)),
                device_frame_index(Some(DeviceFrameKind::Browser)),
                device_frame_index(Some(DeviceFrameKind::Laptop)),
                device_frame_index(Some(DeviceFrameKind::Phone)),
            ],
            "framePad": [
                frame_pad_for(None, 1920.0, 1080.0),
                frame_pad_for(Some(DeviceFrameKind::Macos), 1920.0, 1080.0),
            ],
        }),
    );

    let fixture = fixture("render-layout");
    let case = fixture
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some("crossfades"))
        .and_then(|entry| entry.get("input"))
        .cloned()
        .expect("crossfade input");
    let previous: Clip = serde_json::from_value(case["previous"].clone()).expect("previous clip");
    let next: Clip = serde_json::from_value(case["next"].clone()).expect("next clip");
    let track = Track {
        id: "track-video".into(),
        kind: TrackKind::Video,
        name: "track-video".into(),
        muted: false,
        locked: false,
        clips: vec![previous.clone(), next.clone()],
        extra: serde_json::Map::new(),
    };
    let explicit_left = fill_screen_clip("left", 0.0, 4.0, None);
    let explicit_right = fill_screen_clip("right", 3.0, 4.0, Some(1.0));
    let explicit = Track {
        id: "track-video".into(),
        kind: TrackKind::Video,
        name: "track-video".into(),
        muted: false,
        locked: false,
        clips: vec![explicit_left.clone(), explicit_right.clone()],
        extra: serde_json::Map::new(),
    };
    check(
        "render-layout",
        "crossfades",
        &json!({
            "duration": crossfade_duration(&previous, &next),
            "window": to_value(&crossfade_window(&previous, &next)),
            "alphas": [
                clip_alpha_at(&track, &previous, 1.5),
                clip_alpha_at(&track, &next, 1.5),
                clip_alpha_at(&track, &previous, 2.0),
                clip_alpha_at(&track, &next, 2.0),
                clip_alpha_at(&track, &previous, 2.5),
                clip_alpha_at(&track, &next, 2.5),
                clip_alpha_at(&track, &previous, 1.75),
                clip_alpha_at(&track, &next, 2.25),
            ],
            "blackout": [
                clip_blackout_at(&track, &previous, 1.9),
                clip_blackout_at(&track, &previous, 2.0),
                clip_blackout_at(&track, &previous, 2.1),
                clip_blackout_at(&track, &next, 1.9),
                clip_blackout_at(&track, &next, 2.0),
                clip_blackout_at(&track, &next, 2.1),
            ],
            "explicit": {
                "duration": crossfade_duration(&explicit_left, &explicit_right),
                "alphaLeft": clip_alpha_at(&explicit, &explicit_left, 3.5),
                "alphaRight": clip_alpha_at(&explicit, &explicit_right, 3.5),
            },
        }),
    );

    let demo = demo_project();
    let options = BuildSceneOptions::default();
    let scenes: Vec<Scene> = [0.0, 3.0, 14.0, 27.0]
        .into_iter()
        .map(|time| build_scene(&demo, time, &options))
        .collect();
    check(
        "render-layout",
        "scene",
        &json!({
            "scenes": (scenes.iter().map(to_value).collect::<Vec<_>>()),
            "cameraClip": select_camera_clip(&demo, 3.0).map(|clip| clip.id.to_string()),
        }),
    );

    let mut masked = MaskResolution::default();
    write_mask_resolution(
        &mut masked,
        Some(&MaskStyle {
            shape: MaskShape::Rounded,
            radius: Some(42.0),
            feather: Some(6.0),
            border_width: None,
            border_color: None,
            keyframes: None,
        }),
        0.0,
    );
    let mut spotlight_scene = build_scene(&demo, 3.0, &options);
    write_spotlight(
        &mut spotlight_scene.spotlight,
        Some(&ZoomSpotlightSample {
            intensity: 1.0,
            radius: 0.5,
            feather: 0.35,
        }),
        &Camera {
            center_x: 960.0,
            center_y: 540.0,
            ..Camera::identity()
        },
        1920.0,
        1080.0,
        0.4 * 1920.0,
        0.6 * 1080.0,
    );
    check(
        "render-layout",
        "placement",
        &json!({
            "mask": to_value(&masked),
            "spotlight": to_value(&spotlight_scene.spotlight),
        }),
    );
}

fn fill_screen_clip(id: &str, start: f64, duration: f64, crossfade: Option<f64>) -> Clip {
    Clip {
        id: id.into(),
        name: id.into(),
        kind: ClipKind::Screen,
        start,
        duration,
        source_in: 0.0,
        media_id: None,
        transform: Transform {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            radius: 0.0,
        },
        keyframes: ClipKeyframes::default(),
        volume: 1.0,
        fade_in: 0.0,
        fade_out: 0.0,
        video_fade_in: 0.0,
        video_fade_out: 0.0,
        crossfade,
        muted: false,
        effects: ClipEffects::default(),
        shadow: None,
        crop: None,
        mask: None,
        frame: None,
        extra: serde_json::Map::new(),
    }
}

fn measure(text: &str, style: &ezdit_scene::ResolvedCaptionStyle) -> f64 {
    text.chars().count() as f64 * style.size * 0.5
}

fn caption_words() -> Vec<ezdit_model::CaptionWord> {
    vec![
        ezdit_model::CaptionWord {
            text: "Hello".into(),
            start: 1.0,
            end: 1.4,
        },
        ezdit_model::CaptionWord {
            text: "world".into(),
            start: 1.4,
            end: 1.8,
        },
        ezdit_model::CaptionWord {
            text: "again".into(),
            start: 1.8,
            end: 2.2,
        },
    ]
}

fn base_caption() -> ezdit_model::Caption {
    ezdit_model::Caption {
        id: "caption-1".into(),
        start: 1.0,
        end: 4.0,
        text: "Hello world again".into(),
        words: caption_words(),
        style: None,
        extra: serde_json::Map::new(),
    }
}

fn captions() -> Vec<ezdit_model::Caption> {
    let caption = base_caption();
    vec![
        ezdit_model::Caption {
            id: "a".into(),
            start: 1.0,
            end: 2.0,
            ..caption.clone()
        },
        ezdit_model::Caption {
            id: "b".into(),
            start: 2.0,
            end: 3.0,
            ..caption.clone()
        },
        ezdit_model::Caption {
            id: "c".into(),
            start: 2.5,
            end: 4.0,
            ..caption
        },
    ]
}

#[test]
fn captions_fixture() {
    let caption = base_caption();
    let captions = captions();
    let times = [0.99, 1.0, 2.0, 2.5, 3.0, 4.0];
    let at: Vec<Vec<String>> = times
        .iter()
        .map(|time| {
            captions_at(&captions, *time)
                .into_iter()
                .map(|caption| caption.id.to_string())
                .collect()
        })
        .collect();
    check(
        "captions-layout",
        "activity",
        &json!({
            "at": at,
            "one": ([2.0, 4.0].map(|time| caption_at(&captions, time).map(|c| c.id.to_string()))),
            "words": ([1.1, 1.5, 1.9, 2.1].map(|time| active_word_index(&caption, time))),
            "fade": ([0.99, 1.0, 1.06, 1.5, 3.94, 4.0].map(|time| caption_fade_alpha(&caption, time, 0.12))),
            "opacity": ([0.99, 1.06, 2.5].map(|time| captions_opacity_at(&captions, time, 0.12))),
        }),
    );

    let mut styled = caption.clone();
    styled.style = Some(ezdit_model::CaptionStyle {
        font: ezdit_model::CaptionFont::Sans,
        size: 42.0,
        position: ezdit_model::CaptionPosition::Bottom,
        highlight_word: false,
        ..ezdit_model::CaptionStyle::default()
    });
    check(
        "captions-layout",
        "style",
        &json!({
            "scaled": ([1920.0, 960.0, 1280.0].map(|width| to_value(&resolve_caption_style(&styled, width, 1.0)))),
            "defaults": to_value(&resolve_caption_style(&caption, 1920.0, 1.5)),
        }),
    );

    let resolved = resolve_caption_style(&caption, 1920.0, 1.0);
    let mut hard_break = caption.clone();
    hard_break.text = "one\ntwo three four five six".into();
    check(
        "captions-layout",
        "lines",
        &json!({
            "lines": to_value(&layout_caption_lines(&caption, &resolved, 260.0, &measure, 3)),
            "hardBreak": to_value(&layout_caption_lines(&hard_break, &resolved, 260.0, &measure, 2)),
        }),
    );

    let options = CaptionLayoutOptions::new(1920.0, 1080.0, &measure);
    let blocks = layout_caption_blocks(&captions, &options);
    let single = layout_caption_blocks(std::slice::from_ref(&caption), &options);
    check(
        "captions-layout",
        "blocks",
        &json!({
            "blocks": to_value(&blocks),
            "font": caption_block_font(single.first().expect("caption block")),
        }),
    );
}

fn chip(id: &str, start: f64, end: f64, text: &str) -> ezdit_model::KeystrokeChip {
    ezdit_model::KeystrokeChip {
        id: id.into(),
        start,
        end,
        text: text.into(),
        kind: ezdit_model::KeystrokeKind::Shortcut,
        keys: vec![text.into()],
        modifiers: ezdit_core::KeyModifiers::default(),
        key_count: 1,
        extra: serde_json::Map::new(),
    }
}

fn chips() -> Vec<ezdit_model::KeystrokeChip> {
    vec![
        chip("a", 1.0, 2.0, "Ctrl+P"),
        chip("b", 2.0, 3.5, "hello"),
        chip("c", 3.0, 4.0, "Enter"),
        chip("d", 4.0, 5.0, "⌘⇧P"),
    ]
}

fn keystroke_style(position: ezdit_model::KeystrokePosition) -> ezdit_model::KeystrokeOverlayStyle {
    ezdit_model::KeystrokeOverlayStyle {
        enabled: true,
        position,
        size: 30.0,
        opacity: 0.92,
        margin: None,
    }
}

fn measure_for(font_size: f64) -> impl Fn(&str) -> f64 {
    move |text: &str| text.chars().count() as f64 * font_size * 0.62
}

fn chip_summary(layout: &[ezdit_scene::KeystrokeChipLayout<'_>]) -> Value {
    Value::Array(
        layout
            .iter()
            .map(|item| {
                json!({
                    "id": item.block.id.to_string(),
                    "text": item.text,
                    "x": item.x,
                    "y": item.y,
                    "width": item.width,
                    "height": item.height,
                    "fontSize": item.font_size,
                    "paddingX": item.padding_x,
                    "paddingY": item.padding_y,
                    "radius": item.radius,
                })
            })
            .collect(),
    )
}

#[test]
fn keystrokes_fixture() {
    let style = keystroke_style(ezdit_model::KeystrokePosition::BottomLeft);
    let custom = keystroke_style(ezdit_model::KeystrokePosition::TopRight);
    let mut custom = custom;
    custom.size = 48.0;
    custom.opacity = 0.5;
    let mut clamped = style.clone();
    clamped.size = 1.0;
    clamped.opacity = 2.0;
    let mut scaled = style.clone();
    scaled.opacity = 0.9;
    let resolved = resolve_keystroke_style(Some(&style), 1920.0);
    check(
        "keystrokes",
        "style",
        &json!({
            "defaults": to_value(&resolve_keystroke_style(None, KEYSTROKE_REFERENCE_WIDTH)),
            "custom": to_value(&resolve_keystroke_style(Some(&custom), 1920.0)),
            "clamped": to_value(&resolve_keystroke_style(Some(&clamped), 1920.0)),
            "scaled": to_value(&resolve_keystroke_style(Some(&scaled), 3840.0)),
            "font": keystroke_font(&resolved),
            "fontStack": KEYSTROKE_FONT_STACK,
            "theme": to_value(&DEFAULT_KEYSTROKE_THEME),
            "defaultOpacity": DEFAULT_KEYSTROKE_OPACITY,
        }),
    );

    let texts = ["⌘K", "⌘⇧P", "Ctrl+P", "hello", "⌘ K", "", "⏎"];
    check(
        "keystrokes",
        "display",
        &json!(texts.map(display_keystroke_text)),
    );

    let chips = chips();
    check(
        "keystrokes",
        "active",
        &json!([0.99, 1.0, 1.5, 2.0, 3.99, 4.0].map(|time| {
            active_keystrokes(&chips, time)
                .into_iter()
                .map(|block| block.id.to_string())
                .collect::<Vec<_>>()
        })),
    );
    check(
        "keystrokes",
        "opacity",
        &json!(
            [0.99, 1.0, 1.04, 1.08, 1.5, 1.96, 2.0]
                .map(|time| keystrokes_opacity_at(&chips, time, 0.08))
        ),
    );
}

#[test]
fn keystrokes_layout_fixture() {
    let chips = chips();
    let style = keystroke_style(ezdit_model::KeystrokePosition::BottomLeft);
    let resolved = resolve_keystroke_style(Some(&style), 1920.0);
    let bottom_measure = measure_for(resolved.size);
    let mut bottom_options = KeystrokeLayoutOptions::new(1920.0, 1080.0, &bottom_measure);
    bottom_options.max_chips = 3;
    let bottom = layout_keystroke_chips(&chips, &resolved, &bottom_options);
    check("keystrokes-layout", "bottom-left", &chip_summary(&bottom));

    let top_style = keystroke_style(ezdit_model::KeystrokePosition::TopRight);
    let top_resolved = resolve_keystroke_style(Some(&top_style), 1920.0);
    let top_measure = measure_for(30.0);
    let mut top_options = KeystrokeLayoutOptions::new(1920.0, 1080.0, &top_measure);
    top_options.max_chips = 2;
    let top = layout_keystroke_chips(&chips, &top_resolved, &top_options);
    check("keystrokes-layout", "top-right", &chip_summary(&top));

    let centre_style = keystroke_style(ezdit_model::KeystrokePosition::BottomCenter);
    let centre_resolved = resolve_keystroke_style(Some(&centre_style), 960.0);
    let centre_measure = measure_for(15.0);
    let centre_options = KeystrokeLayoutOptions::new(960.0, 540.0, &centre_measure);
    let centred = layout_keystroke_chips(&chips[..2], &centre_resolved, &centre_options);
    check(
        "keystrokes-layout",
        "bottom-center-scaled",
        &chip_summary(&centred),
    );

    let long = [chip(
        "long",
        1.0,
        2.0,
        "this is a very long keystroke label that must be truncated",
    )];
    let long_style = keystroke_style(ezdit_model::KeystrokePosition::BottomLeft);
    let long_resolved = resolve_keystroke_style(Some(&long_style), 640.0);
    let long_measure = measure_for(10.0);
    let long_options = KeystrokeLayoutOptions::new(640.0, 360.0, &long_measure);
    let truncated = layout_keystroke_chips(&long, &long_resolved, &long_options);
    check("keystrokes-layout", "truncated", &chip_summary(&truncated));
}

fn blur_block() -> ezdit_model::BlurBlock {
    create_blur_block(&BlurBlockInit {
        id: Some("blur-1".into()),
        start: Some(1.0),
        duration: Some(4.0),
        x: Some(0.5),
        y: Some(0.5),
        width: Some(0.25),
        height: Some(0.2),
        rotation: Some(0.0),
        strength: Some(1.0),
        feather: Some(0.08),
        radius: Some(DEFAULT_BLUR_RADIUS),
        follow: Some(ezdit_model::BlurFollowMode::Fixed),
        fade: Some(0.0),
    })
}

#[test]
fn effects_blur_fixture() {
    check(
        "effects-blur",
        "create",
        &json!({
            "defaults": to_value(&create_blur_block(&BlurBlockInit {
                id: Some("demo".into()),
                ..BlurBlockInit::default()
            })),
            "clamped": to_value(&create_blur_block(&BlurBlockInit {
                id: Some("clamped".into()),
                start: Some(-4.0),
                duration: Some(-1.0),
                x: Some(-1.0),
                y: Some(2.0),
                width: Some(0.0),
                height: Some(99.0),
                strength: Some(4.0),
                feather: Some(2.0),
                radius: Some(-3.0),
                fade: Some(5.0),
                ..BlurBlockInit::default()
            })),
        }),
    );

    let mut normalize = BlurBlockInit::from_block(&blur_block());
    normalize.x = Some(4.0);
    normalize.width = Some(-2.0);
    check(
        "effects-blur",
        "normalize",
        &to_value(&normalize_blur_block(&create_blur_block(&normalize))),
    );

    let block = blur_block();
    let mut faded = BlurBlockInit::from_block(&block);
    faded.start = Some(2.0);
    faded.duration = Some(4.0);
    faded.fade = Some(0.4);
    let faded = create_blur_block(&faded);
    check(
        "effects-blur",
        "weight",
        &json!({
            "noFade": ([0.999, 1.0, 4.9, 5.0].map(|time| ezdit_scene::blur::blur_weight_at(&block, time))),
            "fade": ([2.0, 2.2, 2.4, 2.6, 4.8].map(|time| ezdit_scene::blur::blur_weight_at(&faded, time))),
        }),
    );

    let context = BlurContext {
        width: 1920.0,
        height: 1080.0,
        cursor: Some(Point::new(0.2, 0.3)),
        zoom_focus: Some(Point::new(0.6, 0.4)),
    };
    let mut cursor_block = block.clone();
    cursor_block.follow = ezdit_model::BlurFollowMode::Cursor;
    let mut zoom_block = block.clone();
    zoom_block.follow = ezdit_model::BlurFollowMode::Zoom;
    let smooth = smooth_follow_point(
        &|time, out| {
            out.x = time * 0.5;
            out.y = time * 0.25;
        },
        0.5,
        ezdit_scene::blur::SmoothFollowOptions::default(),
    );
    check(
        "effects-blur",
        "follow",
        &json!({
            "fixed": to_value(&resolve_blur_follow(&block, &context)),
            "cursor": to_value(&resolve_blur_follow(&cursor_block, &context)),
            "zoom": to_value(&resolve_blur_follow(&zoom_block, &context)),
            "smooth": to_value(&smooth),
        }),
    );

    let mut written = BlurSample::default();
    write_blur_sample(&mut written, &block, 2.0, &context);
    let mut bounds = ezdit_scene::blur::BlurBounds::default();
    write_blur_bounds(
        &mut bounds,
        written.center_x,
        written.center_y,
        written.half_width,
        written.half_height,
        written.rotation,
        8.0,
    );
    check(
        "effects-blur",
        "sample",
        &json!({
            "sample": to_value(&sample_blur_at(&block, 2.0, &context)),
            "written": to_value(&written),
            "bounds": to_value(&bounds),
        }),
    );
}

#[test]
fn selection_placement_matches_the_rendered_layer() {
    let project = demo_project();
    let scene = build_scene(&project, 3.0, &BuildSceneOptions::default());
    let layer = scene.active_layers().first().expect("visible layer");

    let mut placement = ClipPlacement::default();
    assert!(write_clip_placement(&scene, &layer.id, &mut placement));

    let mut expected = ClipPlacement::default();
    ezdit_scene::layout::write_scene_layer_placement(&mut expected, layer);
    assert_eq!(placement, expected);

    let missing = ezdit_core::ClipId::from("missing");
    assert!(!write_clip_placement(&scene, &missing, &mut placement));
}

#[test]
fn webcam_stays_pinned_while_the_screen_zooms() {
    let project = demo_project();
    let plain = build_scene(&project, 3.0, &BuildSceneOptions::default());
    let zoomed = build_scene(
        &project,
        3.0,
        &BuildSceneOptions {
            camera: Some(Camera {
                scale: 2.0,
                center_x: 640.0,
                center_y: 360.0,
                ..Camera::identity()
            }),
            ..BuildSceneOptions::default()
        },
    );

    let screen_before = find_layer(&plain, "clip-screen").expect("screen layer");
    let screen_after = find_layer(&zoomed, "clip-screen").expect("screen layer");
    assert!(
        (screen_after.width - screen_before.width * 2.0).abs() < 1e-6
            && (screen_after.height - screen_before.height * 2.0).abs() < 1e-6,
        "the screen layer scales with the zoom: {screen_before:?} -> {screen_after:?}"
    );
    assert_ne!(
        (screen_after.x, screen_after.y),
        (screen_before.x, screen_before.y),
        "the screen layer pans with the zoom focus"
    );

    let webcam_before = find_layer(&plain, "clip-webcam").expect("webcam layer");
    let webcam_after = find_layer(&zoomed, "clip-webcam").expect("webcam layer");
    let rect = |layer: &ezdit_scene::SceneLayer| {
        (layer.x, layer.y, layer.width, layer.height, layer.radius)
    };
    assert_eq!(
        rect(webcam_before),
        rect(webcam_after),
        "the webcam bubble is 100% invariant under zoom"
    );
}

fn find_layer<'a>(scene: &'a Scene, id: &str) -> Option<&'a ezdit_scene::SceneLayer> {
    scene
        .active_layers()
        .iter()
        .find(|layer| layer.id.as_str() == id)
}

#[test]
fn motion_blur_written_matches_convenience() {
    let camera = camera_from_keyframes(Some(&camera_keys()), 0.5, 1920.0, 1080.0, Some(0.25));
    let mut sample = MotionBlurSample::default();
    write_motion_blur_sample(
        &mut sample,
        &camera,
        1.0 / 60.0,
        1.0,
        1.0,
        1920.0,
        1080.0,
        1.0,
    );
    assert_eq!(
        sample,
        motion_blur_sample(&camera, 1.0 / 60.0, 1.0, 1.0, 1920.0, 1080.0, 1.0)
    );
}
