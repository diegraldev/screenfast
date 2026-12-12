//! Golden fixture tests for the pure audio planner.
//!
//! Every case is compared against `fixtures/golden/{audio-*,media-audioMath}.json` with the
//! repository's `1e-6` absolute tolerance.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::audio_math::{estimate_audio_bytes, place_audio_chunk, plan_audio_range};
use super::chunks::{DecodedAudio, MixdownSettings, render_mixdown_chunks};
use super::envelope::{
    AudioPlacement, PlacementKind, audio_crossfade_seconds, clip_gain_at, collect_audio_placements,
    normalize_audio_range, placement_source_range,
};
use super::mix::{
    MixWindowOptions, PcmWindow, audio_frame_count, mix_audio_window, normalize_chunk_frames,
    plan_audio_windows, source_window_frames,
};
use super::schedule::{
    audio_audibility_key, audio_gain_key, audio_structure_key, build_clip_envelope,
    plan_audio_segment, plan_audio_window, sample_gain_envelope, track_soloed, track_volume,
};
use ezdit_core::{AssetId, ClipId, ProjectId, TrackId};
use ezdit_model::{
    Clip, ClipEffects, ClipKeyframes, ClipKind, Extra, Project, Track, TrackKind, Transform,
};
use serde_json::{Value, json};

const TOLERANCE: f64 = 1e-6;

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/golden/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(path).expect("read golden fixture");
    serde_json::from_str(&text).expect("parse golden fixture")
}

fn case<'a>(fixture: &'a Value, name: &str) -> &'a Value {
    fixture
        .as_array()
        .expect("fixture array")
        .iter()
        .find(|entry| entry["name"] == name)
        .expect("golden case")
}

fn assert_close(expected: &Value, actual: &Value, path: &str) {
    match (expected, actual) {
        (Value::Number(left), Value::Number(right)) => {
            let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) else {
                panic!("non-f64 numbers at {path}");
            };
            assert!(
                (left - right).abs() <= TOLERANCE,
                "{path}: expected {left}, got {right}"
            );
        }
        (Value::Array(left), Value::Array(right)) => {
            assert_eq!(left.len(), right.len(), "{path}: array length");
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                assert_close(left, right, &format!("{path}[{index}]"));
            }
        }
        (Value::Object(left), Value::Object(right)) => {
            for (key, value) in left {
                let other = right
                    .get(key)
                    .unwrap_or_else(|| panic!("{path}.{key}: missing key"));
                assert_close(value, other, &format!("{path}.{key}"));
            }
            for key in right.keys() {
                assert!(left.contains_key(key), "{path}.{key}: unexpected key");
            }
        }
        _ => assert_eq!(expected, actual, "{path}: value mismatch"),
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("serialize")
}

fn clip(id: &str, kind: ClipKind) -> Clip {
    Clip {
        id: ClipId::from(id),
        name: id.to_owned(),
        kind,
        start: 0.0,
        duration: 2.0,
        source_in: 0.0,
        media_id: Some(AssetId::from(format!("asset-{id}"))),
        transform: Transform::default(),
        keyframes: ClipKeyframes {
            scale: None,
            x: None,
            y: None,
        },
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
    }
}

fn track(id: &str, kind: TrackKind, clips: Vec<Clip>) -> Track {
    Track {
        id: TrackId::from(id),
        kind,
        name: id.to_owned(),
        muted: false,
        locked: false,
        clips,
        extra: Extra::new(),
    }
}

