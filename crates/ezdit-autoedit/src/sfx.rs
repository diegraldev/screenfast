//! Click / typing sound effects, planned from the frozen telemetry contract.
//!
//! The planner is pure data in, pure data out: the editor maps the hits onto the timeline, the
//! audio engine plays ordinary audio clips. Nothing here touches I/O, decoding or the project
//! store, so preview and export use the same plan.
//!
//! Clicks are debounced per button press; printable keys merge into typing bursts that one bed
//! clip can cover. The bundled beds are `sfx-click` and `sfx-typing`.

use ezdit_core::{MouseButton, TelemetryEvent, TelemetryTrack};
use ezdit_model::{AssetId, Clip, ClipEffects, ClipKind, Track, TrackKind, Transform};

/// Deterministic media id for the bundled click.
pub const SFX_CLICK_ASSET_ID: &str = "sfx-click";
/// Deterministic media id for the bundled typing bed.
pub const SFX_TYPING_ASSET_ID: &str = "sfx-typing";
/// Playable length of the bundled click, seconds. Matches `click.wav`, a real
/// recorded mouse-click transient (CC0) whose audible snap decays inside the
/// first ~20 ms of the 70 ms file.
pub const SFX_CLICK_SECONDS: f64 = 0.07;
/// Playable length of the bundled typing bed, seconds. Matches `typing.wav`,
/// a real recorded mechanical-keyboard passage (CC BY 4.0).
pub const SFX_TYPING_BED_SECONDS: f64 = 2.6;
/// Quiet default gain for generated SFX clips (~-12 dB): clicks and typing
/// should punctuate the narration, never compete with it.
pub const SFX_DEFAULT_GAIN: f64 = 0.25;

/// Track id for generated click clips.
pub const SFX_TRACK_ID: &str = "track-sfx";
/// Track id for generated typing clips.
pub const SFX_KEYS_TRACK_ID: &str = "track-sfx-keys";
/// Track name for generated click clips.
pub const SFX_TRACK_NAME: &str = "SFX";
/// Track name for generated typing clips.
pub const SFX_KEYS_TRACK_NAME: &str = "SFX · keys";

/// Shortest SFX clip the schema accepts, seconds.
const MIN_SFX_CLIP: f64 = 0.05;

/// One click sound cue.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClickSfxHit {
    /// Source seconds (recording time).
    pub t: f64,
    /// Button involved.
    pub button: MouseButton,
    /// `0..1` gain; right/middle clicks are slightly quieter.
    pub gain: f64,
}

/// One grouped typing bed.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypingSfxBurst {
    /// Source seconds.
    pub start: f64,
    /// Source seconds; includes a short tail so the last key has room.
    pub end: f64,
    /// Keys in the burst.
    pub key_count: u32,
    /// Offset into the typing bed, seconds.
    pub source_in: f64,
    /// `0..1` gain.
    pub gain: f64,
}

/// All planned SFX cues for a recording.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SfxPlan {
    /// Click cues.
    pub clicks: Vec<ClickSfxHit>,
    /// Typing beds.
    pub bursts: Vec<TypingSfxBurst>,
}

/// Tuning for [`plan_sfx`].
#[derive(Clone, Debug, PartialEq)]
pub struct SfxPlanOptions {
    /// Minimum gap between two clicks, seconds.
    pub click_min_gap: f64,
    /// Keys closer than this merge into one burst, seconds.
    pub typing_merge_gap: f64,
    /// Bursts with fewer keys are dropped.
    pub typing_min_keys: u32,
    /// Longest burst before it splits, seconds.
    pub typing_max_duration: f64,
    /// Shortest burst length, seconds.
    pub typing_min_duration: f64,
    /// Tail added after the last key, seconds.
    pub typing_tail: f64,
    /// Hard cap on clicks.
    pub max_clicks: usize,
    /// Hard cap on bursts.
    pub max_bursts: usize,
    /// Master click gain, `0..1`.
    pub click_gain: f64,
    /// Master typing gain, `0..1`.
    pub typing_gain: f64,
    /// Whether typing bursts are planned at all. Clicks are unaffected.
    ///
    /// Off by default: a typing bed under every keystroke burst is a
    /// taste choice, not a default recording should impose. Callers that
    /// want it (an explicit user opt-in) set this to `true`.
    pub include_typing: bool,
}

