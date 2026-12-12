//! Pure document edits.
//!
//! Every function takes the current project by [`Arc`] and returns the project unchanged
//! (the same `Arc`, so `Arc::ptr_eq` holds) when the edit is a no-op. The reference implementation
//! lives in `src/state/ops.ts`; behaviour, tolerances and ordering are ported exactly.
//!
//! Structural edits reconcile crossfades: a transition whose overlap no longer matches the clip
//! before it is cleared rather than rendered against the wrong neighbour.

use crate::schema::{
    BlurBlock, CameraFocusSegment, Caption, CaptionPosition, CaptionPreset, CaptionStyle,
    CaptionWord, Clip, ClipEffects, ClipKeyframes, CropRect, DeviceFrame, Keyframe, KeystrokeChip,
    KeystrokePosition, MAX_EDGE_MARGIN, MaskStyle, Project, Shadow, TextPlacement, Track,
    TrackKind, Transform, ZoomSegment,
};
use crate::time;
use crate::{AssetId, CameraFocusId, ClipId, TrackId};
use std::sync::Arc;

/// Shortest clip allowed after a split or trim, in seconds.
pub const MIN_CLIP_DURATION: f64 = 0.05;

/// Floating-point tolerance for clip edges, in seconds.
const EPSILON: f64 = 1e-4;

/// Which edge of a clip a trim drags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimEdge {
    /// The left edge: moves `start` and `sourceIn` together.
    Start,
    /// The right edge: moves `duration` only.
    End,
}

/// Partial [`Transform`] update. Absent fields keep their current value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TransformPatch {
    /// Horizontal placement in project pixels.
    pub x: Option<f64>,
    /// Vertical placement in project pixels.
    pub y: Option<f64>,
    /// Layer width in project pixels.
    pub width: Option<f64>,
    /// Layer height in project pixels.
    pub height: Option<f64>,
    /// Uniform scale.
    pub scale: Option<f64>,
    /// Rotation in degrees.
    pub rotation: Option<f64>,
    /// Opacity, `0..1`.
    pub opacity: Option<f64>,
    /// Corner radius in pixels.
    pub radius: Option<f64>,
}

/// Partial fade update. Absent fields keep their current value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClipFades {
    /// Ramp length at the start, in seconds.
    pub fade_in: Option<f64>,
    /// Ramp length at the end, in seconds.
    pub fade_out: Option<f64>,
}

/// Partial [`Track`] metadata update.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackPatch {
    /// Display name.
    pub name: Option<String>,
    /// Mute switch.
    pub muted: Option<bool>,
    /// Lock switch.
    pub locked: Option<bool>,
}

/// Partial [`Clip`] update.
///
/// Nullable clip fields use `Option<Option<T>>`: `None` leaves the field alone,
/// `Some(None)` clears it and `Some(Some(value))` sets it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClipPatch {
    /// Display name.
    pub name: Option<String>,
    /// Clip kind.
    pub kind: Option<crate::schema::ClipKind>,
    /// Timeline start.
    pub start: Option<f64>,
    /// Visible duration.
    pub duration: Option<f64>,
    /// Source offset.
    pub source_in: Option<f64>,
    /// Linked media asset.
    pub media_id: Option<Option<AssetId>>,
    /// Full replacement transform.
    pub transform: Option<Transform>,
    /// Full replacement keyframes.
    pub keyframes: Option<ClipKeyframes>,
    /// Audio gain.
    pub volume: Option<f64>,
    /// Audio fade-in.
    pub fade_in: Option<f64>,
    /// Audio fade-out.
    pub fade_out: Option<f64>,
    /// Video fade-in against black.
    pub video_fade_in: Option<f64>,
    /// Video fade-out against black.
    pub video_fade_out: Option<f64>,
    /// Crossfade length towards the previous clip.
    pub crossfade: Option<Option<f64>>,
    /// Mute switch.
    pub muted: Option<bool>,
    /// Effect switches.
    pub effects: Option<ClipEffects>,
    /// Drop-shadow override.
    pub shadow: Option<Option<Shadow>>,
    /// Source crop.
    pub crop: Option<Option<CropRect>>,
    /// Shape mask.
    pub mask: Option<Option<MaskStyle>>,
    /// Device chrome.
    pub frame: Option<Option<DeviceFrame>>,
}

impl ClipPatch {
    /// Returns `true` when the patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Partial [`Caption`] update.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptionPatch {
    /// Timeline start.
    pub start: Option<f64>,
    /// Timeline end.
    pub end: Option<f64>,
    /// Caption text.
    pub text: Option<String>,
    /// Word timings.
    pub words: Option<Vec<CaptionWord>>,
    /// Typography override.
    pub style: Option<Option<CaptionStyle>>,
}

impl CaptionPatch {
    /// Returns `true` when the patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Partial [`KeystrokeOverlayStyle`] update.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeystrokeStylePatch {
    /// Whether the lane renders.
    pub enabled: Option<bool>,
    /// Corner anchor.
    pub position: Option<crate::schema::KeystrokePosition>,
    /// Font size at the 1080p reference width.
    pub size: Option<f64>,
    /// Plate/text opacity.
    pub opacity: Option<f64>,
    /// Space from the canvas border in authored pixels (1080p reference),
    /// clamped to `0.0..=200.0` on apply.
    pub margin: Option<f64>,
}

impl KeystrokeStylePatch {
    /// Returns `true` when the patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Partial [`CameraFocusSegment`] update. Absent fields keep their current value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CameraFocusPatch {
    /// Segment start in seconds.
    pub start: Option<f64>,
    /// Segment end in seconds.
    pub end: Option<f64>,
    /// Ramp into fullscreen, in seconds.
    pub transition_in: Option<f64>,
    /// Ramp back to the picture-in-picture corner, in seconds.
    pub transition_out: Option<f64>,
}