fn audio_project() -> Project {
    let mut video = track(
        "video",
        TrackKind::Video,
        vec![
            {
                let mut screen = clip("screen", ClipKind::Screen);
                screen.start = 0.0;
                screen.duration = 4.0;
                screen
            },
            {
                let mut still = clip("still", ClipKind::Image);
                still.start = 4.0;
                still.duration = 1.0;
                still.media_id = None;
                still
            },
        ],
    );
    video.muted = false;

    let mut audio = track(
        "audio",
        TrackKind::Audio,
        vec![
            {
                let mut narration = clip("narration", ClipKind::Audio);
                narration.start = 2.0;
                narration.duration = 8.0;
                narration.source_in = 1.0;
                narration.fade_in = 0.5;
                narration.fade_out = 0.5;
                narration
            },
            {
                let mut muted = clip("muted", ClipKind::Audio);
                muted.start = 10.0;
                muted.duration = 1.0;
                muted.muted = true;
                muted
            },
        ],
    );
    audio
        .extra
        .insert("volume".to_owned(), Value::from(0.5_f64));

    let mut muted_track = track(
        "muted-track",
        TrackKind::Audio,
        vec![clip("ignored", ClipKind::Audio)],
    );
    muted_track.muted = true;

    let mut solo = track(
        "solo",
        TrackKind::Audio,
        vec![{
            let mut solo_clip = clip("solo-clip", ClipKind::Audio);
            solo_clip.start = 0.0;
            solo_clip.duration = 2.0;
            solo_clip
        }],
    );
    solo.extra.insert("solo".to_owned(), Value::Bool(true));

    let mut project = Project::blank(ProjectId::from("project"), "Project");
    project.tracks = vec![video, audio, muted_track, solo];
    project
}

fn placement() -> AudioPlacement {
    AudioPlacement {
        clip_id: ClipId::from("clip"),
        clip_name: "Clip".to_owned(),
        track_id: TrackId::from("track"),
        asset_id: AssetId::from("asset"),
        kind: PlacementKind::Audio,
        start: 0.0,
        end: 1.0,
        source_in: 0.0,
        volume: 1.0,
        fade_in: 0.0,
        fade_out: 0.0,
        crossfade_in: 0.0,
        crossfade_out: 0.0,
        muted: false,
    }
}

fn pcm(value: f32, frames: usize, channels: usize, sample_rate: f64, start: f64) -> PcmWindow {
    PcmWindow {
        channels: vec![vec![value; frames]; channels],
        sample_rate,
        start,
    }
}

fn decoded(value: f32, duration: f64, sample_rate: f64, channels: usize) -> DecodedAudio {
    let frames = (duration * sample_rate).ceil() as usize;
    DecodedAudio {
        sample_rate,
        channels: vec![vec![value; frames]; channels],
    }
}

fn summarize_chunk(chunk: &super::chunks::AudioChunk) -> Value {
    let channels: Vec<Value> = chunk
        .channels
        .iter()
        .map(|channel| {
            let mut min = f32::INFINITY;
            let mut max = f32::NEG_INFINITY;
            for value in channel {
                min = min.min(*value);
                max = max.max(*value);
            }
            let first: Vec<f64> = channel
                .iter()
                .take(4)
                .map(|value| f64::from(*value))
                .collect();
            let last: Vec<f64> = channel
                .iter()
                .rev()
                .take(4)
                .rev()
                .map(|value| f64::from(*value))
                .collect();
            json!({
                "length": channel.len(),
                "first": first,
                "last": last,
                "min": f64::from(min),
                "max": f64::from(max),
            })
        })
        .collect();
    json!({
        "index": chunk.index,
        "startFrame": chunk.start_frame,
        "endFrame": chunk.end_frame,
        "frames": chunk.frames,
        "timestamp": chunk.timestamp,
        "duration": chunk.duration,
        "sampleRate": chunk.sample_rate,
        "channels": channels,
    })
}