impl Default for SfxPlanOptions {
    fn default() -> Self {
        Self {
            click_min_gap: 0.09,
            typing_merge_gap: 1.2,
            typing_min_keys: 2,
            typing_max_duration: 8.0,
            typing_min_duration: 0.3,
            typing_tail: 0.18,
            max_clicks: 400,
            max_bursts: 160,
            click_gain: SFX_DEFAULT_GAIN,
            typing_gain: SFX_DEFAULT_GAIN,
            include_typing: false,
        }
    }
}

/// Result of generating SFX clips for one project.
#[derive(Clone, Debug)]
pub struct SfxGenerateResult {
    /// The updated project.
    pub project: ezdit_model::Project,
    /// Number of click clips added.
    pub clicks: usize,
    /// Number of typing beds added.
    pub bursts: usize,
    /// Number of previously generated clips removed.
    pub removed: usize,
    /// `false` when a generated SFX track is locked.
    pub ok: bool,
}

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn is_modifier_key(key: &str) -> bool {
    matches!(
        key,
        "Control"
            | "Shift"
            | "Alt"
            | "Meta"
            | "AltGraph"
            | "CapsLock"
            | "Fn"
            | "FnLock"
            | "Hyper"
            | "Super"
            | "OS"
    )
}

/// Keys that should not make a typing sound (pure modifiers and IME noise).
#[must_use]
pub fn is_typing_sound_key(key: &str) -> bool {
    if key.is_empty() || key == "Dead" || key == "Unidentified" {
        return false;
    }
    !is_modifier_key(key)
}

fn button_gain(button: MouseButton) -> f64 {
    match button {
        MouseButton::Left => 1.0,
        MouseButton::Right => 0.8,
        MouseButton::Middle => 0.85,
    }
}

/// Stable `0..1` hash of a time, used to vary the typing bed offset.
fn offset_hash(time: f64) -> f64 {
    let scaled = (time * 1000.0).floor() as i64 as u32;
    let mut value = scaled ^ 0x9e37_79b9;
    value = (value ^ (value >> 16)).wrapping_mul(0x21f0_aaad);
    value = (value ^ (value >> 15)).wrapping_mul(0x735a_2d97);
    f64::from(value ^ (value >> 15)) / 4_294_967_296.0
}

/// Plans click and typing SFX from telemetry.
///
/// Mouse: one hit per `down` event; a second press of the same button inside `click_min_gap` is
/// treated as a double-fire and dropped. Keyboard (only when
/// [`SfxPlanOptions::include_typing`] is set; it is off by default): any non-modifier key-down
/// counts as a keystroke; consecutive keys within `typing_merge_gap` and
/// `typing_max_duration` become one burst.
#[must_use]
pub fn plan_sfx(track: &TelemetryTrack, options: &SfxPlanOptions) -> SfxPlan {
    let click_min_gap = options.click_min_gap.max(0.01);
    let typing_merge_gap = options.typing_merge_gap.max(0.05);
    let typing_min_keys = options.typing_min_keys.max(1);
    let typing_max_duration = options.typing_max_duration.max(0.2);
    let typing_min_duration = options.typing_min_duration.max(0.05);
    let typing_tail = options.typing_tail.max(0.0);
    let max_clicks = options.max_clicks;
    let max_bursts = options.max_bursts;
    let click_gain = clamp(options.click_gain, 0.0, 1.0);
    let typing_gain = clamp(options.typing_gain, 0.0, 1.0);

    let mut clicks: Vec<ClickSfxHit> = Vec::new();
    let mut bursts: Vec<TypingSfxBurst> = Vec::new();

    let mut last_click_time = f64::NEG_INFINITY;
    let mut draft_start = 0.0_f64;
    let mut draft_last = 0.0_f64;
    let mut draft_keys = 0_u32;

    let mut flush = |draft_start: f64, draft_last: f64, draft_keys: u32| {
        if draft_keys < typing_min_keys {
            return;
        }
        let raw_end = draft_last + typing_tail;
        let start = draft_start.max(0.0);
        let end = (start + typing_min_duration).max(raw_end);
        let duration = end - start;
        let room = (SFX_TYPING_BED_SECONDS - duration.min(SFX_TYPING_BED_SECONDS)).max(0.0);
        bursts.push(TypingSfxBurst {
            start,
            end,
            key_count: draft_keys,
            source_in: if duration >= SFX_TYPING_BED_SECONDS {
                0.0
            } else {
                offset_hash(start) * room
            },
            gain: typing_gain,
        });
    };

    for event in &track.events {
        let time = event.time();
        if !time.is_finite() || time < 0.0 {
            continue;
        }

        if let TelemetryEvent::Down { t, button, .. } = event {
            if *t - last_click_time < click_min_gap {
                continue;
            }
            last_click_time = *t;
            if clicks.len() >= max_clicks {
                continue;
            }
            clicks.push(ClickSfxHit {
                t: *t,
                button: *button,
                gain: click_gain * button_gain(*button),
            });
            continue;
        }

        let TelemetryEvent::Key {
            t,
            key,
            modifiers,
            down,
            ..
        } = event
        else {
            continue;
        };
        if !*down || !is_typing_sound_key(key) {
            continue;
        }
        // Shortcuts are navigation, not typing.
        if modifiers.ctrl || modifiers.meta || modifiers.alt {
            continue;
        }
        // Typing beds are opt-in (off by default); clicks above still plan.
        if !options.include_typing {
            continue;
        }

        if draft_keys > 0 {
            let gap = *t - draft_last;
            let span = *t - draft_start;
            if gap > typing_merge_gap || span > typing_max_duration {
                flush(draft_start, draft_last, draft_keys);
                draft_keys = 0;
            }
        }
        if draft_keys == 0 {
            draft_start = *t;
        }
        draft_keys += 1;
        draft_last = *t;
    }
    flush(draft_start, draft_last, draft_keys);

    clicks.sort_by(|a, b| a.t.total_cmp(&b.t));
    if bursts.len() > max_bursts {
        bursts.sort_by(|a, b| a.start.total_cmp(&b.start));
        bursts.truncate(max_bursts);
    }
    SfxPlan { clicks, bursts }
}

