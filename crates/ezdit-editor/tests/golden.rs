//! Golden-fixture coverage for the pure editor crate.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use ezdit_core::{CaptionId, ClipId, KeyModifiers, Point, Rect, Size, TrackId, ZoomId};
use ezdit_editor::pending_ops::{ZoomFocusPatch, ZoomPatch};
use ezdit_editor::preview_gestures::{
    BubbleCorner, Camera, ResizeHandle, ResizeOptions, RotateOptions, SelectableClip, SnapOptions,
};
use ezdit_editor::*;
use ezdit_model::{Caption, Clip, ClipKind, KeystrokeKind, Project, Transform, ZoomSegment};
use serde_json::{Value, json};

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden")
        .join(format!("{name}.json"))
}

fn fixture(name: &str) -> Value {
    let path = golden_path(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        std::panic::panic_any(format!("read {}: {error}", path.display()));
    });
    serde_json::from_str(&text).unwrap_or_else(|error| {
        std::panic::panic_any(format!("parse {}: {error}", path.display()));
    })
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.chars().enumerate().all(|(index, ch)| match index {
            8 | 13 | 18 | 23 => ch == '-',
            _ => ch.is_ascii_hexdigit(),
        })
}

fn compare(actual: &Value, expected: &Value, path: &str) {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, expected_value) in expected {
                let actual_value = actual
                    .get(key)
                    .unwrap_or_else(|| std::panic::panic_any(format!("{path}.{key} missing")));
                compare(actual_value, expected_value, &format!("{path}.{key}"));
            }
            for key in actual.keys() {
                assert!(
                    expected.contains_key(key),
                    "{path}: unexpected key {key} = {}",
                    actual[key]
                );
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            assert_eq!(actual.len(), expected.len(), "{path}: array length");
            for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                compare(actual, expected, &format!("{path}[{index}]"));
            }
        }
        (Value::Number(actual), Value::Number(expected)) => {
            let actual = actual.as_f64().unwrap_or(f64::NAN);
            let expected = expected.as_f64().unwrap_or(f64::NAN);
            assert!(
                (actual - expected).abs() <= 1e-6,
                "{path}: expected {expected}, got {actual}"
            );
        }
        (Value::String(actual), Value::String(expected)) if expected == "<uuid>" => {
            assert!(
                actual == "<uuid>" || is_uuid(actual),
                "{path}: expected <uuid>, got {actual}"
            );
        }
        (Value::String(actual), Value::String(expected)) if expected == "<timestamp>" => {
            assert!(
                actual == "<timestamp>" || actual.ends_with('Z'),
                "{path}: expected <timestamp>, got {actual}"
            );
        }
        _ => assert_eq!(actual, expected, "{path}"),
    }
}

fn value<T: serde::Serialize>(item: &T) -> Value {
    serde_json::to_value(item).unwrap_or_else(|error| {
        std::panic::panic_any(format!("serialise: {error}"));
    })
}

fn strip_extras(project: &mut Value) {
    let Some(tracks) = project.get_mut("tracks").and_then(Value::as_array_mut) else {
        return;
    };
    for track in tracks {
        if track.get("id").and_then(Value::as_str) == Some("track-screen")
            && let Some(object) = track.as_object_mut()
        {
            object.remove("solo");
            object.remove("hidden");
            object.remove("volume");
        }
    }
}

fn demo_project() -> Project {
    let cases = fixture("timeline-pendingOps");
    let mut project = cases[0]["output"]["project"].clone();
    strip_extras(&mut project);
    serde_json::from_value(project).unwrap_or_else(|error| {
        std::panic::panic_any(format!("demo project: {error}"));
    })
}

fn clip_json(
    id: &str,
    kind: &str,
    start: f64,
    duration: f64,
    source_in: f64,
    media_id: &str,
) -> Value {
    json!({
        "id": id,
        "name": id,
        "kind": kind,
        "start": start,
        "duration": duration,
        "sourceIn": source_in,
        "mediaId": media_id,
        "transform": {"x":0,"y":0,"width":1920,"height":1080,"scale":1,"rotation":0,"opacity":1,"radius":0},
        "keyframes": {},
        "volume": 1,
        "fadeIn": 0,
        "fadeOut": 0,
        "videoFadeIn": 0,
        "videoFadeOut": 0,
        "muted": false,
        "effects": {"cursor": false, "motionBlur": 0}
    })
}

fn project_json(tracks: Value, captions: Value) -> Project {
    let value = json!({
        "version": 1,
        "id": "project",
        "name": "Project",
        "createdAt": "2026-01-01T00:00:00.000Z",
        "updatedAt": "2026-01-01T00:00:00.000Z",
        "canvas": {"width": 1920, "height": 1080, "fps": 60},
        "background": {"type": "gradient", "from": "#000000", "to": "#111111", "angle": 0, "blur": 0},
        "tracks": tracks,
        "captions": captions
    });
    serde_json::from_value(value).unwrap_or_else(|error| {
        std::panic::panic_any(format!("project fixture: {error}"));
    })
}

fn two_clips() -> Project {
    project_json(
        json!([{
            "id": "track-screen",
            "kind": "video",
            "name": "track-screen",
            "muted": false,
            "locked": false,
            "clips": [
                clip_json("clip-a", "screen", 0.0, 10.0, 0.0, "asset-a"),
                clip_json("clip-b", "screen", 10.0, 10.0, 0.0, "asset-b")
            ]
        }]),
        json!([]),
    )
}