#[test]
fn audio_envelope_golden() {
    let golden = fixture("audio-envelope");
    let project = audio_project();

    let placements = collect_audio_placements(&project, None);
    let range = normalize_audio_range(&project, None);
    let range_explicit = normalize_audio_range(
        &project,
        Some(super::envelope::AudioRange {
            start: 3.0,
            end: 4.0,
        }),
    );
    let actual = json!({
        "placements": placements.iter().map(to_value).collect::<Vec<_>>(),
        "ids": placements.iter().map(|p| p.clip_id.as_str()).collect::<Vec<_>>(),
        "range": { "start": range.start, "end": range.end },
        "rangeExplicit": { "start": range_explicit.start, "end": range_explicit.end },
    });
    assert_close(
        &case(&golden, "placements")["output"],
        &actual,
        "placements",
    );

    let mut previous = clip("a", ClipKind::Audio);
    previous.start = 0.0;
    previous.duration = 2.0;
    let mut next = clip("b", ClipKind::Audio);
    next.start = 1.5;
    next.duration = 2.0;
    next.crossfade = Some(0.5);
    let mut touching = next.clone();
    touching.start = 2.0;
    touching.crossfade = None;
    let actual = json!({
        "explicit": audio_crossfade_seconds(&previous, &next),
        "touching": audio_crossfade_seconds(&previous, &touching),
    });
    assert_close(&case(&golden, "crossfade")["output"], &actual, "crossfade");

    let mut faded = placement();
    faded.fade_in = 0.5;
    faded.fade_out = 0.5;
    let times = [0.0, 0.25, 0.5, 1.0];
    let gains: Vec<f64> = times.iter().map(|t| clip_gain_at(&faded, *t)).collect();
    let mut ranged = placement();
    ranged.end = 2.0;
    ranged.source_in = 1.0;
    let source_range = placement_source_range(&ranged, 0.5, 1.5);
    let outside = placement_source_range(&ranged, 3.0, 4.0);
    let actual = json!({
        "gains": gains,
        "sourceRange": source_range.map(|(start, end)| json!({ "start": start, "end": end })),
        "outside": outside.map(|(start, end)| json!({ "start": start, "end": end })),
    });
    assert_close(&case(&golden, "gain")["output"], &actual, "gain");
}

#[test]
fn audio_schedule_golden() {
    let golden = fixture("audio-schedule");
    let project = audio_project();

    let plan = plan_audio_window(&project, 4.0, 2.0);
    let segment = plan_audio_segment(&project, &ClipId::from("narration"), 4.0, 6.0);
    let export: Vec<Value> = [0.0_f64, 30.0]
        .iter()
        .map(|time| to_value(&plan_audio_window(&project, *time, 0.5)))
        .collect();
    let actual = json!({
        "plan": to_value(&plan),
        "segment": segment.as_ref().map(to_value),
        "exportRange": export,
    });
    assert_close(&case(&golden, "window")["output"], &actual, "window");

    let mut loud = project.tracks[1].clone();
    loud.extra.insert("volume".to_owned(), Value::from(9.0));
    let actual = json!({
        "structure": audio_structure_key(&project),
        "audibility": audio_audibility_key(&project),
        "gain": audio_gain_key(&project),
        "trackVolume": [
            track_volume(project.tracks.get(1)),
            track_volume(None),
            track_volume(Some(&loud)),
        ],
        "soloed": project.tracks.iter().map(track_soloed).collect::<Vec<_>>(),
    });
    assert_close(&case(&golden, "keys")["output"], &actual, "keys");

    let placements = collect_audio_placements(&project, None);
    let envelope = placements
        .first()
        .map(|first| build_clip_envelope(first, 0.0, 2.0, f64::NAN))
        .unwrap_or_default();
    let times = [0.0, 0.25, 0.5, 1.0, 1.5, 2.0];
    let sampled: Vec<f64> = times
        .iter()
        .map(|time| sample_gain_envelope(&envelope, *time))
        .collect();
    let actual = json!({
        "envelope": envelope.iter().map(to_value).collect::<Vec<_>>(),
        "sampled": sampled,
    });
    assert_close(&case(&golden, "envelope")["output"], &actual, "envelope");
}

