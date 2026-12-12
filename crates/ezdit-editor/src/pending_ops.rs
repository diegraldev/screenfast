//! Pending timeline gestures as pure project edits.
//!
//! These functions build the next document; the shell commits the result as one undo entry.

use ezdit_core::{CameraFocusId, CaptionId, ClipId, TrackId, ZoomId};
use ezdit_model::{
    CameraFocusPatch, CameraFocusSegment, Caption, CaptionWord, Project, Track, TrackKind,
    ZoomEase, ZoomFocus, ZoomFocusMode, ZoomSegment, ZoomSpotlight,
};
use serde::{Deserialize, Serialize};

use crate::ops::{extra_bool, extra_number, move_clip, remove_clip, ripple_delete, split_clip};
use crate::util::{clamp, js_round, new_uuid, now_iso8601, round_time};

/// Optional track flags the timeline edits but the schema keeps in the extra map.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackExtras {
    pub solo: Option<bool>,
    pub hidden: Option<bool>,
    /// Linear gain, 0..2.
    pub volume: Option<f64>,
}

/// Resolved track flags and gain.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTrackExtras {
    pub solo: bool,
    pub hidden: bool,
    pub volume: f64,
}

/// Reads the timeline extras with their schema defaults.
#[must_use]
pub fn read_track_extras(track: &Track) -> ResolvedTrackExtras {
    ResolvedTrackExtras {
        solo: extra_bool(&track.extra, "solo").unwrap_or(false),
        hidden: extra_bool(&track.extra, "hidden").unwrap_or(false),
        volume: extra_number(&track.extra, "volume").unwrap_or(1.0),
    }
}

fn clamp_volume(value: f64) -> f64 {
    if !value.is_finite() {
        return 1.0;
    }
    clamp(value, 0.0, 2.0)
}

/// Updates one track's solo/hidden/volume extras, returning the input unchanged when identical.
#[must_use]
pub fn set_track_extras(project: &Project, track_id: &TrackId, patch: TrackExtras) -> Project {
    let mut changed = false;
    let tracks = project
        .tracks
        .iter()
        .map(|track| {
            if track.id != *track_id {
                return track.clone();
            }
            let current = read_track_extras(track);
            let next = ResolvedTrackExtras {
                solo: patch.solo.unwrap_or(current.solo),
                hidden: patch.hidden.unwrap_or(current.hidden),
                volume: clamp_volume(patch.volume.unwrap_or(current.volume)),
            };
            if next == current {
                return track.clone();
            }
            changed = true;
            let mut updated = track.clone();
            updated
                .extra
                .insert("solo".to_owned(), serde_json::Value::Bool(next.solo));
            updated
                .extra
                .insert("hidden".to_owned(), serde_json::Value::Bool(next.hidden));
            updated.extra.insert(
                "volume".to_owned(),
                from_f64(next.volume).unwrap_or(serde_json::Value::Null),
            );
            updated
        })
        .collect();
    if changed {
        Project {
            tracks,
            updated_at: now_iso8601(),
            ..project.clone()
        }
    } else {
        project.clone()
    }
}

fn from_f64(value: f64) -> Option<serde_json::Value> {
    serde_json::Number::from_f64(value).map(serde_json::Value::Number)
}

/// One clip move in a multi-clip gesture.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipMove {
    pub clip_id: ClipId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<TrackId>,
    pub start: f64,
}

/// Moves several clips in one transaction.
#[must_use]
pub fn move_clips(project: &Project, moves: &[ClipMove]) -> Project {
    let mut next = project.clone();
    for item in moves {
        let target = item.track_id.clone().or_else(|| {
            next.find_track_of_clip(&item.clip_id)
                .map(|track| track.id.clone())
        });
        if let Some(target) = target {
            next = move_clip(&next, &item.clip_id, &target, item.start);
        }
    }
    next
}