impl CameraFocusPatch {
    /// Returns `true` when the patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Copies clips into starting-time order. The sort is stable, matching `Array.prototype.sort`.
#[must_use]
pub fn sorted_clips(mut clips: Vec<Clip>) -> Vec<Clip> {
    sort_clips(&mut clips);
    clips
}

/// Returns the track kind a clip kind belongs to.
#[must_use]
pub fn track_kind_for_clip(kind: crate::schema::ClipKind) -> TrackKind {
    if kind == crate::schema::ClipKind::Audio {
        TrackKind::Audio
    } else {
        TrackKind::Video
    }
}

/// Adds a track. `position` is 0-based inside the kind's own group; `None` puts video on top and
/// audio at the bottom. Video always stays above audio.
#[must_use]
pub fn add_track(project: &Arc<Project>, kind: TrackKind, position: Option<i32>) -> Arc<Project> {
    let same_kind = project
        .tracks
        .iter()
        .filter(|track| track.kind == kind)
        .count();
    let group_start = project.tracks.iter().position(|track| track.kind == kind);
    let insert_base = match group_start {
        Some(index) => index,
        None => {
            if kind == TrackKind::Video {
                0
            } else {
                project.tracks.len()
            }
        }
    };
    let requested = position.unwrap_or(if kind == TrackKind::Video {
        0
    } else {
        same_kind as i32
    });
    let max_position = same_kind as i32;
    let offset = requested.clamp(0, max_position) as usize;
    let label = if kind == TrackKind::Video {
        "Video"
    } else {
        "Audio"
    };
    let track = Track {
        id: TrackId::from(crate::factory::fresh_id()),
        kind,
        name: format!("{label} {}", same_kind + 1),
        muted: false,
        locked: false,
        clips: Vec::new(),
        extra: crate::Extra::new(),
    };
    let mut next = (**project).clone();
    let index = (insert_base + offset).min(next.tracks.len());
    next.tracks.insert(index, track);
    finish(next)
}

/// Inserts a fully built clip on a track.
///
/// The track must exist, be unlocked and match the clip kind. Clips stay sorted by start, and an
/// already-used clip id is rejected so ids remain unique.
#[must_use]
pub fn add_clip(project: &Arc<Project>, track_id: &TrackId, clip: Clip) -> Arc<Project> {
    let Some(track) = project.tracks.iter().find(|track| &track.id == track_id) else {
        return Arc::clone(project);
    };
    if track.locked || track.kind != track_kind_for_clip(clip.kind) {
        return Arc::clone(project);
    }
    if !clip.start.is_finite() || !clip.duration.is_finite() {
        return Arc::clone(project);
    }
    if clip.start < 0.0 || clip.duration < MIN_CLIP_DURATION {
        return Arc::clone(project);
    }
    if project
        .tracks
        .iter()
        .any(|track| track.clips.iter().any(|item| item.id == clip.id))
    {
        return Arc::clone(project);
    }
    with_track(project, track_id, |track| {
        let mut next = track.clone();
        next.clips.push(clip);
        sort_clips(&mut next.clips);
        Some(next)
    })
}

/// Moves a clip to another track of the same kind and/or a new start time.
///
/// Moving clears the clip's crossfade; both tracks reconcile their remaining transitions.
#[must_use]
pub fn move_clip(
    project: &Arc<Project>,
    clip_id: &ClipId,
    target_track_id: &TrackId,
    start: f64,
) -> Arc<Project> {
    let Some(source_index) = project
        .tracks
        .iter()
        .position(|track| track.clips.iter().any(|clip| &clip.id == clip_id))
    else {
        return Arc::clone(project);
    };
    let Some(target_index) = project
        .tracks
        .iter()
        .position(|track| &track.id == target_track_id)
    else {
        return Arc::clone(project);
    };
    let source = &project.tracks[source_index];
    let target = &project.tracks[target_index];
    if source.kind != target.kind || source.locked || target.locked {
        return Arc::clone(project);
    }
    let Some(clip) = source
        .clips
        .iter()
        .find(|candidate| &candidate.id == clip_id)
    else {
        return Arc::clone(project);
    };
    let next_start = finite(start, clip.start).max(0.0);
    if (next_start - clip.start).abs() < EPSILON && source.id == target.id {
        return Arc::clone(project);
    }

    let mut next = (**project).clone();
    if source_index == target_index {
        let track = &mut next.tracks[source_index];
        for candidate in &mut track.clips {
            if &candidate.id == clip_id {
                candidate.start = next_start;
                candidate.crossfade = None;
            }
        }
        reconcile_crossfades(&mut track.clips);
        sort_clips(&mut track.clips);
    } else {
        let mut moved = clip.clone();
        moved.start = next_start;
        moved.crossfade = None;
        let source = &mut next.tracks[source_index];
        source.clips.retain(|candidate| &candidate.id != clip_id);
        reconcile_crossfades(&mut source.clips);
        let target = &mut next.tracks[target_index];
        target.clips.push(moved);
        reconcile_crossfades(&mut target.clips);
        sort_clips(&mut target.clips);
    }
    finish(next)
}

/// Applies a partial clip update. Keyframes are replaced, not merged.
#[must_use]
pub fn update_clip(project: &Arc<Project>, clip_id: &ClipId, patch: ClipPatch) -> Arc<Project> {
    if patch.is_empty() {
        return Arc::clone(project);
    }
    map_clip(project, clip_id, |clip| {
        let next = patch.apply(clip);
        if next == *clip { None } else { Some(next) }
    })
}

impl ClipPatch {
    fn apply(self, clip: &Clip) -> Clip {
        let mut next = clip.clone();
        if let Some(value) = self.name {
            next.name = value;
        }
        if let Some(value) = self.kind {
            next.kind = value;
        }
        if let Some(value) = self.start {
            next.start = value;
        }
        if let Some(value) = self.duration {
            next.duration = value;
        }
        if let Some(value) = self.source_in {
            next.source_in = value;
        }
        if let Some(value) = self.media_id {
            next.media_id = value;
        }
        if let Some(value) = self.transform {
            next.transform = value;
        }
        if let Some(value) = self.keyframes {
            next.keyframes = value;
        }
        if let Some(value) = self.volume {
            next.volume = value;
        }
        if let Some(value) = self.fade_in {
            next.fade_in = value;
        }
        if let Some(value) = self.fade_out {
            next.fade_out = value;
        }
        if let Some(value) = self.video_fade_in {
            next.video_fade_in = value;
        }
        if let Some(value) = self.video_fade_out {
            next.video_fade_out = value;
        }
        if let Some(value) = self.crossfade {
            next.crossfade = value;
        }
        if let Some(value) = self.muted {
            next.muted = value;
        }
        if let Some(value) = self.effects {
            next.effects = value;
        }
        if let Some(value) = self.shadow {
            next.shadow = value;
        }
        if let Some(value) = self.crop {
            next.crop = value;
        }
        if let Some(value) = self.mask {
            next.mask = value;
        }
        if let Some(value) = self.frame {
            next.frame = value;
        }
        next
    }
}

/// Patches a track's name, mute and lock state.
#[must_use]
pub fn update_track(project: &Arc<Project>, track_id: &TrackId, patch: TrackPatch) -> Arc<Project> {
    if patch.name.is_none() && patch.muted.is_none() && patch.locked.is_none() {
        return Arc::clone(project);
    }
    with_track(project, track_id, |track| {
        let mut next = track.clone();
        if let Some(value) = &patch.name {
            next.name.clone_from(value);
        }
        if let Some(value) = patch.muted {
            next.muted = value;
        }
        if let Some(value) = patch.locked {
            next.locked = value;
        }
        if next.name == track.name && next.muted == track.muted && next.locked == track.locked {
            None
        } else {
            Some(next)
        }
    })
}

/// Removes a clip without closing the gap.
#[must_use]
pub fn remove_clip(project: &Arc<Project>, clip_id: &ClipId) -> Arc<Project> {
    let Some(track) = project
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|clip| &clip.id == clip_id))
    else {
        return Arc::clone(project);
    };
    let track_id = track.id.clone();
    with_track(project, &track_id, |track| {
        let mut next = track.clone();
        next.clips.retain(|clip| &clip.id != clip_id);
        reconcile_crossfades(&mut next.clips);
        Some(next)
    })
}

/// Splits a clip at a timeline time.
///
/// Both halves keep their source offset so decoding stays continuous across the cut; fades and
/// keyframes are clipped to their half. Returns the project unchanged when the cut would produce
/// a half shorter than [`MIN_CLIP_DURATION`].
#[must_use]
pub fn split_clip(project: &Arc<Project>, clip_id: &ClipId, time: f64) -> Arc<Project> {
    let Some(track) = project
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|clip| &clip.id == clip_id))
    else {
        return Arc::clone(project);
    };
    let Some(clip) = track
        .clips
        .iter()
        .find(|candidate| &candidate.id == clip_id)
    else {
        return Arc::clone(project);
    };
    if !time.is_finite() {
        return Arc::clone(project);
    }
    let local = time - clip.start;
    if local <= MIN_CLIP_DURATION || local >= clip.duration - MIN_CLIP_DURATION {
        return Arc::clone(project);
    }
    let end = clip.start + clip.duration;

    let mut left = clip.clone();
    left.duration = local;
    left.fade_out = 0.0;
    left.video_fade_out = 0.0;
    left.keyframes = slice_keyframes(&clip.keyframes, clip.start, time);
    left = clamp_fades(left);

    let mut right = clip.clone();
    right.id = ClipId::from(crate::factory::fresh_id());
    right.start = time;
    right.duration = clip.duration - local;
    right.source_in = clip.source_in + local;
    right.fade_in = 0.0;
    right.video_fade_in = 0.0;
    right.crossfade = None;
    right.keyframes = slice_keyframes(&clip.keyframes, time, end);
    right = clamp_fades(right);

    let track_id = track.id.clone();
    with_track(project, &track_id, |track| {
        let mut clips: Vec<Clip> = track
            .clips
            .iter()
            .filter(|candidate| &candidate.id != clip_id)
            .cloned()
            .collect();
        clips.push(left);
        clips.push(right);
        reconcile_crossfades(&mut clips);
        sort_clips(&mut clips);
        let mut next = track.clone();
        next.clips = clips;
        Some(next)
    })
}