#[test]
fn audio_mix_golden() {
    let golden = fixture("audio-mix");

    let actual = json!({
        "windows": plan_audio_windows(10.0, 8.0, 4.0).iter().map(to_value).collect::<Vec<_>>(),
        "empty": plan_audio_windows(0.0, 48_000.0, 24_000.0),
    });
    assert_close(&case(&golden, "windows")["output"], &actual, "windows");

    let mut mono = vec![vec![0.0_f32; 4], vec![0.0_f32; 4]];
    let mut quiet = placement();
    quiet.volume = 0.5;
    mix_audio_window(
        &mut mono,
        &MixWindowOptions {
            out_start_frame: 0.0,
            sample_rate: 4.0,
            timeline_start: 0.0,
            placement: &quiet,
            source: &pcm(1.0, 4, 1, 4.0, 0.0),
            master_gain: None,
        },
    );
    let mut resampled = vec![vec![0.0_f32; 4]];
    mix_audio_window(
        &mut resampled,
        &MixWindowOptions {
            out_start_frame: 0.0,
            sample_rate: 4.0,
            timeline_start: 0.0,
            placement: &placement(),
            source: &PcmWindow {
                channels: vec![vec![0.0, 1.0]],
                sample_rate: 2.0,
                start: 0.0,
            },
            master_gain: None,
        },
    );
    let mut later = vec![vec![0.0_f32; 2]];
    let mut later_placement = placement();
    later_placement.start = 10.0;
    later_placement.end = 12.0;
    later_placement.source_in = 20.0;
    mix_audio_window(
        &mut later,
        &MixWindowOptions {
            out_start_frame: 2.0,
            sample_rate: 2.0,
            timeline_start: 10.0,
            placement: &later_placement,
            source: &PcmWindow {
                channels: vec![vec![0.0, 0.0, 0.0, 1.0]],
                sample_rate: 2.0,
                start: 20.0,
            },
            master_gain: None,
        },
    );
    let mut master = vec![vec![0.0_f32; 2]];
    mix_audio_window(
        &mut master,
        &MixWindowOptions {
            out_start_frame: 0.0,
            sample_rate: 2.0,
            timeline_start: 0.0,
            placement: &quiet,
            source: &pcm(1.0, 2, 1, 2.0, 0.0),
            master_gain: Some(0.5),
        },
    );
    let as_f64 = |rows: &[Vec<f32>]| -> Vec<Vec<f64>> {
        rows.iter()
            .map(|row| row.iter().map(|value| f64::from(*value)).collect())
            .collect()
    };
    let actual = json!({
        "mono": as_f64(&mono),
        "resampled": as_f64(&resampled),
        "later": as_f64(&later),
        "master": as_f64(&master),
    });
    assert_close(&case(&golden, "mixAudioWindow")["output"], &actual, "mix");

    let durations = [1.0_f64, 0.73, 0.0];
    let actual = json!({
        "audioFrameCount": durations.iter().map(|d| audio_frame_count(*d, 48_000.0)).collect::<Vec<_>>(),
        "sourceWindowFrames": source_window_frames(0.5, 1.5, 48_000.0),
        "normalizeChunkFrames": [
            normalize_chunk_frames(0.0, 48_000.0),
            normalize_chunk_frames(1.0, 48_000.0),
        ],
    });
    assert_close(&case(&golden, "frames")["output"], &actual, "frames");
}

fn collect_chunks(project: &Project) -> Vec<Value> {
    let settings = MixdownSettings {
        sample_rate: Some(8000.0),
        channels: Some(2),
        chunk_seconds: Some(0.25),
        decode_seconds: Some(0.5),
        master_volume: Some(0.5),
        ..MixdownSettings::default()
    };
    let mut load =
        |_asset: &AssetId, _start: f64, _end: f64| Ok(Some(decoded(1.0, 1.0, 8000.0, 2)));
    let mut chunks = Vec::new();
    let report = render_mixdown_chunks(project, &settings, &mut load, &mut |chunk| {
        chunks.push(summarize_chunk(&chunk));
    })
    .expect("mixdown");
    assert_eq!(report.chunks as usize, chunks.len());
    chunks
}

#[test]
fn audio_chunks_golden() {
    let golden = fixture("audio-chunks");

    let mut voice = clip("voice", ClipKind::Audio);
    voice.duration = 1.0;
    let project = project_with(vec![track("audio", TrackKind::Audio, vec![voice])]);
    let actual = Value::Array(collect_chunks(&project));
    assert_close(&case(&golden, "mixdown")["output"], &actual, "mixdown");

    let silent = project_with(vec![track("audio", TrackKind::Audio, Vec::new())]);
    let actual = Value::Array(collect_chunks(&silent));
    assert_close(&case(&golden, "silent")["output"], &actual, "silent");
}