fn caption_project() -> Project {
    project_json(
        json!([{
            "id": "track-screen",
            "kind": "video",
            "name": "track-screen",
            "muted": false,
            "locked": false,
            "clips": [clip_json("clip-a", "screen", 0.0, 2.0, 0.0, "asset-clip-a")]
        }]),
        json!([
            {"id": "cap-a", "start": 0, "end": 2, "text": "one two", "words": []},
            {"id": "cap-b", "start": 2, "end": 4, "text": "three four", "words": []}
        ]),
    )
}

fn transform(value: &Value) -> Transform {
    let number = |key: &str| value.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN);
    Transform {
        x: number("x"),
        y: number("y"),
        width: number("width"),
        height: number("height"),
        scale: number("scale"),
        rotation: number("rotation"),
        opacity: number("opacity"),
        radius: number("radius"),
    }
}

fn point(value: &Value) -> Point {
    Point::new(
        value.get("x").and_then(Value::as_f64).unwrap_or(0.0),
        value.get("y").and_then(Value::as_f64).unwrap_or(0.0),
    )
}

fn rect(value: &Value) -> Rect {
    Rect::new(
        value.get("x").and_then(Value::as_f64).unwrap_or(0.0),
        value.get("y").and_then(Value::as_f64).unwrap_or(0.0),
        value.get("width").and_then(Value::as_f64).unwrap_or(0.0),
        value.get("height").and_then(Value::as_f64).unwrap_or(0.0),
    )
}

#[test]
fn timeline_math_golden() {
    let cases = fixture("timeline-timelineMath");
    let demo = demo_project();

    let time_mapping = &cases[0];
    let mut output = serde_json::Map::new();
    output.insert(
        "timeToX".into(),
        json!([time_to_x(12.5, 70.0), time_to_x(-3.0, 70.0)]),
    );
    output.insert(
        "xToTime".into(),
        json!([x_to_time(875.0, 70.0), x_to_time(-3.0, 70.0)]),
    );
    output.insert(
        "clampPixelsPerSecond".into(),
        json!([
            clamp_pixels_per_second(1.0),
            clamp_pixels_per_second(10_000.0),
            clamp_pixels_per_second(f64::NAN)
        ]),
    );
    output.insert(
        "timelineWidth".into(),
        json!([timeline_width(1.0, 50.0), timeline_width(60.0, 50.0)]),
    );
    compare(
        &Value::Object(output),
        &time_mapping["output"],
        "timeMapping",
    );

    let ruler = &cases[1];
    let ticks = build_ticks(10.0, 70.0, None);
    let windowed = build_ticks(
        600.0,
        480.0,
        Some(TimeRange {
            start: 120.0,
            end: 124.0,
        }),
    );
    compare(
        &json!({
            "majorTickInterval": [
                major_tick_interval(70.0, 0.0),
                major_tick_interval(200.0, 1.0),
                major_tick_interval(8.0, 2.0)
            ],
            "ticks": value(&ticks),
            "windowed": value(&windowed)
        }),
        &ruler["output"],
        "ruler",
    );

    let layout = &cases[2];
    compare(
        &json!({
            "layout": value(&layout_tracks(&demo.tracks, TimelineDensityName::Normal, TimelineLaneVisibility::default())),
            "compact": value(&layout_tracks(&demo.tracks, TimelineDensityName::Compact, TimelineLaneVisibility { effects: Some(false), captions: Some(false) })),
            "collapsed": value(&layout_tracks(&demo.tracks, TimelineDensityName::Normal, TimelineLaneVisibility { effects: Some(false), captions: Some(false) })),
            "densities": {
                "normal": value(&density_metrics(TimelineDensityName::Normal)),
                "compact": value(&density_metrics(TimelineDensityName::Compact))
            }
        }),
        &layout["output"],
        "layout",
    );

    let panel = &cases[3];
    let collapsed = TimelineLaneVisibility {
        effects: Some(false),
        captions: Some(false),
    };
    compare(
        &json!({
            "normal": default_timeline_panel_height(&demo.tracks, TimelineDensityName::Normal, collapsed, 900.0),
            "compact": default_timeline_panel_height(&demo.tracks, TimelineDensityName::Compact, collapsed, 800.0),
            "short": default_timeline_panel_height(&demo.tracks, TimelineDensityName::Normal, TimelineLaneVisibility::default(), 480.0)
        }),
        &panel["output"],
        "panelHeight",
    );

    let visibility = &cases[4];
    compare(
        &json!({
            "rows": [
                is_row_visible(100.0, 50.0, 0.0, 200.0, 0.0),
                is_row_visible(400.0, 50.0, 0.0, 200.0, 0.0),
                is_row_visible(260.0, 50.0, 0.0, 200.0, 100.0)
            ],
            "density": value(&[900.0, 860.0, 859.0, 800.0].map(timeline_density)),
            "visibleRange": value(&visible_time_range(0.0, 1000.0, 70.0, 176.0, 280.0)),
            "intersects": [
                clip_intersects_range(0.0, 5.0, TimeRange { start: 4.0, end: 6.0 }),
                clip_intersects_range(0.0, 5.0, TimeRange { start: 6.0, end: 8.0 })
            ]
        }),
        &visibility["output"],
        "visibility",
    );

    let snapping = &cases[5];
    let targets: Vec<SnapTarget> = serde_json::from_value(snapping["input"]["targets"].clone())
        .unwrap_or_else(|error| std::panic::panic_any(format!("targets: {error}")));
    let empty: Vec<SnapTarget> = Vec::new();
    compare(
        &json!({
            "nearestGridTime": [
                nearest_grid_time(4.02, 0.5).unwrap_or(f64::NAN),
                nearest_grid_time(4.02, 0.0).map_or(Value::Null, |time| json!(time))
            ],
            "snapTime": value(&snap_time(4.02, &targets, 0.1, None)),
            "snapTimeGrid": value(&snap_time(4.24, &empty, 0.1, Some(0.5))),
            "snapEdge": value(&snap_edge(3.51, &targets, 0.1, None)),
            "snapMove": value(&snap_move(4.95, 2.0, &targets, 0.1, None)),
            "snapMoveGrid": value(&snap_move(4.95, 2.0, &empty, 0.1, Some(0.5))),
            "targets": value(&targets)
        }),
        &snapping["output"],
        "snapping",
    );

    let segments = &cases[6];
    let segments_value: Vec<TimeSegment> =
        serde_json::from_value(segments["input"]["segments"].clone())
            .unwrap_or_else(|error| std::panic::panic_any(format!("segments: {error}")));
    let crossfade_clips = vec![
        Clip {
            video_fade_out: 0.5,
            ..serde_json::from_value::<Clip>(clip_json("x", "screen", 0.0, 2.0, 0.0, "asset-x"))
                .unwrap_or_else(|error| std::panic::panic_any(format!("clip x: {error}")))
        },
        Clip {
            video_fade_in: 0.5,
            crossfade: Some(0.5),
            ..serde_json::from_value::<Clip>(clip_json("y", "screen", 1.5, 2.0, 0.0, "asset-y"))
                .unwrap_or_else(|error| std::panic::panic_any(format!("clip y: {error}")))
        },
    ];
    compare(
        &json!({
            "hits": [
                hit_test_segment(&segments_value, 1.0),
                hit_test_segment(&segments_value, 2.0),
                hit_test_segment(&[], 1.0)
            ],
            "atX": hit_test_segment_at_x(&segments_value[..1], 70.0, 70.0),
            "viewportRefresh": [
                viewport_needs_refresh(
                    ViewportSample { scroll_left: 0.0, scroll_top: 0.0, width: 1000.0, height: 300.0 },
                    ViewportSample { scroll_left: 50.0, scroll_top: 10.0, width: 1000.0, height: 300.0 },
                    160.0
                ),
                viewport_needs_refresh(
                    ViewportSample { scroll_left: 0.0, scroll_top: 0.0, width: 1000.0, height: 300.0 },
                    ViewportSample { scroll_left: 200.0, scroll_top: 0.0, width: 1000.0, height: 300.0 },
                    160.0
                )
            ],
            "crossfades": value(&find_crossfades(&crossfade_clips, CROSSFADE_EPSILON))
        }),
        &segments["output"],
        "segments",
    );

    let scroll = &cases[7];
    compare(
        &json!({
            "timeAtCursor": time_at_cursor(200.0, 300.0, 70.0, 176.0),
            "anchoredScrollLeft": anchored_scroll_left(6.0, 140.0, 300.0, 176.0),
            "clampFade": [
                clamp_fade(3.0, 2.0, 0.5),
                clamp_fade(-1.0, 2.0, 0.0),
                clamp_fade(f64::NAN, 2.0, 0.0)
            ]
        }),
        &scroll["output"],
        "scrollAndFades",
    );

    let peaks = &cases[8];
    compare(
        &json!({
            "synthetic": synthetic_peaks("clip-screen", 24.0),
            "fromMinMax": peaks_from_min_max(&[0.2, 0.8, -0.9, 0.1, 0.0, 0.5])
        }),
        &peaks["output"],
        "peaks",
    );
}