/// Trims one edge to a timeline time. The source stays locked to the timeline.
#[must_use]
pub fn trim_clip(
    project: &Arc<Project>,
    clip_id: &ClipId,
    edge: TrimEdge,
    time: f64,
) -> Arc<Project> {
    if !time.is_finite() {
        return Arc::clone(project);
    }
    map_clip(project, clip_id, |clip| {
        let next = match edge {
            TrimEdge::Start => {
                let end = clip.start + clip.duration;
                let start = clamp(time, 0.0, end - MIN_CLIP_DURATION);
                let delta = start - clip.start;
                if delta.abs() < EPSILON {
                    return None;
                }
                let mut next = clip.clone();
                next.start = start;
                next.duration = clip.duration - delta;
                next.source_in = (clip.source_in + delta).max(0.0);
                next.crossfade = None;
                next
            }
            TrimEdge::End => {
                let duration = (time - clip.start).max(MIN_CLIP_DURATION);
                if (duration - clip.duration).abs() < EPSILON {
                    return None;
                }
                let mut next = clip.clone();
                next.duration = duration;
                next
            }
        };
        Some(next)
    })
}

/// Sets clip gain, clamped to `0..1`.
#[must_use]
pub fn set_clip_volume(project: &Arc<Project>, clip_id: &ClipId, volume: f64) -> Arc<Project> {
    let next_volume = clamp(finite(volume, 1.0), 0.0, 1.0);
    map_clip(project, clip_id, |clip| {
        if (clip.volume - next_volume).abs() < EPSILON {
            None
        } else {
            let mut next = clip.clone();
            next.volume = next_volume;
            Some(next)
        }
    })
}

/// Sets fade lengths, clamped into the clip.
///
/// Audio clips ramp their gain (`fadeIn`/`fadeOut`); visual clips ramp against black
/// (`videoFadeIn`/`videoFadeOut`).
#[must_use]
pub fn set_clip_fades(project: &Arc<Project>, clip_id: &ClipId, fades: ClipFades) -> Arc<Project> {
    map_clip(project, clip_id, |clip| {
        let max = clip.duration.max(0.0);
        let is_audio = clip.kind == crate::schema::ClipKind::Audio;
        let current_in = if is_audio {
            clip.fade_in
        } else {
            clip.video_fade_in
        };
        let current_out = if is_audio {
            clip.fade_out
        } else {
            clip.video_fade_out
        };
        let fade_in = clamp(finite(fades.fade_in.unwrap_or(current_in), 0.0), 0.0, max);
        let fade_out = clamp(finite(fades.fade_out.unwrap_or(current_out), 0.0), 0.0, max);
        let mut next = clip.clone();
        if is_audio {
            if (clip.fade_in - fade_in).abs() < EPSILON
                && (clip.fade_out - fade_out).abs() < EPSILON
            {
                return None;
            }
            next.fade_in = fade_in;
            next.fade_out = fade_out;
        } else {
            if (clip.video_fade_in - fade_in).abs() < EPSILON
                && (clip.video_fade_out - fade_out).abs() < EPSILON
            {
                return None;
            }
            next.video_fade_in = fade_in;
            next.video_fade_out = fade_out;
        }
        Some(next)
    })
}

/// Merges a partial transform and keeps every value inside sensible ranges.
#[must_use]
pub fn set_clip_transform(
    project: &Arc<Project>,
    clip_id: &ClipId,
    patch: TransformPatch,
) -> Arc<Project> {
    map_clip(project, clip_id, |clip| {
        let mut next = clip.transform;
        if let Some(value) = patch.x {
            next.x = value;
        }
        if let Some(value) = patch.y {
            next.y = value;
        }
        if let Some(value) = patch.width {
            next.width = value;
        }
        if let Some(value) = patch.height {
            next.height = value;
        }
        if let Some(value) = patch.scale {
            next.scale = value;
        }
        if let Some(value) = patch.rotation {
            next.rotation = value;
        }
        if let Some(value) = patch.opacity {
            next.opacity = value;
        }
        if let Some(value) = patch.radius {
            next.radius = value;
        }
        next.opacity = clamp(finite(next.opacity, 1.0), 0.0, 1.0);
        next.scale = finite(next.scale, 1.0).max(0.01);
        next.width = finite(next.width, clip.transform.width).max(1.0);
        next.height = finite(next.height, clip.transform.height).max(1.0);
        next.radius = finite(next.radius, 0.0).max(0.0);
        next.x = finite(next.x, 0.0);
        next.y = finite(next.y, 0.0);
        next.rotation = finite(next.rotation, 0.0);

        if transform_epsilon_eq(&next, &clip.transform) {
            None
        } else {
            let mut updated = clip.clone();
            updated.transform = next;
            Some(updated)
        }
    })
}

/// Creates a smooth crossfade between two adjacent clips on one track.
///
/// The incoming clip moves earlier by the overlap and later clips ripple with it, so the total
/// duration shortens by the fade length. A non-positive `duration` removes the transition.
#[must_use]
pub fn add_crossfade(
    project: &Arc<Project>,
    track_id: &TrackId,
    left_clip_id: &ClipId,
    right_clip_id: &ClipId,
    duration: f64,
) -> Arc<Project> {
    let Some(track) = project.tracks.iter().find(|track| &track.id == track_id) else {
        return Arc::clone(project);
    };
    if track.locked {
        return Arc::clone(project);
    }
    let clips = sorted_clips(track.clips.clone());
    let Some(left_index) = clips.iter().position(|clip| &clip.id == left_clip_id) else {
        return Arc::clone(project);
    };
    let Some(right_index) = clips.iter().position(|clip| &clip.id == right_clip_id) else {
        return Arc::clone(project);
    };
    if right_index != left_index + 1 {
        return Arc::clone(project);
    }
    let (left, right) = (&clips[left_index], &clips[right_index]);

    let requested = finite(duration, 0.0);
    if requested <= 0.0 {
        return remove_crossfade(project, right_clip_id);
    }
    let existing = right.crossfade.unwrap_or(0.0);
    let gap = right.start - (left.start + left.duration);
    if (gap + existing).abs() > EPSILON {
        return Arc::clone(project);
    }
    let limit = left.duration.min(right.duration);
    if limit <= MIN_CLIP_DURATION {
        return Arc::clone(project);
    }
    let next_duration = clamp(requested, MIN_CLIP_DURATION, limit);
    let delta = next_duration - existing;
    if delta.abs() < EPSILON {
        return Arc::clone(project);
    }
    let next_start = right.start - delta;
    if next_start < -EPSILON {
        return Arc::clone(project);
    }

    let updated: Vec<Clip> = clips
        .iter()
        .enumerate()
        .map(|(index, clip)| {
            if index == right_index {
                let mut clip = clip.clone();
                clip.start = next_start.max(0.0);
                clip.crossfade = Some(next_duration);
                clip
            } else if index > right_index {
                let mut clip = clip.clone();
                clip.start = (clip.start - delta).max(0.0);
                clip
            } else {
                clip.clone()
            }
        })
        .collect();
    with_track(project, track_id, |track| {
        let mut next = track.clone();
        next.clips = updated;
        Some(next)
    })
}

/// Removes the crossfade attached to the incoming (right) clip, restoring the original spacing.
#[must_use]
pub fn remove_crossfade(project: &Arc<Project>, clip_id: &ClipId) -> Arc<Project> {
    let Some(track) = project
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|clip| &clip.id == clip_id))
    else {
        return Arc::clone(project);
    };
    let clips = sorted_clips(track.clips.clone());
    let Some(index) = clips.iter().position(|clip| &clip.id == clip_id) else {
        return Arc::clone(project);
    };
    let duration = clips[index].crossfade.unwrap_or(0.0);
    if duration <= 0.0 {
        return Arc::clone(project);
    }
    let updated: Vec<Clip> = clips
        .iter()
        .enumerate()
        .map(|(candidate_index, clip)| {
            let mut clip = clip.clone();
            if candidate_index == index {
                clip.start += duration;
                clip.crossfade = None;
            } else if candidate_index > index {
                clip.start += duration;
            }
            clip
        })
        .collect();
    let track_id = track.id.clone();
    with_track(project, &track_id, |track| {
        let mut next = track.clone();
        next.clips = updated;
        Some(next)
    })
}