/// Maps source seconds onto the timeline through a placed clip's window.
#[must_use]
pub fn source_time_to_timeline(source_time: f64, start: f64, source_in: f64) -> f64 {
    start - source_in + source_time
}

/// Whether a source interval intersects the visible window of a placed clip.
#[must_use]
pub fn source_interval_visible(
    start: f64,
    duration: f64,
    clip_start: f64,
    clip_duration: f64,
    source_in: f64,
) -> bool {
    let timeline_start = source_time_to_timeline(start, clip_start, source_in);
    timeline_start + duration > clip_start && timeline_start < clip_start + clip_duration
}

struct ClipWindow {
    start: f64,
    end: f64,
    source_in: f64,
}

fn window_of(clip: &Clip) -> ClipWindow {
    let start = clip.start.max(0.0);
    ClipWindow {
        start,
        end: start + clip.duration.max(0.0),
        source_in: clip.source_in.max(0.0),
    }
}

fn find_clip<'a>(project: &'a ezdit_model::Project, clip_id: &str) -> Option<&'a Clip> {
    project
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .find(|clip| clip.id.as_str() == clip_id)
}

fn find_sfx_track<'a>(
    project: &'a ezdit_model::Project,
    id: &str,
    name: &str,
) -> Option<&'a Track> {
    project
        .tracks
        .iter()
        .find(|track| track.id.as_str() == id && track.kind == TrackKind::Audio)
        .or_else(|| {
            project
                .tracks
                .iter()
                .find(|track| track.kind == TrackKind::Audio && track.name == name)
        })
}

fn ensure_sfx_track(project: &mut ezdit_model::Project, id: &str, name: &str) {
    if find_sfx_track(project, id, name).is_some() {
        return;
    }
    if project.tracks.iter().any(|track| track.id.as_str() == id) {
        return;
    }
    let track = Track {
        id: ezdit_core::TrackId::from(id),
        kind: TrackKind::Audio,
        name: name.to_owned(),
        muted: false,
        locked: false,
        clips: Vec::new(),
        extra: Default::default(),
    };
    let mut last_audio = None;
    for (index, existing) in project.tracks.iter().enumerate() {
        if existing.kind == TrackKind::Audio {
            last_audio = Some(index);
        }
    }
    let insert_at = last_audio.map_or(project.tracks.len(), |index| index + 1);
    project.tracks.insert(insert_at, track);
}

