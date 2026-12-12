//! Golden-fixture parity for `fixtures/golden/state-ops.json` and `state-migrations.json`.
//!
//! The fixtures were exported from the TypeScript reference at project format v1. The Rust port
//! runs format v2, so the comparison normalises the `version` key to the current version and
//! scrubs wall-clock timestamps and generated UUIDs to the same `<timestamp>` / `<uuid>` sentinels
//! the export uses. Everything else is compared exactly (numbers with a 1e-6 absolute tolerance).

#![allow(clippy::expect_used, clippy::panic)]

use ezdit_model::ops::{
    ClipFades, ClipPatch, TrackPatch, TransformPatch, TrimEdge, add_crossfade, add_track,
    duplicate_clip, move_clip, remove_crossfade, ripple_delete, set_clip_fades, set_clip_transform,
    set_clip_volume, split_clip, trim_clip, update_clip, update_track,
};
use ezdit_model::{
    AssetId, Background, BackgroundType, Canvas, Clip, ClipEffects, ClipId, ClipKeyframes,
    ClipKind, Extra, Keyframe, PROJECT_VERSION, Project, ProjectId, Track, TrackId, TrackKind,
    Transform, migrate_project, migrate_project_json, project_version,
};
use serde_json::{Value, json};
use std::sync::Arc;

const OPS_FIXTURES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/golden/state-ops.json"
));
const MIGRATION_FIXTURES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/golden/state-migrations.json"
));

fn cases(raw: &str) -> Vec<Value> {
    serde_json::from_str(raw).expect("fixture array")
}