/// Deletes a clip and closes the gap it leaves on its own track.
#[must_use]
pub fn ripple_delete(project: &Arc<Project>, clip_id: &ClipId) -> Arc<Project> {
    let Some(track) = project
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|clip| &clip.id == clip_id))
    else {
        return Arc::clone(project);
    };
    let Some(clip) = track
        .clips
        .iter()
        .find(|candidate| &candidate.id == clip_id)
    else {
        return Arc::clone(project);
    };
    let track_id = track.id.clone();
    let removed_start = clip.start;
    let removed_duration = clip.duration;
    with_track(project, &track_id, |track| {
        let mut clips: Vec<Clip> = track
            .clips
            .iter()
            .filter(|candidate| &candidate.id != clip_id)
            .map(|candidate| {
                let mut candidate = candidate.clone();
                if candidate.start >= removed_start + removed_duration - EPSILON {
                    candidate.start = (candidate.start - removed_duration).max(0.0);
                }
                candidate
            })
            .collect();
        reconcile_crossfades(&mut clips);
        sort_clips(&mut clips);
        let mut next = track.clone();
        next.clips = clips;
        Some(next)
    })
}

/// Duplicates a clip directly after itself on the same track.
#[must_use]
pub fn duplicate_clip(project: &Arc<Project>, clip_id: &ClipId) -> Arc<Project> {
    let Some(track) = project
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|clip| &clip.id == clip_id))
    else {
        return Arc::clone(project);
    };
    let Some(clip) = track
        .clips
        .iter()
        .find(|candidate| &candidate.id == clip_id)
    else {
        return Arc::clone(project);
    };
    let mut copy = clip.clone();
    copy.id = ClipId::from(crate::factory::fresh_id());
    copy.name = format!("{} copy", clip.name);
    copy.start = clip.start + clip.duration;
    copy.crossfade = None;
    let track_id = track.id.clone();
    with_track(project, &track_id, |track| {
        let mut clips: Vec<Clip> = track.clips.clone();
        clips.push(copy);
        reconcile_crossfades(&mut clips);
        sort_clips(&mut clips);
        let mut next = track.clone();
        next.clips = clips;
        Some(next)
    })
}