fn sfx_clip(
    id: String,
    name: String,
    start: f64,
    duration: f64,
    media_id: &str,
    source_in: f64,
    volume: f64,
) -> Clip {
    // Clicks keep their tactile attack nearly intact: a 5 ms ramp would
    // soften the sub-millisecond snap that makes it a click. Typing beds
    // start mid-bed, so they keep the gentler crossfade-style ramps.
    let (fade_in, fade_out) = if media_id == SFX_CLICK_ASSET_ID {
        (0.001, 0.003)
    } else {
        (0.005, 0.005)
    };
    Clip {
        id: ezdit_core::ClipId::from(id),
        name,
        kind: ClipKind::Audio,
        start,
        duration,
        source_in,
        media_id: Some(AssetId::from(media_id)),
        transform: Transform::default(),
        keyframes: ezdit_model::ClipKeyframes::default(),
        volume,
        fade_in,
        fade_out,
        video_fade_in: 0.0,
        video_fade_out: 0.0,
        crossfade: None,
        muted: false,
        effects: ClipEffects::default(),
        shadow: None,
        crop: None,
        mask: None,
        frame: None,
        extra: Default::default(),
    }
}

fn generated_sfx_prefixes(clip_id: &str) -> (String, String) {
    (
        format!("sfx-click-{clip_id}-"),
        format!("sfx-keys-{clip_id}-"),
    )
}

fn strip_generated_sfx(
    project: &ezdit_model::Project,
    clip_id: &str,
) -> (ezdit_model::Project, usize) {
    let (click_prefix, keys_prefix) = generated_sfx_prefixes(clip_id);
    let mut removed = 0_usize;
    let mut changed = false;
    let mut next = project.clone();
    for track in &mut next.tracks {
        let before = track.clips.len();
        track.clips.retain(|clip| {
            let generated = clip.id.as_str().starts_with(&click_prefix)
                || clip.id.as_str().starts_with(&keys_prefix);
            if generated {
                removed += 1;
            }
            !generated
        });
        if track.clips.len() != before {
            changed = true;
        }
    }
    let _ = changed;
    (next, removed)
}