fn case<'a>(cases: &'a [Value], name: &str) -> &'a Value {
    cases
        .iter()
        .find(|case| case["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("missing fixture {name}"))
}

fn demo() -> Arc<Project> {
    Arc::new(ezdit_model::create_demo_project())
}

/// The `twoClips` project from `scripts/golden/state.test.ts`.
fn two_clips() -> Arc<Project> {
    let transform = Transform {
        x: 0.0,
        y: 0.0,
        width: 1_920.0,
        height: 1_080.0,
        scale: 1.0,
        rotation: 0.0,
        opacity: 1.0,
        radius: 0.0,
    };
    let clip = |id: &str, start: f64, media: &str| Clip {
        id: ClipId::from(id),
        name: id.to_owned(),
        kind: ClipKind::Screen,
        start,
        duration: 10.0,
        source_in: 0.0,
        media_id: Some(AssetId::from(media)),
        transform,
        keyframes: ClipKeyframes::default(),
        volume: 1.0,
        fade_in: 0.0,
        fade_out: 0.0,
        video_fade_in: 0.0,
        video_fade_out: 0.0,
        crossfade: None,
        muted: false,
        effects: ClipEffects::default(),
        shadow: None,
        crop: None,
        mask: None,
        frame: None,
        extra: Extra::new(),
    };
    Arc::new(Project {
        version: PROJECT_VERSION,
        id: ProjectId::from("project"),
        name: "Project".to_owned(),
        created_at: "2026-01-01T00:00:00.000Z".to_owned(),
        updated_at: "2026-01-01T00:00:00.000Z".to_owned(),
        canvas: Canvas::default(),
        background: Background {
            kind: BackgroundType::Gradient,
            from: "#000000".to_owned(),
            to: "#111111".to_owned(),
            angle: 0.0,
            ..Background::default()
        },
        tracks: vec![Track {
            id: TrackId::from("track-screen"),
            kind: TrackKind::Video,
            name: "track-screen".to_owned(),
            muted: false,
            locked: false,
            clips: vec![
                clip("clip-a", 0.0, "asset-a"),
                clip("clip-b", 10.0, "asset-b"),
            ],
            extra: Extra::new(),
        }],
        captions: Vec::new(),
        zooms: None,
        blurs: None,
        camera_focus: Vec::new(),
        keystrokes: None,
        keystroke_style: None,
        assets: None,
        extra: Extra::new(),
    })
}

fn run_op(name: &str) -> Arc<Project> {
    let demo = demo();
    let two = two_clips();
    match name {
        "splitClip" => split_clip(&demo, &ClipId::from("clip-screen"), 10.0),
        "trimClip/start" => trim_clip(&demo, &ClipId::from("clip-screen"), TrimEdge::Start, 5.0),
        "setClipFades" => set_clip_fades(
            &demo,
            &ClipId::from("clip-screen"),
            ClipFades {
                fade_in: Some(0.4),
                fade_out: Some(0.8),
            },
        ),
        "setClipTransform" => set_clip_transform(
            &demo,
            &ClipId::from("clip-screen"),
            TransformPatch {
                x: Some(120.0),
                y: Some(40.0),
                width: Some(800.0),
                height: Some(600.0),
                scale: Some(1.4),
                rotation: Some(12.0),
                opacity: Some(0.6),
                radius: Some(24.0),
            },
        ),
        "setClipVolume" => set_clip_volume(&demo, &ClipId::from("clip-mic"), 0.35),
        "updateClip/keyframes" => update_clip(
            &demo,
            &ClipId::from("clip-screen"),
            ClipPatch {
                keyframes: Some(ClipKeyframes {
                    scale: Some(vec![
                        Keyframe {
                            time: 0.0,
                            value: 1.0,
                            easing: None,
                        },
                        Keyframe {
                            time: 10.0,
                            value: 1.4,
                            easing: Some(ezdit_model::Easing::EaseInOut),
                        },
                        Keyframe {
                            time: 20.0,
                            value: 1.1,
                            easing: None,
                        },
                    ]),
                    ..ClipKeyframes::default()
                }),
                ..ClipPatch::default()
            },
        ),
        "moveClip" => move_clip(
            &demo,
            &ClipId::from("clip-webcam"),
            &TrackId::from("track-screen"),
            3.0,
        ),
        "updateTrack" => update_track(
            &demo,
            &TrackId::from("track-mic"),
            TrackPatch {
                name: None,
                muted: Some(true),
                locked: Some(true),
            },
        ),
        "addTrack" => add_track(&demo, TrackKind::Video, None),
        "addCrossfade" => add_crossfade(
            &two,
            &TrackId::from("track-screen"),
            &ClipId::from("clip-a"),
            &ClipId::from("clip-b"),
            0.5,
        ),
        "removeCrossfade" => {
            let with_crossfade = add_crossfade(
                &two,
                &TrackId::from("track-screen"),
                &ClipId::from("clip-a"),
                &ClipId::from("clip-b"),
                0.5,
            );
            remove_crossfade(&with_crossfade, &ClipId::from("clip-b"))
        }
        "rippleDelete" => ripple_delete(&two, &ClipId::from("clip-a")),
        "duplicateClip" => duplicate_clip(&demo, &ClipId::from("clip-screen")),
        other => panic!("no driver for op {other}"),
    }
}

#[test]
fn ops_match_golden_fixtures() {
    let fixtures = cases(OPS_FIXTURES);
    for fixture in &fixtures {
        let name = fixture["name"].as_str().expect("name");
        let actual = serde_json::to_value(&*run_op(name)).expect("serialise");
        assert_json_eq(&actual, &fixture["output"], name);
    }
}

#[test]
fn migrations_match_golden_fixtures() {
    let fixtures = cases(MIGRATION_FIXTURES);

    let legacy = &case(&fixtures, "legacy")["input"]["project"];
    let migrated = migrate_project(legacy).expect("legacy project");
    let actual = json!({
        "version": project_version(legacy),
        "project": serde_json::to_value(&migrated).expect("serialise"),
    });
    assert_json_eq(&actual, &case(&fixtures, "legacy")["output"], "legacy");

    for name in ["cursorSettings", "unsortedClips"] {
        let fixture = case(&fixtures, name);
        let project = migrate_project(&fixture["input"]["project"]).expect("project");
        assert_json_eq(
            &serde_json::to_value(&project).expect("serialise"),
            &fixture["output"],
            name,
        );
    }

    let json_fixture = case(&fixtures, "json");
    let project = migrate_project_json(json_fixture["input"]["json"].as_str().expect("json"))
        .expect("json project");
    assert_json_eq(
        &serde_json::to_value(&project).expect("serialise"),
        &json_fixture["output"],
        "json",
    );

    let errors = case(&fixtures, "errors")["output"].clone();
    let future = migrate_project(&json!({ "version": PROJECT_VERSION + 1 })).expect_err("future");
    let damaged = migrate_project(&json!({ "version": -1 })).expect_err("damaged");
    let bad_json = migrate_project_json("{ nope").expect_err("json");
    let actual = json!({
        "futureError": future.message(),
        "damagedError": damaged.message(),
        "damagedIsProjectLoadError": true,
        "jsonError": bad_json.message(),
    });
    assert_json_eq(&actual, &errors, "errors");
}

// -- comparison -------------------------------------------------------------------------------

fn assert_json_eq(actual: &Value, expected: &Value, path: &str) {
    let mut actual = actual.clone();
    let mut expected = expected.clone();
    scrub(&mut actual);
    scrub(&mut expected);
    compare(&actual, &expected, path);
}

fn compare(actual: &Value, expected: &Value, path: &str) {
    match (actual, expected) {
        (Value::Number(actual), Value::Number(expected)) => {
            let (Some(actual), Some(expected)) = (actual.as_f64(), expected.as_f64()) else {
                panic!("{path}: non-f64 number");
            };
            assert!(
                (actual - expected).abs() <= 1e-6,
                "{path}: {actual} != {expected}"
            );
        }
        (Value::Array(actual), Value::Array(expected)) => {
            assert_eq!(actual.len(), expected.len(), "{path}: array length");
            for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                compare(actual, expected, &format!("{path}[{index}]"));
            }
        }
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, actual) in actual {
                match expected.get(key) {
                    Some(expected) => compare(actual, expected, &format!("{path}.{key}")),
                    None => assert!(actual.is_null(), "{path}.{key}: unexpected value {actual}"),
                }
            }
            for (key, expected) in expected {
                if !actual.contains_key(key) {
                    assert!(
                        expected.is_null(),
                        "{path}.{key}: missing value, expected {expected}"
                    );
                }
            }
        }
        _ => assert_eq!(actual, expected, "{path}"),
    }
}

fn scrub(value: &mut Value) {
    match value {
        Value::String(text) => {
            if is_uuid(text) {
                *text = "<uuid>".to_owned();
            } else if is_iso8601(text) {
                *text = "<timestamp>".to_owned();
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub(item);
            }
        }
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if key == "version" && value.is_number() {
                    *value = Value::from(PROJECT_VERSION);
                } else {
                    scrub(value);
                }
            }
        }
        _ => {}
    }
}

fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            _ => {
                if !byte.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

fn is_iso8601(text: &str) -> bool {
    // `YYYY-MM-DDTHH:MM:SS.sssZ`
    if text.len() != 24 || !text.ends_with('Z') {
        return false;
    }
    text.bytes()
        .take(23)
        .enumerate()
        .all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'.',
            _ => byte.is_ascii_digit(),
        })
}