/// Replaces the Effects-lane zoom blocks.
#[must_use]
pub fn set_project_zooms(project: &Arc<Project>, zooms: Vec<ZoomSegment>) -> Arc<Project> {
    if project.zooms.as_deref() == Some(zooms.as_slice()) {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.zooms = Some(zooms);
    finish(next)
}

/// Replaces the timeline blur/redaction blocks.
#[must_use]
pub fn set_project_blurs(project: &Arc<Project>, blurs: Vec<BlurBlock>) -> Arc<Project> {
    if project.blurs.as_deref() == Some(blurs.as_slice()) {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.blurs = Some(blurs);
    finish(next)
}

/// Shortest camera fullscreen segment allowed, in seconds.
pub const MIN_CAMERA_FOCUS_DURATION: f64 = 0.1;

fn camera_focus_transition(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        fallback
    }
}

fn sort_camera_focus(segments: &mut [CameraFocusSegment]) {
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
}

/// Adds a camera fullscreen segment, keeping the lane sorted by start.
///
/// Returns the project unchanged (`Arc::ptr_eq`) when the segment is invalid
/// (non-finite timing) or its id is already in use.
#[must_use]
pub fn add_camera_focus(project: &Arc<Project>, segment: CameraFocusSegment) -> Arc<Project> {
    if !segment.start.is_finite() || !segment.end.is_finite() {
        return Arc::clone(project);
    }
    if project
        .camera_focus
        .iter()
        .any(|existing| existing.id == segment.id)
    {
        return Arc::clone(project);
    }
    let start = segment.start.max(0.0);
    let normalized = CameraFocusSegment {
        start,
        end: segment.end.max(start + MIN_CAMERA_FOCUS_DURATION),
        transition_in: camera_focus_transition(
            segment.transition_in,
            crate::schema::DEFAULT_CAMERA_FOCUS_TRANSITION,
        ),
        transition_out: camera_focus_transition(
            segment.transition_out,
            crate::schema::DEFAULT_CAMERA_FOCUS_TRANSITION,
        ),
        ..segment
    };
    let mut next = (**project).clone();
    next.camera_focus.push(normalized);
    sort_camera_focus(&mut next.camera_focus);
    finish(next)
}

/// Patches one camera fullscreen segment.
///
/// Returns the project unchanged (`Arc::ptr_eq`) for empty patches, missing
/// segments and patches that resolve to the current values.
#[must_use]
pub fn edit_camera_focus(
    project: &Arc<Project>,
    id: &CameraFocusId,
    patch: CameraFocusPatch,
) -> Arc<Project> {
    if patch.is_empty() {
        return Arc::clone(project);
    }
    let Some(index) = project
        .camera_focus
        .iter()
        .position(|segment| &segment.id == id)
    else {
        return Arc::clone(project);
    };
    let current = &project.camera_focus[index];
    let start = patch
        .start
        .filter(|value| value.is_finite())
        .map_or(current.start, |value| value.max(0.0));
    let end = patch
        .end
        .filter(|value| value.is_finite())
        .map_or(current.end, |value| {
            value.max(start + MIN_CAMERA_FOCUS_DURATION)
        })
        .max(start + MIN_CAMERA_FOCUS_DURATION);
    let mut next_segment = current.clone();
    next_segment.start = start;
    next_segment.end = end;
    if let Some(value) = patch.transition_in {
        next_segment.transition_in = camera_focus_transition(value, current.transition_in);
    }
    if let Some(value) = patch.transition_out {
        next_segment.transition_out = camera_focus_transition(value, current.transition_out);
    }
    if next_segment == *current {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.camera_focus[index] = next_segment;
    sort_camera_focus(&mut next.camera_focus);
    finish(next)
}

/// Removes a camera fullscreen segment.
///
/// Returns the project unchanged (`Arc::ptr_eq`) when no segment carries `id`.
#[must_use]
pub fn remove_camera_focus(project: &Arc<Project>, id: &CameraFocusId) -> Arc<Project> {
    if !project.camera_focus.iter().any(|segment| &segment.id == id) {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.camera_focus.retain(|segment| &segment.id != id);
    finish(next)
}

/// Replaces the editable keystroke overlay blocks, sorted by start time.
#[must_use]
pub fn set_project_keystrokes(
    project: &Arc<Project>,
    mut keystrokes: Vec<KeystrokeChip>,
) -> Arc<Project> {
    keystrokes.sort_by(|a, b| a.start.total_cmp(&b.start));
    if project.keystrokes.as_deref() == Some(keystrokes.as_slice()) {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.keystrokes = Some(keystrokes);
    finish(next)
}

/// Patches the keystroke overlay presentation without touching the blocks.
#[must_use]
pub fn update_keystroke_style(project: &Arc<Project>, patch: KeystrokeStylePatch) -> Arc<Project> {
    if patch.is_empty() {
        return Arc::clone(project);
    }
    let mut style = project.keystroke_style.clone().unwrap_or_default();
    if let Some(value) = patch.enabled {
        style.enabled = value;
    }
    if let Some(value) = patch.position {
        style.position = value;
    }
    if let Some(value) = patch.size {
        style.size = value;
    }
    if let Some(value) = patch.opacity {
        style.opacity = value;
    }
    if let Some(value) = patch.margin {
        style.margin = Some(clamp(finite(value, 0.0), 0.0, MAX_EDGE_MARGIN));
    }
    if project.keystroke_style.as_ref() == Some(&style) {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.keystroke_style = Some(style);
    finish(next)
}

/// Replaces the whole caption track, sorted by start time.
#[must_use]
pub fn set_project_captions(project: &Arc<Project>, mut captions: Vec<Caption>) -> Arc<Project> {
    captions.sort_by(|a, b| a.start.total_cmp(&b.start));
    if project.captions == captions {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.captions = captions;
    finish(next)
}

/// Patches one caption in place, preserving word timings supplied by the editor.
#[must_use]
pub fn update_caption(
    project: &Arc<Project>,
    caption_id: &crate::CaptionId,
    patch: CaptionPatch,
) -> Arc<Project> {
    if patch.is_empty() {
        return Arc::clone(project);
    }
    let Some(index) = project
        .captions
        .iter()
        .position(|caption| &caption.id == caption_id)
    else {
        return Arc::clone(project);
    };
    let mut next_caption = project.captions[index].clone();
    if let Some(value) = patch.start {
        next_caption.start = value;
    }
    if let Some(value) = patch.end {
        next_caption.end = value;
    }
    if let Some(value) = patch.text {
        next_caption.text = value;
    }
    if let Some(value) = patch.words {
        next_caption.words = value;
    }
    if let Some(value) = patch.style {
        next_caption.style = value;
    }
    if next_caption == project.captions[index] {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.captions[index] = next_caption;
    finish(next)
}

/// Moves **every** caption to a global 9-point anchor and clears all per-caption
/// placement overrides, so a caption dragged individually on the preview obeys the
/// global pick again. Other style fields (font, size, highlight) are preserved;
/// captions without a style gain one carrying only the new position over the defaults.
///
/// The project-wide default style ([`Project::caption_style`]) is updated to
/// the same anchor too — created from the first caption's resulting style
/// when none exists yet — so captions added later land at the global anchor
/// instead of silently falling back to the hard-coded default position.
///
/// Returns the project unchanged when every caption already sits at `position` with
/// no placement override and the project default already carries it.
#[must_use]
pub fn set_all_caption_positions(
    project: &Arc<Project>,
    position: CaptionPosition,
) -> Arc<Project> {
    let mut next_captions: Vec<Caption> = Vec::with_capacity(project.captions.len());
    let mut changed = false;
    for caption in &project.captions {
        let mut style = caption.style.clone().unwrap_or_default();
        style.position = position;
        let mut next = caption.clone();
        next.style = Some(style);
        next = next.with_placement(None);
        changed |= next != *caption;
        next_captions.push(next);
    }
    // The project default follows the global pick. Without one yet, seed it
    // from the first caption's resulting style (or the plain defaults when
    // the project has no captions at all) so future captions inherit it.
    let next_default = match project.caption_style() {
        Some(mut default) => {
            default.position = position;
            default
        }
        None => next_captions
            .first()
            .and_then(|caption| caption.style.clone())
            .map_or_else(
                || CaptionStyle {
                    position,
                    ..CaptionStyle::default()
                },
                |mut style| {
                    style.position = position;
                    style
                },
            ),
    };
    if project.caption_style().as_ref() != Some(&next_default) {
        changed = true;
    }
    if !changed {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.captions = next_captions;
    next.set_caption_style(Some(next_default));
    finish(next)
}

/// Applies one caption style to **every** caption and stores it as the
/// project-wide default, as a single edit.
///
/// This is the global counterpart to [`update_caption`]: the general
/// Captions card (font, size, highlight-word, space-from-border) edits
/// through here so no caption keeps a stale `style: Some(..)` override and
/// captions added later inherit the picked look via
/// [`Project::caption_style`]. Each caption keeps its own anchor position —
/// placement is owned by [`set_all_caption_positions`], so a typography
/// drag never moves a caption that was deliberately placed elsewhere —
/// while every other field (including `margin`) becomes `style`.
///
/// Returns the project unchanged when every caption already carries the
/// resulting style and the project default already equals `style`.
#[must_use]
pub fn set_all_caption_style(project: &Arc<Project>, style: CaptionStyle) -> Arc<Project> {
    let mut next_captions: Vec<Caption> = Vec::with_capacity(project.captions.len());
    let mut changed = project.caption_style().as_ref() != Some(&style);
    for caption in &project.captions {
        let mut next_style = style.clone();
        next_style.position = caption
            .style
            .as_ref()
            .map_or(CaptionPosition::Bottom, |own| own.position);
        let mut next = caption.clone();
        next.style = Some(next_style);
        changed |= next != *caption;
        next_captions.push(next);
    }
    if !changed {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.captions = next_captions;
    next.set_caption_style(Some(style));
    finish(next)
}

/// Alias for [`set_all_caption_style`] (pluralised like
/// [`set_all_caption_positions`]).
#[must_use]
pub fn set_all_caption_styles(project: &Arc<Project>, style: CaptionStyle) -> Arc<Project> {
    set_all_caption_style(project, style)
}

/// Applies one [`CaptionPreset`] look to **every** caption and stores it as
/// the project-wide default, as a single edit.
///
/// Each caption keeps its own anchor position and space-from-border (a
/// preset is a look, not a placement); the project default keeps its own
/// position/margin likewise, seeded from the first caption — or `Bottom` —
/// when no default exists yet. Per-caption drag placements are untouched:
/// only a global anchor pick clears those.
#[must_use]
pub fn apply_caption_preset_to_all(project: &Arc<Project>, preset: &CaptionPreset) -> Arc<Project> {
    let mut next_captions: Vec<Caption> = Vec::with_capacity(project.captions.len());
    let mut changed = false;
    for caption in &project.captions {
        let own = caption.style.clone().unwrap_or_default();
        let mut next_style = preset.style(own.position);
        next_style.margin = own.margin;
        let mut next = caption.clone();
        next.style = Some(next_style);
        changed |= next != *caption;
        next_captions.push(next);
    }
    let current_default = project.caption_style();
    let mut next_default = match &current_default {
        Some(default) => preset.style(default.position),
        None => preset.style(
            next_captions
                .first()
                .and_then(|caption| caption.style.as_ref())
                .map_or(CaptionPosition::Bottom, |style| style.position),
        ),
    };
    next_default.margin = current_default.as_ref().and_then(|default| default.margin);
    if current_default.as_ref() != Some(&next_default) {
        changed = true;
    }
    if !changed {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.captions = next_captions;
    next.set_caption_style(Some(next_default));
    finish(next)
}

/// Alias for [`apply_caption_preset_to_all`].
#[must_use]
pub fn set_all_caption_preset(project: &Arc<Project>, preset: &CaptionPreset) -> Arc<Project> {
    apply_caption_preset_to_all(project, preset)
}

/// Sets (or clears, with `None`) one caption's preview-drag placement override.
/// Every other caption keeps its own placement untouched.
#[must_use]
pub fn set_caption_placement(
    project: &Arc<Project>,
    caption_id: &crate::CaptionId,
    placement: Option<TextPlacement>,
) -> Arc<Project> {
    let Some(index) = project
        .captions
        .iter()
        .position(|caption| &caption.id == caption_id)
    else {
        return Arc::clone(project);
    };
    if project.captions[index].placement() == placement {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    let updated = next.captions[index].clone().with_placement(placement);
    next.captions[index] = updated;
    finish(next)
}

/// Moves **every** keystroke chip to a global 9-point anchor (via the overlay style)
/// and clears all per-chip placement overrides, so a chip dragged individually on the
/// preview obeys the global pick again.
///
/// Returns the project unchanged when the style already sits at `position` and no
/// chip carries a placement override.
#[must_use]
pub fn set_all_keystroke_positions(
    project: &Arc<Project>,
    position: KeystrokePosition,
) -> Arc<Project> {
    let chips = project.keystrokes.as_deref().unwrap_or_default();
    let mut changed = false;
    let mut next_chips: Vec<KeystrokeChip> = Vec::with_capacity(chips.len());
    for chip in chips {
        let next = chip.clone().with_placement(None);
        changed |= next != *chip;
        next_chips.push(next);
    }
    let mut style = project.keystroke_style.clone().unwrap_or_default();
    if style.position != position {
        style.position = position;
        changed = true;
    }
    if !changed {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    next.keystroke_style = Some(style);
    if project.keystrokes.is_some() {
        next.keystrokes = Some(next_chips);
    }
    finish(next)
}

/// Sets (or clears, with `None`) one keystroke chip's preview-drag placement
/// override. Every other chip keeps its own placement untouched.
#[must_use]
pub fn set_keystroke_placement(
    project: &Arc<Project>,
    chip_id: &crate::KeystrokeId,
    placement: Option<TextPlacement>,
) -> Arc<Project> {
    let Some(chips) = project.keystrokes.as_deref() else {
        return Arc::clone(project);
    };
    let Some(index) = chips.iter().position(|chip| &chip.id == chip_id) else {
        return Arc::clone(project);
    };
    if chips[index].placement() == placement {
        return Arc::clone(project);
    }
    let mut next = (**project).clone();
    if let Some(next_chips) = next.keystrokes.as_mut() {
        let updated = next_chips[index].clone().with_placement(placement);
        next_chips[index] = updated;
    }
    finish(next)
}

fn finish(mut project: Project) -> Arc<Project> {
    project.updated_at = time::now_iso8601();
    Arc::new(project)
}

fn with_track<F>(project: &Arc<Project>, track_id: &TrackId, update: F) -> Arc<Project>
where
    F: FnOnce(&Track) -> Option<Track>,
{
    let Some(index) = project
        .tracks
        .iter()
        .position(|track| &track.id == track_id)
    else {
        return Arc::clone(project);
    };
    let Some(track) = update(&project.tracks[index]) else {
        return Arc::clone(project);
    };
    let mut next = (**project).clone();
    next.tracks[index] = track;
    finish(next)
}

fn map_clip<F>(project: &Arc<Project>, clip_id: &ClipId, update: F) -> Arc<Project>
where
    F: FnOnce(&Clip) -> Option<Clip>,
{
    for (track_index, track) in project.tracks.iter().enumerate() {
        let Some(clip_index) = track.clips.iter().position(|clip| &clip.id == clip_id) else {
            continue;
        };
        let Some(clip) = update(&track.clips[clip_index]) else {
            return Arc::clone(project);
        };
        let mut next_track = track.clone();
        next_track.clips[clip_index] = clip;
        reconcile_crossfades(&mut next_track.clips);
        sort_clips(&mut next_track.clips);
        let mut next = (**project).clone();
        next.tracks[track_index] = next_track;
        return finish(next);
    }
    Arc::clone(project)
}

fn sort_clips(clips: &mut [Clip]) {
    clips.sort_by(|a, b| a.start.total_cmp(&b.start));
}

fn reconcile_crossfades(clips: &mut [Clip]) {
    for index in 0..clips.len() {
        let Some(crossfade) = clips[index].crossfade else {
            continue;
        };
        if crossfade == 0.0 || crossfade.is_nan() {
            continue;
        }
        let keep = if index > 0 {
            let previous = &clips[index - 1];
            let gap = clips[index].start - (previous.start + previous.duration);
            (gap + crossfade).abs() <= EPSILON
        } else {
            false
        };
        if !keep {
            clips[index].crossfade = None;
        }
    }
}

fn clamp_fades(clip: Clip) -> Clip {
    let max = clip.duration.max(0.0);
    let mut clip = clip;
    clip.fade_in = clamp(clip.fade_in, 0.0, max);
    clip.fade_out = clamp(clip.fade_out, 0.0, max);
    clip.video_fade_in = clamp(clip.video_fade_in, 0.0, max);
    clip.video_fade_out = clamp(clip.video_fade_out, 0.0, max);
    clip
}

fn slice_keyframes(keyframes: &ClipKeyframes, start: f64, end: f64) -> ClipKeyframes {
    let slice = |frames: &Option<Vec<Keyframe>>| -> Option<Vec<Keyframe>> {
        let kept: Vec<Keyframe> = frames
            .as_ref()?
            .iter()
            .filter(|frame| frame.time >= start - EPSILON && frame.time <= end + EPSILON)
            .cloned()
            .collect();
        if kept.is_empty() { None } else { Some(kept) }
    };
    ClipKeyframes {
        scale: slice(&keyframes.scale),
        x: slice(&keyframes.x),
        y: slice(&keyframes.y),
    }
}

fn transform_epsilon_eq(a: &Transform, b: &Transform) -> bool {
    (a.x - b.x).abs() < EPSILON
        && (a.y - b.y).abs() < EPSILON
        && (a.width - b.width).abs() < EPSILON
        && (a.height - b.height).abs() < EPSILON
        && (a.scale - b.scale).abs() < EPSILON
        && (a.rotation - b.rotation).abs() < EPSILON
        && (a.opacity - b.opacity).abs() < EPSILON
        && (a.radius - b.radius).abs() < EPSILON
}

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.max(min).min(max)
}

fn finite(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

/// Compares clip starts without `partial_cmp` panics on NaN; used by tests.
#[cfg(test)]
fn starts_in_order(clips: &[Clip]) -> bool {
    clips
        .windows(2)
        .all(|pair| pair[0].start.total_cmp(&pair[1].start) != std::cmp::Ordering::Greater)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClipKind;
    use crate::demo::create_demo_project;

    fn demo() -> Arc<Project> {
        Arc::new(create_demo_project())
    }

    #[test]
    fn successful_edit_changes_arc_and_updates_timestamp() {
        let project = demo();
        let next = set_clip_volume(&project, &ClipId::from("clip-mic"), 0.5);
        assert!(!Arc::ptr_eq(&project, &next));
        assert_eq!(
            next.find_clip(&ClipId::from("clip-mic"))
                .map(|clip| clip.volume),
            Some(0.5)
        );
    }

    #[test]
    fn no_op_returns_the_same_arc() {
        let project = demo();
        assert!(Arc::ptr_eq(
            &project,
            &set_clip_volume(&project, &ClipId::from("clip-mic"), 1.0)
        ));
        assert!(Arc::ptr_eq(
            &project,
            &split_clip(&project, &ClipId::from("clip-screen"), 0.01)
        ));
        assert!(Arc::ptr_eq(
            &project,
            &trim_clip(
                &project,
                &ClipId::from("clip-screen"),
                TrimEdge::End,
                27.00001
            )
        ));
        assert!(Arc::ptr_eq(
            &project,
            &move_clip(
                &project,
                &ClipId::from("clip-screen"),
                &TrackId::from("track-screen"),
                0.0
            )
        ));
        assert!(Arc::ptr_eq(
            &project,
            &remove_clip(&project, &ClipId::from("missing"))
        ));
    }

    #[test]
    fn split_keeps_source_continuity_and_sorts() {
        let project = demo();
        let next = split_clip(&project, &ClipId::from("clip-screen"), 10.0);
        let track = next
            .tracks
            .iter()
            .find(|track| track.id.as_str() == "track-screen")
            .expect("track");
        assert_eq!(track.clips.len(), 2);
        assert!(starts_in_order(&track.clips));
        assert_eq!(track.clips[0].duration, 10.0);
        assert_eq!(track.clips[0].source_in, 0.0);
        assert_eq!(track.clips[1].start, 10.0);
        assert_eq!(track.clips[1].source_in, 10.0);
        assert_eq!(track.clips[1].duration, 17.0);
        assert_eq!(track.clips[0].fade_out, 0.0);
        assert_eq!(track.clips[1].fade_in, 0.0);
    }

    #[test]
    fn trim_start_moves_source_in() {
        let project = demo();
        let next = trim_clip(&project, &ClipId::from("clip-screen"), TrimEdge::Start, 5.0);
        let clip = next.find_clip(&ClipId::from("clip-screen")).expect("clip");
        assert_eq!(clip.start, 5.0);
        assert_eq!(clip.duration, 22.0);
        assert_eq!(clip.source_in, 5.0);
    }

    #[test]
    fn transforms_are_clamped() {
        let project = demo();
        let next = set_clip_transform(
            &project,
            &ClipId::from("clip-screen"),
            TransformPatch {
                opacity: Some(2.0),
                scale: Some(0.0),
                width: Some(0.0),
                ..TransformPatch::default()
            },
        );
        let transform = next
            .find_clip(&ClipId::from("clip-screen"))
            .expect("clip")
            .transform;
        assert_eq!(transform.opacity, 1.0);
        assert_eq!(transform.scale, 0.01);
        assert_eq!(transform.width, 1.0);
    }

    #[test]
    fn ripple_delete_closes_the_gap() {
        let project = Arc::new(crate::factory::create_empty_project_at(
            "P",
            "2026-01-01T00:00:00.000Z",
        ));
        let mut first = blank_clip("a", 0.0, 10.0);
        first.kind = ClipKind::Screen;
        let mut second = blank_clip("b", 10.0, 10.0);
        second.kind = ClipKind::Screen;
        let track_id = project.tracks[0].id.clone();
        let project = add_clip(&project, &track_id, first);
        let project = add_clip(&project, &track_id, second);
        let next = ripple_delete(&project, &ClipId::from("a"));
        let clip = next.find_clip(&ClipId::from("b")).expect("b");
        assert_eq!(clip.start, 0.0);
    }

    #[test]
    fn crossfade_moves_the_incoming_clip() {
        let project = Arc::new(crate::factory::create_empty_project_at(
            "P",
            "2026-01-01T00:00:00.000Z",
        ));
        let mut first = blank_clip("a", 0.0, 10.0);
        first.kind = ClipKind::Screen;
        let mut second = blank_clip("b", 10.0, 10.0);
        second.kind = ClipKind::Screen;
        let track_id = project.tracks[0].id.clone();
        let project = add_clip(&project, &track_id, first);
        let project = add_clip(&project, &track_id, second);
        let next = add_crossfade(
            &project,
            &track_id,
            &ClipId::from("a"),
            &ClipId::from("b"),
            0.5,
        );
        let clip = next.find_clip(&ClipId::from("b")).expect("b");
        assert_eq!(clip.start, 9.5);
        assert_eq!(clip.crossfade, Some(0.5));
        let restored = remove_crossfade(&next, &ClipId::from("b"));
        let clip = restored.find_clip(&ClipId::from("b")).expect("b");
        assert_eq!(clip.start, 10.0);
        assert_eq!(clip.crossfade, None);
    }

    #[test]
    fn add_track_places_video_on_top_and_audio_at_the_bottom() {
        let project = demo();
        let video = add_track(&project, TrackKind::Video, None);
        assert_eq!(video.tracks[0].kind, TrackKind::Video);
        assert_eq!(video.tracks[0].name, "Video 3");
        let audio = add_track(&project, TrackKind::Audio, None);
        assert_eq!(
            audio
                .tracks
                .last()
                .map(|track| (track.kind, track.name.as_str())),
            Some((TrackKind::Audio, "Audio 3"))
        );
    }

    fn caption_with(id: &str, start: f64) -> Caption {
        Caption {
            id: crate::CaptionId::from(id),
            start,
            end: start + 1.0,
            text: id.to_owned(),
            words: Vec::new(),
            style: None,
            extra: crate::Extra::new(),
        }
    }

    fn chip_with(id: &str, start: f64) -> KeystrokeChip {
        KeystrokeChip {
            id: crate::KeystrokeId::from(id),
            start,
            end: start + 0.5,
            text: "Enter".to_owned(),
            kind: crate::KeystrokeKind::Key,
            keys: vec!["Enter".to_owned()],
            modifiers: Default::default(),
            key_count: 1,
            extra: crate::Extra::new(),
        }
    }

    #[test]
    fn global_caption_anchor_moves_all_and_clears_overrides() {
        let placement = TextPlacement {
            x: 0.2,
            y: 0.3,
            scale: 1.5,
        };
        let mut project = create_demo_project();
        let mut first = caption_with("cap-a", 0.0).with_placement(Some(placement));
        first.style = Some(CaptionStyle {
            position: CaptionPosition::TopLeft,
            size: 33.0,
            ..CaptionStyle::default()
        });
        project.captions = vec![first, caption_with("cap-b", 2.0)];
        let project = Arc::new(project);

        let next = set_all_caption_positions(&project, CaptionPosition::BottomRight);
        assert!(
            !Arc::ptr_eq(&project, &next),
            "the global pick is a real edit"
        );
        for caption in &next.captions {
            let style = caption.style.as_ref().expect("style written");
            assert_eq!(style.position, CaptionPosition::BottomRight);
            assert_eq!(caption.placement(), None, "per-item override cleared");
        }
        assert_eq!(
            next.captions[0].style.as_ref().map(|style| style.size),
            Some(33.0),
            "unrelated style fields survive the global pick"
        );
        // Picking the same anchor again is a no-op (same Arc).
        assert!(Arc::ptr_eq(
            &next,
            &set_all_caption_positions(&next, CaptionPosition::BottomRight)
        ));
    }

    #[test]
    fn global_caption_style_updates_every_caption_and_the_project_default() {
        let mut project = create_demo_project();
        let mut first = caption_with("cap-a", 0.0);
        first.style = Some(CaptionStyle {
            position: CaptionPosition::TopLeft,
            size: 30.0,
            ..CaptionStyle::default()
        });
        let mut second = caption_with("cap-b", 2.0);
        second.style = Some(CaptionStyle {
            position: CaptionPosition::BottomRight,
            size: 90.0,
            ..CaptionStyle::default()
        });
        // A third caption with no style at all must not be left behind.
        project.captions = vec![first, second, caption_with("cap-c", 4.0)];
        let project = Arc::new(project);

        let global = CaptionStyle {
            font: crate::CaptionFont::Mono,
            size: 52.0,
            margin: Some(120.0),
            ..CaptionStyle::default()
        };
        let next = set_all_caption_style(&project, global.clone());
        assert!(
            !Arc::ptr_eq(&project, &next),
            "the global edit is a real edit"
        );
        assert_eq!(
            next.caption_style(),
            Some(global.clone()),
            "the project default follows the global pick"
        );
        for caption in &next.captions {
            let style = caption.style.as_ref().expect("every caption styled");
            assert_eq!(style.font, crate::CaptionFont::Mono);
            assert_eq!(style.size, 52.0);
            assert_eq!(style.margin, Some(120.0));
        }
        // Placement is preserved per caption: a typography drag never moves one.
        assert_eq!(
            next.captions[0].style.as_ref().map(|s| s.position),
            Some(CaptionPosition::TopLeft)
        );
        assert_eq!(
            next.captions[1].style.as_ref().map(|s| s.position),
            Some(CaptionPosition::BottomRight)
        );
        assert_eq!(
            next.captions[2].style.as_ref().map(|s| s.position),
            Some(CaptionPosition::Bottom),
            "an unstyled caption keeps its effective (default) anchor"
        );
        // Re-applying the same global style is a no-op (same Arc).
        assert!(Arc::ptr_eq(&next, &set_all_caption_style(&next, global)));
    }

    #[test]
    fn global_caption_preset_applies_to_all_preserving_placement() {
        let mut project = create_demo_project();
        let mut first = caption_with("cap-a", 0.0);
        first.style = Some(CaptionStyle {
            position: CaptionPosition::Top,
            margin: Some(99.0),
            ..CaptionStyle::default()
        });
        project.captions = vec![first, caption_with("cap-b", 2.0)];
        let project = Arc::new(project);
        let preset = crate::caption_preset("saas-card").expect("preset ships");

        let next = apply_caption_preset_to_all(&project, preset);
        assert!(!Arc::ptr_eq(&project, &next));
        for caption in &next.captions {
            let style = caption.style.as_ref().expect("styled");
            assert_eq!(style.background_color.as_deref(), Some("#0f172a"));
            assert_eq!(style.highlight_color.as_deref(), Some("#38bdf8"));
        }
        assert_eq!(
            next.captions[0].style.as_ref().map(|s| s.position),
            Some(CaptionPosition::Top),
            "the preset never moves a caption"
        );
        assert_eq!(
            next.captions[0].style.as_ref().and_then(|s| s.margin),
            Some(99.0),
            "space-from-border survives a look change"
        );
        let default = next.caption_style().expect("project default stored");
        assert_eq!(default.background_color.as_deref(), Some("#0f172a"));
        assert!(Arc::ptr_eq(
            &next,
            &apply_caption_preset_to_all(&next, preset)
        ));
    }

    #[test]
    fn global_caption_anchor_seeds_the_project_default() {
        let mut project = create_demo_project();
        project.captions = vec![caption_with("cap-a", 0.0)];
        let project = Arc::new(project);
        assert_eq!(project.caption_style(), None);
        let next = set_all_caption_positions(&project, CaptionPosition::TopRight);
        let default = next.caption_style().expect("default seeded");
        assert_eq!(default.position, CaptionPosition::TopRight);
        assert!(Arc::ptr_eq(
            &next,
            &set_all_caption_positions(&next, CaptionPosition::TopRight)
        ));
    }

    #[test]
    fn keystroke_margin_patch_clamps_and_applies() {
        let project = Arc::new(create_demo_project());
        let next = update_keystroke_style(
            &project,
            KeystrokeStylePatch {
                margin: Some(150.0),
                ..KeystrokeStylePatch::default()
            },
        );
        assert_eq!(
            next.keystroke_style.as_ref().and_then(|s| s.margin),
            Some(150.0)
        );
        let clamped = update_keystroke_style(
            &next,
            KeystrokeStylePatch {
                margin: Some(500.0),
                ..KeystrokeStylePatch::default()
            },
        );
        assert_eq!(
            clamped.keystroke_style.as_ref().and_then(|s| s.margin),
            Some(200.0),
            "authored margins clamp to the 0..=200 range"
        );
        assert!(Arc::ptr_eq(
            &clamped,
            &update_keystroke_style(
                &clamped,
                KeystrokeStylePatch {
                    margin: Some(200.0),
                    ..KeystrokeStylePatch::default()
                }
            )
        ));
    }

    #[test]
    fn dragging_one_caption_overrides_only_that_caption() {
        let mut project = create_demo_project();
        project.captions = vec![caption_with("cap-a", 0.0), caption_with("cap-b", 2.0)];
        let project = Arc::new(project);
        let placement = TextPlacement {
            x: 0.75,
            y: 0.25,
            scale: 2.0,
        };
        let next =
            set_caption_placement(&project, &crate::CaptionId::from("cap-a"), Some(placement));
        assert_eq!(next.captions[0].placement(), Some(placement));
        assert_eq!(
            next.captions[1].placement(),
            None,
            "the other caption is untouched"
        );
        assert!(Arc::ptr_eq(
            &next,
            &set_caption_placement(&next, &crate::CaptionId::from("cap-a"), Some(placement))
        ));
        let cleared = set_caption_placement(&next, &crate::CaptionId::from("cap-a"), None);
        assert_eq!(cleared.captions[0].placement(), None);
    }

    #[test]
    fn global_keystroke_anchor_moves_all_and_clears_overrides() {
        let placement = TextPlacement {
            x: 0.1,
            y: 0.9,
            scale: 1.25,
        };
        let mut project = create_demo_project();
        project.keystrokes = Some(vec![
            chip_with("key-a", 0.0).with_placement(Some(placement)),
            chip_with("key-b", 1.0),
        ]);
        project.keystroke_style = None;
        let project = Arc::new(project);

        let next = set_all_keystroke_positions(&project, KeystrokePosition::MiddleCenter);
        assert!(!Arc::ptr_eq(&project, &next));
        assert_eq!(
            next.keystroke_style.as_ref().map(|style| style.position),
            Some(KeystrokePosition::MiddleCenter)
        );
        for chip in next.keystrokes.as_deref().unwrap_or_default() {
            assert_eq!(chip.placement(), None, "per-chip override cleared");
        }
        assert!(Arc::ptr_eq(
            &next,
            &set_all_keystroke_positions(&next, KeystrokePosition::MiddleCenter)
        ));
    }

    #[test]
    fn dragging_one_keystroke_overrides_only_that_chip() {
        let mut project = create_demo_project();
        project.keystrokes = Some(vec![chip_with("key-a", 0.0), chip_with("key-b", 1.0)]);
        let project = Arc::new(project);
        let placement = TextPlacement {
            x: 0.5,
            y: 0.5,
            scale: 1.0,
        };
        let next = set_keystroke_placement(
            &project,
            &crate::KeystrokeId::from("key-b"),
            Some(placement),
        );
        let chips = next.keystrokes.as_deref().unwrap_or_default();
        assert_eq!(chips[0].placement(), None);
        assert_eq!(chips[1].placement(), Some(placement));
    }

    #[test]
    fn placement_round_trips_through_extra() {
        let caption = caption_with("cap-a", 0.0).with_placement(Some(TextPlacement {
            x: 0.25,
            y: 0.75,
            scale: 1.5,
        }));
        let json = serde_json::to_value(&caption).expect("serializes");
        assert_eq!(
            json.get("placementX").and_then(serde_json::Value::as_f64),
            Some(0.25)
        );
        let back: Caption = serde_json::from_value(json).expect("deserializes");
        assert_eq!(back.placement(), caption.placement());
    }

    fn camera_focus_with(id: &str, start: f64, end: f64) -> CameraFocusSegment {
        CameraFocusSegment {
            id: CameraFocusId::from(id),
            start,
            end,
            transition_in: 0.45,
            transition_out: 0.45,
            extra: crate::Extra::new(),
        }
    }

    #[test]
    fn camera_focus_add_edit_remove_are_real_edits_and_no_ops_keep_the_arc() {
        let project = demo();
        let added = add_camera_focus(&project, camera_focus_with("cf-1", 4.0, 7.0));
        assert!(!Arc::ptr_eq(&project, &added));
        assert_eq!(added.camera_focus.len(), 1);
        assert_eq!(added.camera_focus[0].start, 4.0);

        // Duplicate ids and non-finite timing are no-ops.
        assert!(Arc::ptr_eq(
            &added,
            &add_camera_focus(&added, camera_focus_with("cf-1", 9.0, 11.0))
        ));
        let mut wild = camera_focus_with("cf-wild", f64::NAN, 3.0);
        wild.end = 3.0;
        assert!(Arc::ptr_eq(&added, &add_camera_focus(&added, wild)));

        // Adding an earlier segment keeps the lane sorted by start.
        let sorted = add_camera_focus(&added, camera_focus_with("cf-0", 1.0, 2.0));
        assert_eq!(sorted.camera_focus[0].id.as_str(), "cf-0");

        // Edit moves the window and retimes the ramps; an empty or identical
        // patch and a missing id are no-ops.
        let id = CameraFocusId::from("cf-1");
        let edited = edit_camera_focus(
            &sorted,
            &id,
            CameraFocusPatch {
                start: Some(5.0),
                end: Some(9.0),
                transition_in: Some(0.8),
                transition_out: Some(-1.0),
            },
        );
        let segment = edited
            .camera_focus
            .iter()
            .find(|segment| segment.id == id)
            .expect("segment");
        assert_eq!((segment.start, segment.end), (5.0, 9.0));
        assert_eq!(segment.transition_in, 0.8);
        assert_eq!(segment.transition_out, 0.0, "negative ramps clamp to zero");
        assert!(Arc::ptr_eq(
            &edited,
            &edit_camera_focus(&edited, &id, CameraFocusPatch::default())
        ));
        assert!(Arc::ptr_eq(
            &edited,
            &edit_camera_focus(
                &edited,
                &id,
                CameraFocusPatch {
                    start: Some(5.0),
                    ..CameraFocusPatch::default()
                }
            )
        ));
        assert!(Arc::ptr_eq(
            &edited,
            &edit_camera_focus(
                &edited,
                &CameraFocusId::from("missing"),
                CameraFocusPatch {
                    start: Some(0.0),
                    ..CameraFocusPatch::default()
                }
            )
        ));

        // Removal drops exactly the targeted segment; removing it again is a no-op.
        let removed = remove_camera_focus(&edited, &id);
        assert_eq!(removed.camera_focus.len(), 1);
        assert_eq!(removed.camera_focus[0].id.as_str(), "cf-0");
        assert!(Arc::ptr_eq(
            &removed,
            &remove_camera_focus(&removed, &CameraFocusId::from("cf-1"))
        ));
    }

    fn blank_clip(id: &str, start: f64, duration: f64) -> Clip {
        Clip {
            id: ClipId::from(id),
            name: id.to_owned(),
            kind: ClipKind::Video,
            start,
            duration,
            source_in: 0.0,
            media_id: None,
            transform: Transform::default(),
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
            extra: crate::Extra::new(),
        }
    }
}