/// Create editable SFX clips on audio tracks from click and typing telemetry.
///
/// Clicks land on the "SFX" track; grouped typing bursts land on "SFX · keys".
#[must_use]
pub fn apply_sfx_from_telemetry(
    project: &ezdit_model::Project,
    clip_id: &str,
    telemetry: &TelemetryTrack,
    options: &SfxPlanOptions,
    replace_existing: bool,
) -> SfxGenerateResult {
    let Some(clip) = find_clip(project, clip_id) else {
        return SfxGenerateResult {
            project: project.clone(),
            clicks: 0,
            bursts: 0,
            removed: 0,
            ok: false,
        };
    };
    let window = window_of(clip);
    let plan = plan_sfx(telemetry, options);

    let mut next = project.clone();
    let mut removed = 0;
    if replace_existing {
        let (stripped, count) = strip_generated_sfx(&next, clip_id);
        next = stripped;
        removed = count;
    }

    let click_hits: Vec<(f64, f64)> = plan
        .clicks
        .iter()
        .map(|hit| {
            (
                source_time_to_timeline(hit.t, window.start, window.source_in),
                hit.gain,
            )
        })
        .filter(|(at, _)| *at >= window.start && *at + SFX_CLICK_SECONDS <= window.end + 1e-6)
        .collect();

    let typing: Vec<TypingSfxBurst> = plan
        .bursts
        .iter()
        .filter_map(|burst| {
            let start = source_time_to_timeline(burst.start, window.start, window.source_in);
            let end = source_time_to_timeline(burst.end, window.start, window.source_in);
            let clipped_start = window.start.max(start);
            let clipped_end = window.end.min(end);
            (clipped_end - clipped_start >= MIN_SFX_CLIP && burst.key_count >= 2).then_some(
                TypingSfxBurst {
                    start: clipped_start,
                    end: clipped_end,
                    ..*burst
                },
            )
        })
        .collect();

    let has_clicks = !click_hits.is_empty();
    let has_typing = !typing.is_empty();
    if !has_clicks && !has_typing {
        return SfxGenerateResult {
            project: next,
            clicks: 0,
            bursts: 0,
            removed,
            ok: true,
        };
    }

    if has_clicks {
        ensure_sfx_track(&mut next, SFX_TRACK_ID, SFX_TRACK_NAME);
    }
    if has_typing {
        ensure_sfx_track(&mut next, SFX_KEYS_TRACK_ID, SFX_KEYS_TRACK_NAME);
    }

    let click_track = find_sfx_track(&next, SFX_TRACK_ID, SFX_TRACK_NAME);
    let keys_track = find_sfx_track(&next, SFX_KEYS_TRACK_ID, SFX_KEYS_TRACK_NAME);
    if (has_clicks && click_track.is_none_or(|track| track.locked))
        || (has_typing && keys_track.is_none_or(|track| track.locked))
    {
        return SfxGenerateResult {
            project: next,
            clicks: 0,
            bursts: 0,
            removed,
            ok: false,
        };
    }
    let click_track_id = click_track.map(|track| track.id.clone());
    let keys_track_id = keys_track.map(|track| track.id.clone());

    let click_clips: Vec<Clip> = click_hits
        .iter()
        .enumerate()
        .map(|(index, (at, gain))| {
            sfx_clip(
                format!("sfx-click-{clip_id}-{index}"),
                "Click".to_owned(),
                *at,
                SFX_CLICK_SECONDS.min(window.end - *at),
                SFX_CLICK_ASSET_ID,
                0.0,
                *gain,
            )
        })
        .collect();

    let mut typing_clips: Vec<Clip> = Vec::new();
    let max_chunk = (SFX_TYPING_BED_SECONDS - 0.15).max(MIN_SFX_CLIP);
    for (burst_index, burst) in typing.iter().enumerate() {
        let mut cursor = burst.start;
        let mut chunk = 0_u32;
        while cursor < burst.end - 1e-6 {
            let duration = (burst.end - cursor).min(max_chunk);
            let room = (SFX_TYPING_BED_SECONDS - duration).max(0.0);
            let source_in = if room <= 0.0 {
                0.0
            } else {
                (burst.source_in + f64::from(chunk) * 0.83) % room
            };
            typing_clips.push(sfx_clip(
                format!("sfx-keys-{clip_id}-{burst_index}-{chunk}"),
                format!("Typing · {} keys", burst.key_count),
                cursor,
                duration,
                SFX_TYPING_ASSET_ID,
                source_in,
                burst.gain,
            ));
            cursor += duration;
            chunk += 1;
        }
    }

    for track in &mut next.tracks {
        if Some(&track.id) == click_track_id.as_ref() && !click_clips.is_empty() {
            track.clips.extend(click_clips.iter().cloned());
            track.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        } else if Some(&track.id) == keys_track_id.as_ref() && !typing_clips.is_empty() {
            track.clips.extend(typing_clips.iter().cloned());
            track.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
    }

    SfxGenerateResult {
        project: next,
        clicks: click_clips.len(),
        bursts: typing.len(),
        removed,
        ok: true,
    }
}

/// Removes every generated SFX clip for a clip (manual clips untouched).
#[must_use]
pub fn clear_sfx_for_clip(project: &ezdit_model::Project, clip_id: &str) -> SfxGenerateResult {
    let (next, removed) = strip_generated_sfx(project, clip_id);
    SfxGenerateResult {
        project: next,
        clicks: 0,
        bursts: 0,
        removed,
        ok: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::{ClipId, KeyModifiers, ProjectId, TelemetrySource, TrackId};
    use serde_json::Value;
    use std::fs;

    fn fixture(name: &str) -> Vec<Value> {
        let path = format!(
            "{}/../../fixtures/golden/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = fs::read_to_string(path).expect("fixture is readable");
        serde_json::from_str(&text).expect("fixture parses")
    }

    fn assert_json_close(actual: &Value, expected: &Value, path: &str) {
        match (actual, expected) {
            (Value::Number(left), Value::Number(right)) => {
                let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) else {
                    assert_eq!(actual, expected, "number changed at `{path}`");
                    return;
                };
                assert!(
                    (left - right).abs() <= 1e-6,
                    "number changed at `{path}`: {left} != {right}"
                );
            }
            (Value::Array(left), Value::Array(right)) => {
                assert_eq!(left.len(), right.len(), "array length changed at `{path}`");
                for (index, (left, right)) in left.iter().zip(right).enumerate() {
                    assert_json_close(left, right, &format!("{path}[{index}]"));
                }
            }
            (Value::Object(left), Value::Object(right)) => {
                let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
                keys.sort();
                keys.dedup();
                for key in keys {
                    let left = left.get(key).unwrap_or(&Value::Null);
                    let right = right.get(key).unwrap_or(&Value::Null);
                    assert_json_close(left, right, &format!("{path}.{key}"));
                }
            }
            _ => assert_eq!(actual, expected, "value changed at `{path}`"),
        }
    }

    fn key_event(
        t: f64,
        key: &str,
        code: &str,
        modifiers: KeyModifiers,
        down: bool,
    ) -> TelemetryEvent {
        TelemetryEvent::Key {
            t,
            key: key.to_owned(),
            code: code.to_owned(),
            modifiers,
            down,
        }
    }

    fn track(events: Vec<TelemetryEvent>) -> TelemetryTrack {
        TelemetryTrack {
            version: 1,
            source: TelemetrySource::Companion,
            width: 1920,
            height: 1080,
            events,
            hud_rects: None,
        }
    }

    fn typed_events() -> Vec<TelemetryEvent> {
        ['h', 'i', ' ', 'y', 'o', 'u']
            .iter()
            .enumerate()
            .map(|(index, character)| {
                let code = if *character == ' ' {
                    "Space".to_owned()
                } else {
                    format!("Key{}", character.to_uppercase())
                };
                key_event(
                    2.0 + index as f64 * 0.15,
                    &character.to_string(),
                    &code,
                    KeyModifiers::default(),
                    true,
                )
            })
            .collect()
    }

    fn click_events() -> Vec<TelemetryEvent> {
        vec![
            TelemetryEvent::Move {
                t: 0.5,
                x: 0.5,
                y: 0.5,
            },
            TelemetryEvent::Down {
                t: 1.0,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Down {
                t: 1.02,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Up {
                t: 1.08,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Up {
                t: 1.1,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Down {
                t: 1.5,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Up {
                t: 1.58,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
        ]
    }

    #[test]
    fn golden_keys() {
        let cases = fixture("autoedit-sfx");
        let case = cases
            .iter()
            .find(|case| case["name"] == "keys")
            .expect("keys case");
        let input = case["input"].as_array().expect("input array");
        let expected = case["output"].as_array().expect("output array");
        let actual: Vec<Value> = input
            .iter()
            .map(|value| Value::Bool(is_typing_sound_key(value.as_str().unwrap_or_default())))
            .collect();
        assert_json_close(
            &Value::Array(actual),
            &Value::Array(expected.clone()),
            "keys",
        );
    }

    #[test]
    fn golden_plan() {
        let cases = fixture("autoedit-sfx");
        let case = cases
            .iter()
            .find(|case| case["name"] == "planSfx")
            .expect("planSfx case");
        let expected = &case["output"];

        let clicks = track(click_events());
        let typing = track(typed_events());
        let plan = plan_sfx(&clicks, &SfxPlanOptions::default());
        assert_json_close(
            &serde_json::to_value(&plan).expect("serialises"),
            &expected["clicks"],
            "clicks",
        );
        // The fixture's typed/split cases describe the typing planner itself,
        // which is now opt-in: enable it explicitly rather than changing the
        // golden (the default-off behaviour is asserted separately below).
        let typing_options = SfxPlanOptions {
            include_typing: true,
            ..SfxPlanOptions::default()
        };
        let typed = plan_sfx(&typing, &typing_options);
        assert_json_close(
            &serde_json::to_value(&typed).expect("serialises"),
            &expected["typed"],
            "typed",
        );

        let mut split_events = typed_events();
        split_events.extend(typed_events().iter().map(|event| match event {
            TelemetryEvent::Key {
                t,
                key,
                code,
                modifiers,
                down,
            } => TelemetryEvent::Key {
                t: t + 4.0,
                key: key.clone(),
                code: code.clone(),
                modifiers: *modifiers,
                down: *down,
            },
            other => other.clone(),
        }));
        let split = plan_sfx(&track(split_events), &typing_options);
        assert_json_close(
            &serde_json::to_value(&split).expect("serialises"),
            &expected["split"],
            "split",
        );
    }

    #[test]
    fn typing_sfx_is_off_by_default_but_clicks_stay_and_typing_can_be_enabled() {
        assert!(!SfxPlanOptions::default().include_typing);
        let mut events = click_events();
        events.extend(typed_events());
        let combined = track(events);

        let default_plan = plan_sfx(&combined, &SfxPlanOptions::default());
        assert!(!default_plan.clicks.is_empty(), "click SFX stays on");
        assert!(
            default_plan.bursts.is_empty(),
            "typing beds are off by default: {:?}",
            default_plan.bursts
        );

        let enabled = SfxPlanOptions {
            include_typing: true,
            ..SfxPlanOptions::default()
        };
        let typing_plan = plan_sfx(&combined, &enabled);
        assert_eq!(typing_plan.clicks, default_plan.clicks);
        assert!(
            !typing_plan.bursts.is_empty(),
            "opt-in restores typing beds"
        );
    }

    #[test]
    fn golden_mapping() {
        let cases = fixture("autoedit-sfx");
        let case = cases
            .iter()
            .find(|case| case["name"] == "mapping")
            .expect("mapping case");
        let expected = &case["output"];
        let mapped: Vec<f64> = [0.0, 1.0, 2.0]
            .iter()
            .map(|time| source_time_to_timeline(*time, 5.0, 2.0))
            .collect();
        assert_json_close(
            &serde_json::to_value(mapped).expect("serialises"),
            &expected["sourceToTimeline"],
            "sourceToTimeline",
        );
        let visible = [
            source_interval_visible(0.0, 1.0, 5.0, 10.0, 2.0),
            source_interval_visible(9.0, 12.0, 5.0, 10.0, 2.0),
        ];
        assert_json_close(
            &serde_json::to_value(visible).expect("serialises"),
            &expected["visible"],
            "visible",
        );
    }

    fn generate_project() -> ezdit_model::Project {
        let clip = Clip {
            id: ClipId::from("clip-screen"),
            name: "clip-screen".to_owned(),
            kind: ClipKind::Screen,
            start: 5.0,
            duration: 10.0,
            source_in: 2.0,
            media_id: Some(AssetId::from("asset-1")),
            transform: Transform::default(),
            keyframes: ezdit_model::ClipKeyframes::default(),
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: ClipEffects {
                cursor: true,
                ..ClipEffects::default()
            },
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: Default::default(),
        };
        let mut project = ezdit_model::Project::blank(ProjectId::from("project"), "Project");
        project.tracks = vec![
            Track {
                id: TrackId::from("track-video"),
                kind: TrackKind::Video,
                name: "track-video".to_owned(),
                muted: false,
                locked: false,
                clips: vec![clip],
                extra: Default::default(),
            },
            Track {
                id: TrackId::from("track-mic"),
                kind: TrackKind::Audio,
                name: "track-mic".to_owned(),
                muted: false,
                locked: false,
                clips: Vec::new(),
                extra: Default::default(),
            },
        ];
        project
    }

    #[test]
    fn golden_apply() {
        let cases = fixture("editor-keys-generate");
        let case = cases
            .iter()
            .find(|case| case["name"] == "applySfxFromTelemetry")
            .expect("applySfxFromTelemetry case");
        let expected = &case["output"];
        let project = generate_project();
        let clicks = track(vec![
            TelemetryEvent::Down {
                t: 3.0,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Up {
                t: 3.08,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Left,
            },
            TelemetryEvent::Down {
                t: 8.0,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Right,
            },
            TelemetryEvent::Up {
                t: 8.08,
                x: 0.5,
                y: 0.5,
                button: MouseButton::Right,
            },
        ]);
        let result = apply_sfx_from_telemetry(
            &project,
            "clip-screen",
            &clicks,
            &SfxPlanOptions::default(),
            true,
        );
        assert_eq!(result.clicks, 2);
        assert_eq!(result.bursts, 0);
        assert_eq!(result.removed, 0);
        assert!(result.ok);
        let track_ids: Vec<String> = result
            .project
            .tracks
            .iter()
            .map(|track| track.id.as_str().to_owned())
            .collect();
        assert_json_close(
            &serde_json::to_value(track_ids).expect("serialises"),
            &expected["trackIds"],
            "trackIds",
        );
        let sfx_track = result
            .project
            .tracks
            .iter()
            .find(|track| track.id.as_str() == SFX_TRACK_ID)
            .expect("sfx track");
        assert_json_close(
            &serde_json::to_value(sfx_track).expect("serialises"),
            &expected["sfxTrack"],
            "sfxTrack",
        );

        let cleared = clear_sfx_for_clip(&result.project, "clip-screen");
        assert_eq!(cleared.removed, 2);
        assert!(
            !cleared
                .project
                .tracks
                .iter()
                .any(|track| track.id.as_str() == SFX_TRACK_ID && !track.clips.is_empty())
        );
    }
}