#[test]
fn screen_and_webcam_clips_carry_embedded_audio_into_the_plan_and_mixdown() {
    // Recordings mux system audio into the screen file and mic audio into the webcam file,
    // so those video clips must be audible in preview (plan) and export (mixdown) with no
    // separate audio clips on the timeline.
    let mut screen = clip("screen", ClipKind::Screen);
    screen.duration = 4.0;
    let mut webcam = clip("cam", ClipKind::Webcam);
    webcam.start = 4.0;
    webcam.duration = 4.0;
    let mut still = clip("still", ClipKind::Image);
    still.start = 8.0;
    let project = project_with(vec![track(
        "video",
        TrackKind::Video,
        vec![screen, webcam, still],
    )]);

    let plan = plan_audio_window(&project, 0.0, 9.0);
    let planned: Vec<&str> = plan
        .clips
        .iter()
        .map(|planned| planned.clip_id.as_str())
        .collect();
    assert!(
        planned.contains(&"screen"),
        "screen embedded audio planned: {planned:?}"
    );
    assert!(
        planned.contains(&"cam"),
        "webcam embedded audio planned: {planned:?}"
    );
    assert!(
        !planned.contains(&"still"),
        "images stay silent: {planned:?}"
    );

    // Export mixdown decodes the same placements when the assets report audio.
    let chunks = collect_chunks(&project);
    assert!(
        !chunks.is_empty(),
        "mixdown emits chunks for embedded audio"
    );
    let audible = chunks.iter().any(|chunk| {
        chunk["channels"].as_array().is_some_and(|channels| {
            channels.iter().any(|channel| {
                channel["max"]
                    .as_f64()
                    .is_some_and(|peak| peak.abs() > 1e-9)
                    || channel["min"]
                        .as_f64()
                        .is_some_and(|peak| peak.abs() > 1e-9)
            })
        })
    });
    assert!(audible, "mixdown carries the embedded audio signal");
}

fn project_with(tracks: Vec<Track>) -> Project {
    let mut project = Project::blank(ProjectId::from("project"), "Project");
    project.tracks = tracks;
    project
}

#[test]
fn media_audio_math_golden() {
    let golden = fixture("media-audioMath");

    let range_cases = case(&golden, "planAudioRange");
    let inputs = range_cases["input"].as_array().expect("range inputs");
    let outputs = range_cases["output"].as_array().expect("range outputs");
    for (input, expected) in inputs.iter().zip(outputs) {
        let values = input.as_array().expect("range tuple");
        let duration = values[0].as_f64().expect("duration");
        let sample_rate = values[1].as_f64().expect("rate");
        let start = values.get(2).and_then(Value::as_f64);
        let end = values.get(3).and_then(Value::as_f64);
        let actual = to_value(&plan_audio_range(duration, sample_rate, start, end));
        assert_close(expected, &actual, "planAudioRange");
    }

    let chunk_cases = case(&golden, "placeAudioChunk");
    let inputs = chunk_cases["input"].as_array().expect("chunk inputs");
    let outputs = chunk_cases["output"].as_array().expect("chunk outputs");
    for (input, expected) in inputs.iter().zip(outputs) {
        let values = input.as_array().expect("chunk tuple");
        let actual = place_audio_chunk(
            values[0].as_f64().expect("timestamp"),
            values[1].as_u64().expect("frame count"),
            values[2].as_f64().expect("rate"),
            values[3].as_u64().expect("frame start"),
            values[4].as_u64().expect("frame end"),
        )
        .map(|placement| to_value(&placement))
        .unwrap_or(Value::Null);
        assert_close(expected, &actual, "placeAudioChunk");
    }

    let estimate_cases = case(&golden, "estimateAudioBytes");
    let inputs = estimate_cases["input"].as_array().expect("estimate inputs");
    let outputs = estimate_cases["output"]
        .as_array()
        .expect("estimate outputs");
    for (input, expected) in inputs.iter().zip(outputs) {
        let values = input.as_array().expect("estimate tuple");
        let actual = estimate_audio_bytes(
            values[0].as_f64().expect("duration"),
            values[1].as_f64().expect("channels"),
            values[2].as_f64().expect("rate"),
        );
        assert_close(expected, &Value::from(actual), "estimateAudioBytes");
    }
}