#[test]
fn preview_gestures_golden() {
    let cases = fixture("preview-gestures");
    let canvas = Size::new(1920.0, 1080.0);

    let geometry = &cases[0];
    let first = transform(&geometry["input"]["transform"]);
    let second = transform(&geometry["input"]["second"]);
    compare(
        &json!({
            "clipCenter": value(&ezdit_editor::preview_gestures::clip_center(&first)),
            "effectiveRect": value(&ezdit_editor::preview_gestures::effective_rect(&first)),
            "boundsOf": value(&ezdit_editor::preview_gestures::bounds_of(&first)),
            "union": value(&ezdit_editor::preview_gestures::union_bounds(&[first, second])),
            "corners": value(&ezdit_editor::preview_gestures::clip_corners(&first)),
            "rectCorners": value(&ezdit_editor::preview_gestures::rect_corners(Rect::new(0.0, 0.0, 10.0, 20.0))),
            "rectFromPoints": value(&ezdit_editor::preview_gestures::rect_from_points(Point::new(4.0, 8.0), Point::new(1.0, 2.0))),
            "pointInClip": [
                ezdit_editor::preview_gestures::point_in_clip(&first, Point::new(120.0, 60.0)),
                ezdit_editor::preview_gestures::point_in_clip(&first, Point::new(10.0, 10.0))
            ]
        }),
        &geometry["output"],
        "geometry",
    );

    let hit = &cases[1];
    let hit_clips = [
        SelectableClip {
            id: "a".into(),
            transform: first,
        },
        SelectableClip {
            id: "b".into(),
            transform: Transform { x: 110.0, ..first },
        },
    ];
    let hit_result =
        ezdit_editor::preview_gestures::hit_test_clips(&hit_clips, point(&hit["input"]["point"]));
    compare(
        &json!({
            "hit": hit_result,
            "visible": ezdit_editor::preview_gestures::visible_clips(&demo_project(), 1.0).iter().map(|clip| clip.id.clone()).collect::<Vec<_>>()
        }),
        &hit["output"],
        "hitTest",
    );

    let sanitize = &cases[2];
    compare(
        &value(&ezdit_editor::preview_gestures::sanitize_transform(
            &transform(&sanitize["input"]["transform"]),
        )),
        &sanitize["output"],
        "sanitize",
    );

    let translate = &cases[3];
    let original = transform(&translate["input"]["transform"]);
    compare(
        &json!({
            "translated": value(&ezdit_editor::preview_gestures::translate_transform(&original, 200.0, -40.0)),
            "nonFinite": value(&ezdit_editor::preview_gestures::translate_transform(&original, f64::NAN, f64::INFINITY)),
            "clamped": value(&ezdit_editor::preview_gestures::clamp_transform_to_canvas(&original, canvas, 0.2)),
            "clampedFar": value(&ezdit_editor::preview_gestures::clamp_transform_to_canvas(&Transform { x: 5000.0, y: 5000.0, ..original }, canvas, 0.2)),
            "clampBounds": value(&ezdit_editor::preview_gestures::clamp_bounds_to_canvas(Rect::new(-500.0, -500.0, 100.0, 100.0), canvas, 0.2))
        }),
        &translate["output"],
        "translateClamp",
    );

    let resize = &cases[4];
    let original = transform(&resize["input"]["transform"]);
    let snapped = ezdit_editor::preview_gestures::resize_transform_snapped(
        &original,
        ResizeHandle::Se,
        Point::new(78.0, 60.0),
        ResizeOptions::default(),
        Some(&SnapOptions {
            canvas,
            targets: Vec::new(),
            safe_area: None,
            threshold: 8.0,
        }),
    );
    compare(
        &json!({
            "se": value(&ezdit_editor::preview_gestures::resize_transform(&original, ResizeHandle::Se, Point::new(80.0, 60.0), ResizeOptions::default())),
            "nw": value(&ezdit_editor::preview_gestures::resize_transform(&original, ResizeHandle::Nw, Point::new(20.0, 10.0), ResizeOptions::default())),
            "eAspect": value(&ezdit_editor::preview_gestures::resize_transform(&original, ResizeHandle::E, Point::new(80.0, 0.0), ResizeOptions { keep_aspect: true, ..ResizeOptions::default() })),
            "seCentre": value(&ezdit_editor::preview_gestures::resize_transform(&original, ResizeHandle::Se, Point::new(80.0, 60.0), ResizeOptions { from_center: true, ..ResizeOptions::default() })),
            "snapped": {
                "transform": value(&snapped.transform),
                "guides": value(&snapped.guides)
            }
        }),
        &resize["output"],
        "resize",
    );

    let rotate = &cases[5];
    let original = transform(&rotate["input"]["transform"]);
    let start = point(&rotate["input"]["start"]);
    let current = point(&rotate["input"]["current"]);
    compare(
        &json!({
            "pointerAngle": ezdit_editor::preview_gestures::pointer_angle(Point::new(0.0, 0.0), Point::new(0.0, 10.0)),
            "rotate": value(&ezdit_editor::preview_gestures::rotate_transform(&original, start, current, RotateOptions::default())),
            "snap": value(&ezdit_editor::preview_gestures::rotate_transform(&original, start, current, RotateOptions { snap: true, snap_step: None }))
        }),
        &rotate["output"],
        "rotate",
    );

    let snap = &cases[6];
    compare(
        &json!({
            "contentRect": value(&ezdit_editor::preview_gestures::content_rect(canvas, 50.0)),
            "snapBounds": value(&ezdit_editor::preview_gestures::snap_bounds(
                Rect::new(4.0, 6.0, 200.0, 100.0),
                &SnapOptions {
                    canvas,
                    threshold: 8.0,
                    targets: vec![Rect::new(500.0, 400.0, 200.0, 100.0)],
                    safe_area: Some(ezdit_editor::preview_gestures::content_rect(canvas, 50.0))
                }
            ))
        }),
        &snap["output"],
        "snap",
    );

    let marquee = &cases[7];
    let selection = ezdit_editor::preview_gestures::marquee_selection(
        &[
            SelectableClip {
                id: "a".into(),
                transform: transform(&marquee["input"]["transform"]),
            },
            SelectableClip {
                id: "b".into(),
                transform: transform(&marquee["input"]["second"]),
            },
        ],
        rect(&marquee["input"]["marquee"]),
    );
    compare(
        &json!({
            "intersects": ezdit_editor::preview_gestures::polygons_intersect(
                &ezdit_editor::preview_gestures::clip_corners(&transform(&marquee["input"]["transform"])),
                &ezdit_editor::preview_gestures::rect_corners(Rect::new(0.0, 0.0, 200.0, 200.0))
            ),
            "selection": selection,
            "empty": ezdit_editor::preview_gestures::marquee_selection(
                &[SelectableClip { id: "a".into(), transform: transform(&marquee["input"]["transform"]) }],
                Rect::new(0.0, 0.0, 0.0, 0.0)
            )
        }),
        &marquee["output"],
        "marquee",
    );

    let camera = &cases[8];
    let camera_state = Camera {
        scale: 2.0,
        center_x: 960.0,
        center_y: 540.0,
        velocity_x: 0.0,
        velocity_y: 0.0,
        velocity_scale: 0.0,
    };
    compare(
        &json!({
            "previewCamera": value(&ezdit_editor::preview_gestures::preview_camera(&demo_project(), 3.0)),
            "projectPoint": value(&ezdit_editor::preview_gestures::project_point_to_camera(Point::new(100.0, 50.0), &camera_state, canvas)),
            "cameraPoint": value(&ezdit_editor::preview_gestures::camera_point_to_project(Point::new(100.0, 50.0), &camera_state, canvas)),
            "cameraRect": value(&ezdit_editor::preview_gestures::camera_rect(Rect::new(100.0, 50.0, 200.0, 100.0), &camera_state, canvas))
        }),
        &camera["output"],
        "camera",
    );

    let zooms = &cases[9];
    let zoom: ZoomSegment = serde_json::from_value(zooms["input"]["zoom"].clone())
        .unwrap_or_else(|error| std::panic::panic_any(format!("zoom: {error}")));
    compare(
        &json!({
            "active": ezdit_editor::preview_gestures::active_zoom(std::slice::from_ref(&zoom), 3.0),
            "inactive": ezdit_editor::preview_gestures::active_zoom(std::slice::from_ref(&zoom), 1.0),
            "area": value(&ezdit_editor::preview_gestures::zoomed_area(&zoom, canvas)),
            "focus": value(&ezdit_editor::preview_gestures::clamp_zoom_focus(Point::new(0.0, 1.0), 2.0, canvas)),
            "setFocus": value(&ezdit_editor::preview_gestures::set_zoom_focus(&zoom, Point::new(0.1, 0.9), canvas)),
            "setScale": value(&ezdit_editor::preview_gestures::set_zoom_scale(&zoom, 4.0, canvas)),
            "wheel": [
                ezdit_editor::preview_gestures::zoom_scale_from_wheel(2.0, -100.0),
                ezdit_editor::preview_gestures::zoom_scale_from_wheel(2.0, 100.0),
                ezdit_editor::preview_gestures::zoom_scale_from_wheel(4.0, -1000.0)
            ]
        }),
        &zooms["output"],
        "zooms",
    );

    let bubble = &cases[10];
    let original = transform(&bubble["input"]["transform"]);
    compare(
        &json!({
            "preset": value(&ezdit_editor::preview_gestures::bubble_preset(canvas, Size::new(360.0, 360.0), BubbleCorner::Ne, 48.0)),
            "place": value(&ezdit_editor::preview_gestures::place_bubble(&original, canvas, BubbleCorner::Sw, 48.0)),
            "resize": value(&ezdit_editor::preview_gestures::resize_bubble(&original, 0.8))
        }),
        &bubble["output"],
        "bubble",
    );
}