/// Removes several clips.
#[must_use]
pub fn remove_clips(project: &Project, clip_ids: &[ClipId]) -> Project {
    let mut next = project.clone();
    for clip_id in clip_ids {
        next = remove_clip(&next, clip_id);
    }
    next
}

/// Removes a track and every clip on it. Locked tracks are protected.
#[must_use]
pub fn remove_track(project: &Project, track_id: &TrackId) -> Project {
    let Some(track) = project.tracks.iter().find(|track| &track.id == track_id) else {
        return project.clone();
    };
    if track.locked {
        return project.clone();
    }
    let tracks: Vec<Track> = project
        .tracks
        .iter()
        .filter(|candidate| &candidate.id != track_id)
        .cloned()
        .collect();
    if tracks.len() == project.tracks.len() {
        return project.clone();
    }
    Project {
        tracks,
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Moves a track one slot up or down inside its own kind group.
#[must_use]
pub fn move_track(project: &Project, track_id: &TrackId, delta: i32) -> Project {
    let Some(track) = project.tracks.iter().find(|track| &track.id == track_id) else {
        return project.clone();
    };
    let group: Vec<&Track> = project
        .tracks
        .iter()
        .filter(|candidate| candidate.kind == track.kind)
        .collect();
    let Some(position) = group.iter().position(|candidate| candidate.id == *track_id) else {
        return project.clone();
    };
    let Some(neighbor) = position
        .checked_add_signed(delta as isize)
        .and_then(|index| group.get(index))
    else {
        return project.clone();
    };
    let Some(source_index) = project
        .tracks
        .iter()
        .position(|candidate| candidate.id == *track_id)
    else {
        return project.clone();
    };
    let Some(target_index) = project
        .tracks
        .iter()
        .position(|candidate| candidate.id == neighbor.id)
    else {
        return project.clone();
    };
    let mut tracks = project.tracks.clone();
    tracks[source_index] = (*neighbor).clone();
    tracks[target_index] = (*track).clone();
    Project {
        tracks,
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Splits every selected clip that contains `time`, as one undo entry.
#[must_use]
pub fn split_clips_at_time(project: &Project, clip_ids: &[ClipId], time: f64) -> Project {
    let mut next = project.clone();
    for clip_id in clip_ids {
        next = split_clip(&next, clip_id, time);
    }
    next
}

/// Ripple-deletes several clips.
#[must_use]
pub fn ripple_delete_many(project: &Project, clip_ids: &[ClipId]) -> Project {
    let mut next = project.clone();
    for clip_id in clip_ids {
        next = ripple_delete(&next, clip_id);
    }
    next
}

/// Clips that can be split at `time` (used to decide if the S key is a no-op).
#[must_use]
pub fn splittable_clips_at_time(project: &Project, clip_ids: &[ClipId], time: f64) -> Vec<ClipId> {
    let mut result = Vec::new();
    for track in &project.tracks {
        if track.locked {
            continue;
        }
        for clip in &track.clips {
            if !clip_ids.contains(&clip.id) {
                continue;
            }
            let local = time - clip.start;
            if local > 0.05 && local < clip.duration - 0.05 {
                result.push(clip.id.clone());
            }
        }
    }
    result
}

/// Patch applied to an editable zoom block.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomPatch {
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub scale: Option<f64>,
    pub focus: Option<ZoomFocusPatch>,
    pub spotlight: Option<ZoomSpotlightPatch>,
    pub ease: Option<ZoomEase>,
}

/// Partial zoom focus.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomFocusPatch {
    pub mode: Option<ZoomFocusMode>,
    pub x: Option<f64>,
    pub y: Option<f64>,
}

/// Partial zoom spotlight.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomSpotlightPatch {
    pub enabled: Option<bool>,
    pub dim: Option<f64>,
    pub radius: Option<f64>,
    pub feather: Option<f64>,
}

const MIN_ZOOM_DURATION: f64 = 0.2;

/// Default spotlight for new zoom blocks.
#[must_use]
pub fn default_zoom_spotlight() -> ZoomSpotlight {
    ZoomSpotlight {
        enabled: false,
        dim: 0.35,
        radius: 0.28,
        feather: 0.35,
    }
}

/// Returns the project's zoom blocks.
#[must_use]
pub fn read_zooms(project: &Project) -> Vec<ZoomSegment> {
    project.zooms.clone().unwrap_or_default()
}

fn with_zooms(project: &Project, zooms: Vec<ZoomSegment>) -> Project {
    let mut sorted = zooms;
    sorted.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Project {
        zooms: Some(sorted),
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Creates a zoom block with the editor defaults.
#[must_use]
pub fn create_zoom_segment(id: ZoomId, start: f64, duration: f64) -> ZoomSegment {
    let safe_start = start.max(0.0);
    ZoomSegment {
        id,
        start: safe_start,
        end: safe_start + MIN_ZOOM_DURATION.max(duration),
        scale: 1.5,
        focus: ZoomFocus::default(),
        spotlight: Some(default_zoom_spotlight()),
        ease: Some(ZoomEase::Spring),
        effect: None,
        ramp_in: None,
        ramp_out: None,
        clicks: None,
        focus_width: None,
        focus_height: None,
        extra: Default::default(),
    }
}

/// Adds a zoom block and keeps the lane sorted by start.
#[must_use]
pub fn add_zoom(project: &Project, zoom: ZoomSegment) -> Project {
    let mut zooms = read_zooms(project);
    zooms.push(zoom);
    with_zooms(project, zooms)
}

/// Removes a zoom block.
#[must_use]
pub fn remove_zoom(project: &Project, zoom_id: &ZoomId) -> Project {
    let zooms = read_zooms(project);
    let next: Vec<ZoomSegment> = zooms
        .iter()
        .filter(|zoom| zoom.id != *zoom_id)
        .cloned()
        .collect();
    if next.len() == zooms.len() {
        project.clone()
    } else {
        with_zooms(project, next)
    }
}

/// Moves a zoom block, keeping its duration.
#[must_use]
pub fn move_zoom(project: &Project, zoom_id: &ZoomId, start: f64) -> Project {
    let mut changed = false;
    let next = read_zooms(project)
        .into_iter()
        .map(|zoom| {
            if zoom.id != *zoom_id {
                return zoom;
            }
            let next_start = start.max(0.0);
            if (next_start - zoom.start).abs() < 1e-9 {
                return zoom;
            }
            changed = true;
            ZoomSegment {
                start: next_start,
                end: next_start + (zoom.end - zoom.start),
                ..zoom
            }
        })
        .collect();
    if changed {
        with_zooms(project, next)
    } else {
        project.clone()
    }
}

/// Trims one edge of a zoom block.
#[must_use]
pub fn trim_zoom(project: &Project, zoom_id: &ZoomId, edge: &str, time: f64) -> Project {
    let mut changed = false;
    let next = read_zooms(project)
        .into_iter()
        .map(|zoom| {
            if zoom.id != *zoom_id {
                return zoom;
            }
            if edge == "start" {
                let start = time.min(zoom.end - MIN_ZOOM_DURATION).max(0.0);
                if (start - zoom.start).abs() < 1e-9 {
                    return zoom;
                }
                changed = true;
                ZoomSegment { start, ..zoom }
            } else {
                let end = (zoom.start + MIN_ZOOM_DURATION).max(time);
                if (end - zoom.end).abs() < 1e-9 {
                    return zoom;
                }
                changed = true;
                ZoomSegment { end, ..zoom }
            }
        })
        .collect();
    if changed {
        with_zooms(project, next)
    } else {
        project.clone()
    }
}

/// Applies an editable-field patch to a zoom block.
#[must_use]
pub fn update_zoom(project: &Project, zoom_id: &ZoomId, patch: &ZoomPatch) -> Project {
    let mut changed = false;
    let next = read_zooms(project)
        .into_iter()
        .map(|zoom| {
            if zoom.id != *zoom_id {
                return zoom;
            }
            let start = patch.start.map_or(zoom.start, |value| value.max(0.0));
            let end = patch
                .end
                .map_or(zoom.end, |value| value.max(start + MIN_ZOOM_DURATION));
            let scale = patch.scale.map_or(zoom.scale, |value| value.max(1.0));
            let focus = patch.focus.map_or(zoom.focus, |focus| ZoomFocus {
                mode: focus.mode.unwrap_or(zoom.focus.mode),
                x: focus.x.unwrap_or(zoom.focus.x),
                y: focus.y.unwrap_or(zoom.focus.y),
            });
            let spotlight = patch.spotlight.map_or(zoom.spotlight, |spotlight| {
                let base = zoom.spotlight.unwrap_or_else(default_zoom_spotlight);
                Some(ZoomSpotlight {
                    enabled: spotlight.enabled.unwrap_or(base.enabled),
                    dim: spotlight.dim.unwrap_or(base.dim),
                    radius: spotlight.radius.unwrap_or(base.radius),
                    feather: spotlight.feather.unwrap_or(base.feather),
                })
            });
            changed = true;
            ZoomSegment {
                start,
                end,
                scale,
                focus,
                spotlight,
                ease: patch.ease.or(zoom.ease),
                ..zoom
            }
        })
        .collect();
    if changed {
        with_zooms(project, next)
    } else {
        project.clone()
    }
}

/// Returns the project's camera fullscreen segments.
#[must_use]
pub fn read_camera_focus(project: &Project) -> Vec<CameraFocusSegment> {
    project.camera_focus.clone()
}

fn apply_camera_focus_op(
    project: &Project,
    op: impl FnOnce(&std::sync::Arc<Project>) -> std::sync::Arc<Project>,
) -> Project {
    (*op(&std::sync::Arc::new(project.clone()))).clone()
}

/// Creates a camera fullscreen segment with the default 0.85s ramps.
#[must_use]
pub fn create_camera_focus_segment(
    id: CameraFocusId,
    start: f64,
    duration: f64,
) -> CameraFocusSegment {
    let safe_start = start.max(0.0);
    CameraFocusSegment {
        id,
        start: safe_start,
        end: safe_start + ezdit_model::MIN_CAMERA_FOCUS_DURATION.max(duration),
        transition_in: ezdit_model::DEFAULT_CAMERA_FOCUS_TRANSITION,
        transition_out: ezdit_model::DEFAULT_CAMERA_FOCUS_TRANSITION,
        extra: Default::default(),
    }
}

/// Adds a camera fullscreen segment and keeps the lane sorted by start.
#[must_use]
pub fn add_camera_focus(project: &Project, segment: CameraFocusSegment) -> Project {
    apply_camera_focus_op(project, |project| {
        ezdit_model::add_camera_focus(project, segment.clone())
    })
}

/// Removes a camera fullscreen segment.
#[must_use]
pub fn remove_camera_focus(project: &Project, id: &CameraFocusId) -> Project {
    apply_camera_focus_op(project, |project| {
        ezdit_model::remove_camera_focus(project, id)
    })
}

/// Moves a camera fullscreen segment, keeping its duration and ramps.
#[must_use]
pub fn move_camera_focus(project: &Project, id: &CameraFocusId, start: f64) -> Project {
    let Some(segment) = project
        .camera_focus
        .iter()
        .find(|segment| &segment.id == id)
    else {
        return project.clone();
    };
    let duration = (segment.end - segment.start).max(ezdit_model::MIN_CAMERA_FOCUS_DURATION);
    let start = start.max(0.0);
    apply_camera_focus_op(project, |project| {
        ezdit_model::edit_camera_focus(
            project,
            id,
            CameraFocusPatch {
                start: Some(start),
                end: Some(start + duration),
                ..CameraFocusPatch::default()
            },
        )
    })
}

/// Trims one edge (`"start"` / `"end"`) of a camera fullscreen segment.
#[must_use]
pub fn trim_camera_focus(project: &Project, id: &CameraFocusId, edge: &str, time: f64) -> Project {
    let patch = if edge == "start" {
        CameraFocusPatch {
            start: Some(time),
            ..CameraFocusPatch::default()
        }
    } else {
        CameraFocusPatch {
            end: Some(time),
            ..CameraFocusPatch::default()
        }
    };
    apply_camera_focus_op(project, |project| {
        ezdit_model::edit_camera_focus(project, id, patch)
    })
}

/// Applies a patch to a camera fullscreen segment.
#[must_use]
pub fn update_camera_focus(
    project: &Project,
    id: &CameraFocusId,
    patch: &CameraFocusPatch,
) -> Project {
    let patch = *patch;
    apply_camera_focus_op(project, |project| {
        ezdit_model::edit_camera_focus(project, id, patch)
    })
}

const MIN_CAPTION_DURATION: f64 = 0.1;

fn words_to_text(words: &[CaptionWord]) -> String {
    words
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn sort_captions(captions: Vec<Caption>) -> Vec<Caption> {
    let mut sorted = captions;
    sorted.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    sorted
}

/// Creates a caption block with the editor defaults.
#[must_use]
pub fn create_caption(id: CaptionId, start: f64, duration: f64, text: &str) -> Caption {
    let safe_start = start.max(0.0);
    Caption {
        id,
        start: safe_start,
        end: safe_start + MIN_CAPTION_DURATION.max(duration),
        text: text.to_owned(),
        words: Vec::new(),
        style: None,
        extra: Default::default(),
    }
}

/// Adds a caption and keeps the lane sorted.
#[must_use]
pub fn add_caption(project: &Project, caption: Caption) -> Project {
    let mut captions = project.captions.clone();
    captions.push(caption);
    Project {
        captions: sort_captions(captions),
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Removes a caption.
#[must_use]
pub fn remove_caption(project: &Project, caption_id: &CaptionId) -> Project {
    let next: Vec<Caption> = project
        .captions
        .iter()
        .filter(|caption| caption.id != *caption_id)
        .cloned()
        .collect();
    if next.len() == project.captions.len() {
        project.clone()
    } else {
        Project {
            captions: next,
            updated_at: now_iso8601(),
            ..project.clone()
        }
    }
}

/// Rewrites caption text, preserving word timing when the token count is unchanged.
#[must_use]
pub fn update_caption_text(project: &Project, caption_id: &CaptionId, text: &str) -> Project {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let tokens: Vec<&str> = clean.split_whitespace().collect();
    let mut changed = false;
    let captions = project
        .captions
        .iter()
        .map(|caption| {
            if caption.id != *caption_id {
                return caption.clone();
            }
            let same_words = caption.words.is_empty()
                || (caption.words.len() == tokens.len()
                    && caption
                        .words
                        .iter()
                        .zip(tokens.iter())
                        .all(|(word, token)| word.text == *token));
            if caption.text == clean && same_words {
                return caption.clone();
            }
            let words = if same_words {
                caption.words.clone()
            } else if caption.words.len() == tokens.len() {
                caption
                    .words
                    .iter()
                    .zip(tokens.iter())
                    .map(|(word, token)| CaptionWord {
                        text: (*token).to_owned(),
                        ..word.clone()
                    })
                    .collect()
            } else {
                Vec::new()
            };
            changed = true;
            Caption {
                text: clean.clone(),
                words,
                ..caption.clone()
            }
        })
        .collect();
    if changed {
        Project {
            captions,
            updated_at: now_iso8601(),
            ..project.clone()
        }
    } else {
        project.clone()
    }
}

/// Moves a caption and its word timings.
#[must_use]
pub fn move_caption(project: &Project, caption_id: &CaptionId, start: f64) -> Project {
    let mut changed = false;
    let captions = project
        .captions
        .iter()
        .map(|caption| {
            if caption.id != *caption_id {
                return caption.clone();
            }
            let next_start = start.max(0.0);
            let delta = next_start - caption.start;
            if delta.abs() < 1e-9 {
                return caption.clone();
            }
            changed = true;
            Caption {
                start: next_start,
                end: caption.end + delta,
                words: caption
                    .words
                    .iter()
                    .map(|word| CaptionWord {
                        start: word.start + delta,
                        end: word.end + delta,
                        ..word.clone()
                    })
                    .collect(),
                ..caption.clone()
            }
        })
        .collect();
    if changed {
        Project {
            captions,
            updated_at: now_iso8601(),
            ..project.clone()
        }
    } else {
        project.clone()
    }
}

/// Trims one edge of a caption, dropping words outside the new range.
#[must_use]
pub fn trim_caption(project: &Project, caption_id: &CaptionId, edge: &str, time: f64) -> Project {
    let mut changed = false;
    let captions = project
        .captions
        .iter()
        .map(|caption| {
            if caption.id != *caption_id {
                return caption.clone();
            }
            let start = if edge == "start" {
                time.min(caption.end - MIN_CAPTION_DURATION).max(0.0)
            } else {
                caption.start
            };
            let end = if edge == "end" {
                (caption.start + MIN_CAPTION_DURATION).max(time)
            } else {
                caption.end
            };
            if (start - caption.start).abs() < 1e-9 && (end - caption.end).abs() < 1e-9 {
                return caption.clone();
            }
            changed = true;
            let kept: Vec<CaptionWord> = caption
                .words
                .iter()
                .filter(|word| word.end > start + 1e-6 && word.start < end - 1e-6)
                .cloned()
                .collect();
            let text = if !caption.words.is_empty() && !kept.is_empty() {
                words_to_text(&kept)
            } else {
                caption.text.clone()
            };
            Caption {
                start,
                end,
                words: kept,
                text,
                ..caption.clone()
            }
        })
        .collect();
    if changed {
        Project {
            captions,
            updated_at: now_iso8601(),
            ..project.clone()
        }
    } else {
        project.clone()
    }
}

/// Splits a caption at a timeline time.
#[must_use]
pub fn split_caption(project: &Project, caption_id: &CaptionId, time: f64) -> Project {
    let Some(caption) = project
        .captions
        .iter()
        .find(|caption| caption.id == *caption_id)
    else {
        return project.clone();
    };
    if time <= caption.start + MIN_CAPTION_DURATION || time >= caption.end - MIN_CAPTION_DURATION {
        return project.clone();
    }

    let mut left_words: Vec<CaptionWord> = Vec::new();
    let mut right_words: Vec<CaptionWord> = Vec::new();
    let mut left_text = String::new();
    let mut right_text = String::new();

    if !caption.words.is_empty() {
        left_words = caption
            .words
            .iter()
            .filter(|word| word.start < time)
            .cloned()
            .collect();
        right_words = caption
            .words
            .iter()
            .filter(|word| word.start >= time)
            .cloned()
            .collect();
        if !left_words.is_empty() && !right_words.is_empty() {
            left_text = words_to_text(&left_words);
            right_text = words_to_text(&right_words);
        }
    }

    if left_text.is_empty() || right_text.is_empty() {
        let ratio = (time - caption.start) / (caption.end - caption.start);
        let tokens: Vec<&str> = caption.text.split_whitespace().collect();
        if tokens.len() >= 2 {
            let token_index = (js_round(tokens.len() as f64 * ratio) as usize)
                .max(1)
                .min(tokens.len() - 1);
            left_text = tokens[..token_index].join(" ");
            right_text = tokens[token_index..].join(" ");
        } else {
            let length = caption.text.chars().count();
            let index = (js_round(length as f64 * ratio) as usize)
                .max(1)
                .min(length.saturating_sub(1).max(1));
            let chars: Vec<char> = caption.text.chars().collect();
            left_text = chars[..index.min(chars.len())]
                .iter()
                .collect::<String>()
                .trim()
                .to_owned();
            right_text = chars[index.min(chars.len())..]
                .iter()
                .collect::<String>()
                .trim()
                .to_owned();
        }
        left_words = Vec::new();
        right_words = Vec::new();
        if left_text.is_empty() || right_text.is_empty() {
            return project.clone();
        }
    }

    let left = Caption {
        end: time,
        text: left_text,
        words: left_words,
        ..caption.clone()
    };
    let right = Caption {
        id: CaptionId::from(new_uuid()),
        start: time,
        text: right_text,
        words: right_words,
        ..caption.clone()
    };
    let mut captions: Vec<Caption> = project
        .captions
        .iter()
        .filter(|candidate| candidate.id != *caption_id)
        .cloned()
        .collect();
    captions.push(left);
    captions.push(right);
    Project {
        captions: sort_captions(captions),
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Merges a caption with an explicit neighbour or the next/previous caption.
#[must_use]
pub fn merge_caption(
    project: &Project,
    caption_id: &CaptionId,
    neighbor_id: Option<&CaptionId>,
) -> Project {
    let sorted = sort_captions(project.captions.clone());
    let Some(index) = sorted.iter().position(|caption| caption.id == *caption_id) else {
        return project.clone();
    };
    let selected = sorted[index].clone();
    // An explicit neighbour that is missing is a no-op; only the implicit case falls back.
    let neighbor = match neighbor_id {
        Some(id) => sorted.iter().find(|caption| caption.id == *id).cloned(),
        None => sorted
            .get(index + 1)
            .or_else(|| index.checked_sub(1).and_then(|i| sorted.get(i)))
            .cloned(),
    };
    let Some(neighbor) = neighbor else {
        return project.clone();
    };
    if neighbor.id == selected.id {
        return project.clone();
    }

    let (earlier, later) = if selected.start <= neighbor.start {
        (selected, neighbor)
    } else {
        (neighbor, selected)
    };
    let mut words: Vec<CaptionWord> = earlier.words.clone();
    words.extend(later.words.clone());
    words.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let merged = Caption {
        id: earlier.id.clone(),
        start: earlier.start.min(later.start),
        end: earlier.end.max(later.end),
        text: format!("{} {}", earlier.text, later.text).trim().to_owned(),
        words,
        ..earlier.clone()
    };
    let mut captions: Vec<Caption> = project
        .captions
        .iter()
        .filter(|caption| caption.id != earlier.id && caption.id != later.id)
        .cloned()
        .collect();
    captions.push(merged);
    Project {
        captions: sort_captions(captions),
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Rounds a created clip start like `Math.round(value * 1000) / 1000`.
#[must_use]
pub fn round_start(value: f64) -> f64 {
    round_time(value)
}

/// Keeps the unused import warning away in builds without the optional helpers.
#[allow(dead_code)]
fn _assert_track_kind(_: TrackKind) {}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_model::ProjectId;

    fn caption(id: &str, start: f64) -> Caption {
        Caption {
            id: CaptionId::from(id),
            start,
            end: start + 1.0,
            text: id.to_owned(),
            words: Vec::new(),
            style: None,
            extra: Default::default(),
        }
    }

    fn project() -> Project {
        Project {
            captions: vec![caption("a", 0.0), caption("b", 2.0)],
            ..Project::blank(ProjectId::from("p"), "Untitled")
        }
    }

    #[test]
    fn missing_explicit_neighbor_is_a_no_op() {
        let merged = merge_caption(
            &project(),
            &CaptionId::from("a"),
            Some(&CaptionId::from("gone")),
        );
        assert_eq!(merged, project());
    }

    #[test]
    fn implicit_neighbor_is_the_next_caption() {
        let merged = merge_caption(&project(), &CaptionId::from("a"), None);
        assert_eq!(merged.captions.len(), 1);
        assert_eq!(merged.captions[0].id, CaptionId::from("a"));
        assert_eq!(merged.captions[0].text, "a b");
    }
}