#[test]
fn preview_viewport_golden() {
    let cases = fixture("preview-viewport");

    let fit_project_case = &cases[0];
    compare(
        &json!([
            value(&fit_project(1920.0, 1080.0, 1000.0, 700.0, 0.0)),
            value(&fit_project(1920.0, 1080.0, 10.0, 10.0, 32.0))
        ]),
        &fit_project_case["output"],
        "fitProject",
    );

    let fit_viewport_case = &cases[1];
    compare(
        &json!([
            value(&fit_viewport(
                Size::new(1920.0, 1080.0),
                Size::new(1000.0, 700.0),
                0.0,
                None
            )),
            value(&fit_viewport(
                Size::new(1920.0, 1080.0),
                Size::new(1000.0, 700.0),
                12.0,
                Some(Rect::new(200.0, 100.0, 800.0, 600.0))
            )),
            value(&fit_viewport(
                Size::new(f64::NAN, 0.0),
                Size::new(0.0, 0.0),
                f64::NAN,
                None
            ))
        ]),
        &fit_viewport_case["output"],
        "fitViewport",
    );

    let content = &cases[2];
    compare(
        &value(&fit_viewport(
            Size::new(1920.0, 1080.0),
            Size::new(1000.0, 700.0),
            0.0,
            Some(rect(&content["input"]["content"])),
        )),
        &content["output"],
        "contentFit",
    );

    let write = &cases[3];
    let mut out = ezdit_core::Viewport::default();
    write_fit_viewport(
        &mut out,
        1920.0,
        1080.0,
        800.0,
        600.0,
        24.0,
        Some(Rect::new(-100.0, -100.0, 2120.0, 1280.0)),
    );
    compare(&value(&out), &write["output"], "writeFitViewport");

    let largest = &cases[4];
    let values: Vec<Rect> = largest["input"][0]
        .as_array()
        .map(|items| items.iter().map(rect).collect())
        .unwrap_or_default();
    let invalid: Vec<Rect> = largest["input"][2]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    Rect::new(
                        item.get("x").and_then(Value::as_f64).unwrap_or(f64::NAN),
                        item.get("y").and_then(Value::as_f64).unwrap_or(f64::NAN),
                        item.get("width")
                            .and_then(Value::as_f64)
                            .unwrap_or(f64::NAN),
                        item.get("height")
                            .and_then(Value::as_f64)
                            .unwrap_or(f64::NAN),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    compare(
        &json!([
            largest_rect(&values),
            largest_rect(&[]),
            largest_rect(&invalid)
        ]),
        &largest["output"],
        "largestRect",
    );

    let mapping = &cases[5];
    let viewport = ezdit_core::Viewport::new(10.0, 20.0, 0.5);
    compare(
        &json!({
            "worldToViewport": value(&world_to_viewport(viewport, 100.0, 200.0)),
            "viewportToWorld": value(&viewport_to_world(viewport, 60.0, 120.0))
        }),
        &mapping["output"],
        "mapping",
    );
}

#[test]
fn pending_ops_golden() {
    let cases = fixture("timeline-pendingOps");
    let demo = demo_project();

    let track_extras = &cases[0];
    let with_extras = set_track_extras(
        &demo,
        &TrackId::from("track-screen"),
        TrackExtras {
            solo: Some(true),
            hidden: Some(true),
            volume: Some(0.4),
        },
    );
    let read = with_extras
        .tracks
        .iter()
        .find(|track| track.id == TrackId::from("track-screen"))
        .map(read_track_extras);
    compare(
        &json!({"project": value(&with_extras), "read": read}),
        &track_extras["output"],
        "trackExtras",
    );

    let move_case = &cases[1];
    let moves: Vec<ClipMove> = serde_json::from_value(move_case["input"]["moves"].clone())
        .unwrap_or_else(|error| std::panic::panic_any(format!("moves: {error}")));
    compare(
        &value(&move_clips(&demo, &moves)),
        &move_case["output"],
        "moveClips",
    );

    let remove_case = &cases[2];
    let ids: Vec<ClipId> = serde_json::from_value(remove_case["input"]["clipIds"].clone())
        .unwrap_or_else(|error| std::panic::panic_any(format!("clipIds: {error}")));
    compare(
        &value(&remove_clips(&demo, &ids)),
        &remove_case["output"],
        "removeClips",
    );

    compare(
        &value(&remove_track(&demo, &TrackId::from("track-webcam"))),
        &cases[3]["output"],
        "removeTrack",
    );
    compare(
        &value(&move_track(&demo, &TrackId::from("track-system"), -1)),
        &cases[4]["output"],
        "moveTrack",
    );

    let split_case = &cases[5];
    let ids: Vec<ClipId> = serde_json::from_value(split_case["input"]["clipIds"].clone())
        .unwrap_or_else(|error| std::panic::panic_any(format!("split ids: {error}")));
    compare(
        &json!({
            "splittable": splittable_clips_at_time(&demo, &ids, 10.0),
            "project": value(&split_clips_at_time(&demo, &ids, 10.0))
        }),
        &split_case["output"],
        "splitClipsAtTime",
    );

    let ripple_case = &cases[6];
    let ids: Vec<ClipId> = serde_json::from_value(ripple_case["input"]["clipIds"].clone())
        .unwrap_or_else(|error| std::panic::panic_any(format!("ripple ids: {error}")));
    compare(
        &value(&ripple_delete_many(&two_clips(), &ids)),
        &ripple_case["output"],
        "rippleDelete",
    );

    let zoom_case = &cases[7];
    let created = create_zoom_segment(ZoomId::from("zoom-1"), 2.0, 2.5);
    let with_zoom = add_zoom(&demo, created.clone());
    let moved = move_zoom(&with_zoom, &ZoomId::from("zoom-1"), 3.0);
    let trimmed = update_zoom(
        &with_zoom,
        &ZoomId::from("zoom-1"),
        &ZoomPatch {
            scale: Some(2.4),
            focus: Some(ZoomFocusPatch {
                mode: Some(ezdit_model::ZoomFocusMode::Fixed),
                x: Some(0.25),
                y: Some(0.75),
            }),
            ..ZoomPatch::default()
        },
    );
    compare(
        &json!({
            "created": value(&created),
            "added": value(&with_zoom),
            "moved": value(&moved),
            "trimmed": value(&trimmed),
            "read": value(&read_zooms(&with_zoom)),
            "removed": value(&remove_zoom(&with_zoom, &ZoomId::from("zoom-1")))
        }),
        &zoom_case["output"],
        "zooms",
    );

    let caption_case = &cases[8];
    let caption = create_caption(CaptionId::from("cap-1"), 1.0, 2.5, "Hello world");
    let with_caption = add_caption(&demo, caption.clone());
    let split_caption = split_caption(
        &add_caption(
            &two_clips(),
            Caption {
                id: CaptionId::from("cap-s"),
                start: 0.0,
                end: 4.0,
                text: "Hello world".into(),
                words: Vec::new(),
                style: None,
                extra: Default::default(),
            },
        ),
        &CaptionId::from("cap-s"),
        2.0,
    );
    compare(
        &json!({
            "created": value(&caption),
            "added": value(&with_caption),
            "edited": value(&update_caption_text(&with_caption, &CaptionId::from("cap-1"), "Hello brave world")),
            "moved": value(&move_caption(&with_caption, &CaptionId::from("cap-1"), 2.0)),
            "split": value(&split_caption),
            "removed": value(&remove_caption(&with_caption, &CaptionId::from("cap-1")))
        }),
        &caption_case["output"],
        "captions",
    );

    compare(
        &value(&merge_caption(
            &caption_project(),
            &CaptionId::from("cap-a"),
            None,
        )),
        &cases[9]["output"],
        "mergeCaption",
    );
}

#[test]
fn selection_store_golden() {
    let cases = fixture("timeline-selection");
    let expected = &cases[0]["output"];
    let mut store = TimelineSelectionStore::new();
    NOTIFICATIONS.store(0, std::sync::atomic::Ordering::SeqCst);
    let id = store.subscribe(|| {
        NOTIFICATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    let mut events = Vec::new();
    events.push(json!({"action": "subscribe"}));
    store.set(Some(TimelineSelection::Zoom("zoom-1".into())));
    events.push(json!({"action": "set zoom", "value": store.get(), "notifications": NOTIFICATIONS.load(std::sync::atomic::Ordering::SeqCst)}));
    store.set(Some(TimelineSelection::Zoom("zoom-1".into())));
    events.push(json!({"action": "set same", "value": store.get(), "notifications": NOTIFICATIONS.load(std::sync::atomic::Ordering::SeqCst)}));
    store.set(Some(TimelineSelection::Caption("caption-1".into())));
    events.push(json!({"action": "set caption", "value": store.get(), "notifications": NOTIFICATIONS.load(std::sync::atomic::Ordering::SeqCst)}));
    store.unsubscribe(id);
    store.set(None);
    events.push(json!({"action": "set null after unsubscribe", "value": store.get(), "notifications": NOTIFICATIONS.load(std::sync::atomic::Ordering::SeqCst)}));
    store.set(None);
    compare(&Value::Array(events), expected, "selection");
}

static NOTIFICATIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[test]
fn timecode_golden() {
    let cases = fixture("timeline-timecode");

    let timecode = &cases[0];
    let mut actual = Vec::new();
    let timecode_input = timecode["input"].as_array().cloned().unwrap_or_default();
    for input in &timecode_input {
        let seconds = input[0].as_f64().unwrap_or(f64::NAN);
        let fps = input[1].as_f64();
        actual.push(format_timecode(seconds, fps));
    }
    compare(&value(&actual), &timecode["output"], "formatTimecode");

    let ruler = &cases[1];
    let mut actual = Vec::new();
    let ruler_input = ruler["input"].as_array().cloned().unwrap_or_default();
    for input in &ruler_input {
        let seconds = input[0].as_f64().unwrap_or(0.0);
        let digits = input.get(1).and_then(Value::as_u64).unwrap_or(0) as u32;
        actual.push(format_ruler_time(seconds, digits));
    }
    compare(&value(&actual), &ruler["output"], "formatRulerTime");

    let duration = &cases[2];
    let duration_input = duration["input"].as_array().cloned().unwrap_or_default();
    let actual: Vec<String> = duration_input
        .iter()
        .map(|item| format_duration(item.as_f64().unwrap_or(0.0)))
        .collect();
    compare(
        &Value::Array(actual.into_iter().map(Value::String).collect()),
        &duration["output"],
        "formatDuration",
    );
}

#[test]
fn placement_golden() {
    let cases = fixture("app-media-placement");
    let canvas = ezdit_model::Canvas::default();

    let defaults = &cases[0];
    compare(
        &json!({
            "clipKind": [
                clip_kind_for_asset(&PlacementAsset { start_offset: 0.0, id: "a".into(), name: "Screen take".into(), kind: ezdit_model::MediaKind::Video, clip_kind: None, duration: None, width: None, height: None, volume: None }),
                clip_kind_for_asset(&PlacementAsset { start_offset: 0.0, id: "a".into(), name: "Screen take".into(), kind: ezdit_model::MediaKind::Image, clip_kind: None, duration: None, width: None, height: None, volume: None }),
                clip_kind_for_asset(&PlacementAsset { start_offset: 0.0, id: "a".into(), name: "Screen take".into(), kind: ezdit_model::MediaKind::Audio, clip_kind: None, duration: None, width: None, height: None, volume: None }),
                clip_kind_for_asset(&PlacementAsset { start_offset: 0.0, id: "a".into(), name: "Screen take".into(), kind: ezdit_model::MediaKind::Video, clip_kind: Some(ClipKind::Webcam), duration: None, width: None, height: None, volume: None })
            ],
            "duration": [
                duration_for_asset(&PlacementAsset { start_offset: 0.0, id: "a".into(), name: "Screen take".into(), kind: ezdit_model::MediaKind::Image, clip_kind: None, duration: None, width: None, height: None, volume: None }),
                duration_for_asset(&PlacementAsset { start_offset: 0.0, id: "a".into(), name: "Screen take".into(), kind: ezdit_model::MediaKind::Audio, clip_kind: None, duration: None, width: None, height: None, volume: None }),
                duration_for_asset(&PlacementAsset { start_offset: 0.0, id: "a".into(), name: "Screen take".into(), kind: ezdit_model::MediaKind::Video, clip_kind: None, duration: Some(42.0), width: None, height: None, volume: None })
            ],
            "constants": {"IMAGE_CLIP_DURATION": IMAGE_CLIP_DURATION, "AUDIO_CLIP_DURATION": AUDIO_CLIP_DURATION},
            "transforms": {
                "video": value(&default_transform(ClipKind::Video, &canvas, Some((1920, 1080)))),
                "webcam": value(&default_transform(ClipKind::Webcam, &canvas, Some((1280, 720)))),
                "audio": value(&default_transform(ClipKind::Audio, &canvas, None))
            }
        }),
        &defaults["output"],
        "defaults",
    );

    let empty = Project {
        tracks: Vec::new(),
        ..demo_project()
    };
    let video_asset = PlacementAsset {
        start_offset: 0.0,
        id: "media-screen".into(),
        name: "Screen take".into(),
        kind: ezdit_model::MediaKind::Video,
        clip_kind: None,
        duration: None,
        width: None,
        height: None,
        volume: None,
    };
    let video = insert_media_asset(
        &empty,
        &video_asset,
        &PlacementOptions {
            at: 4.0,
            canvas,
            track_id: None,
        },
    );
    let audio_asset = PlacementAsset {
        start_offset: 0.0,
        id: "media-mic".into(),
        name: "Screen take".into(),
        kind: ezdit_model::MediaKind::Audio,
        clip_kind: None,
        duration: None,
        width: None,
        height: None,
        volume: None,
    };
    let audio = insert_media_asset(
        &empty,
        &audio_asset,
        &PlacementOptions {
            at: 0.0,
            canvas,
            track_id: None,
        },
    );
    compare(
        &json!({"placed": video.as_ref().map(|placed| json!({
            "trackId": placed.track_id,
            "clipId": placed.clip_id,
            "clip": placed.project.find_clip(&placed.clip_id),
            "summary": summary(&placed.project)
        }))}),
        &cases[1]["output"],
        "insertVideo",
    );
    compare(
        &json!({"trackId": audio.as_ref().map(|placed| placed.track_id.clone()), "clipId": audio.as_ref().map(|placed| placed.clip_id.clone()), "clip": audio.as_ref().and_then(|placed| placed.project.find_clip(&placed.clip_id)), "summary": audio.as_ref().map(|placed| summary(&placed.project))}),
        &cases[2]["output"],
        "insertAudio",
    );

    let demo = demo_project();
    let requested = insert_media_asset(
        &demo,
        &PlacementAsset {
            start_offset: 0.0,
            id: "media-audio".into(),
            name: "Screen take".into(),
            kind: ezdit_model::MediaKind::Audio,
            clip_kind: None,
            duration: None,
            width: None,
            height: None,
            volume: None,
        },
        &PlacementOptions {
            at: 60.0,
            canvas,
            track_id: Some(TrackId::from("track-mic")),
        },
    );
    let wrong = insert_media_asset(
        &demo,
        &PlacementAsset {
            start_offset: 0.0,
            id: "media-audio".into(),
            name: "Screen take".into(),
            kind: ezdit_model::MediaKind::Audio,
            clip_kind: None,
            duration: None,
            width: None,
            height: None,
            volume: None,
        },
        &PlacementOptions {
            at: 60.0,
            canvas,
            track_id: Some(TrackId::from("track-screen")),
        },
    );
    compare(
        &json!({
            "requested": requested.as_ref().map(|placed| json!({
                "trackId": placed.track_id,
                "clipId": placed.clip_id,
                "summary": summary(&placed.project)
            })),
            "wrong": wrong.as_ref().map(|placed| json!({"trackId": placed.track_id, "clipId": placed.clip_id}))
        }),
        &cases[3]["output"],
        "requestedTracks",
    );

    let pair = insert_media_assets(
        &empty,
        &[
            PlacementAsset {
                start_offset: 0.0,
                id: "take-screen".into(),
                name: "Screen take".into(),
                kind: ezdit_model::MediaKind::Video,
                clip_kind: Some(ClipKind::Screen),
                duration: None,
                width: None,
                height: None,
                volume: None,
            },
            PlacementAsset {
                start_offset: 0.0,
                id: "take-webcam".into(),
                name: "Screen take".into(),
                kind: ezdit_model::MediaKind::Video,
                clip_kind: Some(ClipKind::Webcam),
                duration: None,
                width: None,
                height: None,
                volume: None,
            },
        ],
        &PlacementOptions {
            at: 0.0,
            canvas,
            track_id: None,
        },
    );
    let media: Vec<Option<ezdit_core::AssetId>> = pair
        .project
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(|clip| clip.media_id.clone()))
        .collect();
    compare(
        &json!({
            "summary": summary(&pair.project),
            "media": media,
            "find": find_clip_id_for_media(&pair.project, &ezdit_core::AssetId::from("take-webcam"))
        }),
        &cases[4]["output"],
        "pair",
    );
}

fn summary(project: &Project) -> Value {
    json!({
        "tracks": project.tracks.iter().map(|track| {
            let clips: Vec<Value> = track
                .clips
                .iter()
                .map(|clip| {
                    let mut entry = serde_json::Map::new();
                    entry.insert("id".into(), value(&clip.id));
                    entry.insert("kind".into(), value(&clip.kind));
                    entry.insert("start".into(), json!(clip.start));
                    entry.insert("duration".into(), json!(clip.duration));
                    if let Some(media_id) = &clip.media_id {
                        entry.insert("mediaId".into(), value(media_id));
                    }
                    Value::Object(entry)
                })
                .collect();
            json!({
                "id": track.id,
                "kind": track.kind,
                "clips": clips
            })
        }).collect::<Vec<_>>()
    })
}

#[test]
fn keys_lane_smoke() {
    let project = demo_project();
    let block = ezdit_editor::keys_lane::create_keystroke_block(
        ezdit_core::KeystrokeId::from("key-1"),
        2.0,
        "Enter",
        KeystrokeKind::Key,
    );
    let with_block = ezdit_editor::keys_lane::add_keystroke_block(&project, block.clone());
    assert_eq!(
        with_block.keystrokes.as_deref().unwrap_or_default().len(),
        1
    );
    let moved = ezdit_editor::keys_lane::move_keystroke_block(
        &with_block,
        &ezdit_core::KeystrokeId::from("key-1"),
        3.0,
    );
    assert_eq!(
        moved.keystrokes.as_deref().unwrap_or_default()[0].start,
        3.0
    );
    assert!(block.modifiers == KeyModifiers::default());
}
