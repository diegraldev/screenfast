//! Turn media-bin assets into timed clips on the right tracks.
//!
//! Pure and framework-free: the shell computes the next project here and commits it once, so an
//! import (or a whole recording take) is a single undo entry.

use ezdit_core::{AssetId, ClipId, MIN_DURATION, TrackId};
use ezdit_model::{
    Clip, ClipEffects, ClipKeyframes, ClipKind, MediaKind, Project, Track, TrackKind, Transform,
};
use serde::{Deserialize, Serialize};

use crate::ops::{EPSILON, add_clip, add_track, track_kind_for_clip};
use crate::util::{js_round, new_uuid};

/// Default still-image clip length.
pub const IMAGE_CLIP_DURATION: f64 = 5.0;
/// Default audio clip length.
pub const AUDIO_CLIP_DURATION: f64 = 10.0;
/// Default video clip length.
pub const VIDEO_CLIP_DURATION: f64 = 10.0;
/// Tier 1 — voice / mic volume (100%): webcam clips carry the microphone at
/// full level, as do standalone mic recordings and voiceover clips.
pub const VOICE_VOLUME: f64 = 1.0;
/// Tier 2 — system audio & SFX volume (60%): screen clips carry system
/// audio underneath the voice, as do standalone system-audio recordings
/// and generated click/typing SFX clips.
pub const SYSTEM_AUDIO_VOLUME: f64 = 0.60;
/// Tier 3 — user-imported audio / music volume (22%): a standalone audio
/// file the user dropped onto a track sits quietly under everything else
/// until they raise it with the volume slider.
pub const IMPORTED_AUDIO_VOLUME: f64 = 0.22;
/// Inset left around a freshly placed clip, as a fraction of each canvas axis.
/// 2.5% per side (48 px on a 1920-wide canvas) keeps a tasteful frame without
/// shrinking recordings behind a wide band of background.
const PADDING_FRACTION: f64 = 0.025;
const WEBCAM_WIDTH_FRACTION: f64 = 0.2;
const WEBCAM_MARGIN_FRACTION: f64 = 0.025;

/// A media-bin asset considered for placement.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementAsset {
    pub id: AssetId,
    pub name: String,
    pub kind: MediaKind,
    /// Recording sources override the bin kind (`screen`, `webcam`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_kind: Option<ClipKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Seconds to shift the clip past the placement time: a recorded source that delivered its
    /// first frame late (webcam warm-up) starts this far into the take, which keeps it in sync
    /// with the sources that started on time.
    #[serde(default, skip_serializing_if = "is_zero_offset")]
    pub start_offset: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Starting clip volume when the source is not a plain import: a
    /// recording's mic/system lines and voiceover takes share the audio
    /// clip kind with imported music, so the caller that knows the source
    /// states the tier volume explicitly. `None` (a plain import) uses
    /// [`default_volume_for_clip_kind`]. The inspector volume slider stays
    /// editable either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
}

/// Placement options.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementOptions {
    /// Seconds on the timeline; negative values clamp to 0.
    pub at: f64,
    /// The document canvas, used for default transforms.
    pub canvas: ezdit_model::Canvas,
    /// Insert on this track when it is unlocked and has room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<TrackId>,
}

/// The placed clip and its track.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedClip {
    pub clip_id: ClipId,
    pub track_id: TrackId,
}

/// A placement result with the next document.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct PlacementResult {
    pub project: Project,
    pub clip_id: ClipId,
    pub track_id: TrackId,
}

/// A whole take placed in one commit.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct MultiPlacementResult {
    pub project: Project,
    pub clips: Vec<PlacedClip>,
}

fn is_zero_offset(value: &f64) -> bool {
    *value == 0.0
}

/// Resolves the clip kind for an asset.
#[must_use]
pub fn clip_kind_for_asset(asset: &PlacementAsset) -> ClipKind {
    if let Some(kind) = asset.clip_kind {
        return kind;
    }
    match asset.kind {
        MediaKind::Image => ClipKind::Image,
        MediaKind::Audio => ClipKind::Audio,
        MediaKind::Video => ClipKind::Video,
    }
}

/// Starting volume for a freshly placed clip, by clip kind — the automatic
/// three-tier audio hierarchy, applied at placement so a take (or an
/// import) sounds balanced out of the box:
///
/// - [`ClipKind::Webcam`] (embedded mic) → tier 1, [`VOICE_VOLUME`].
/// - [`ClipKind::Screen`] (embedded system audio) → tier 2,
///   [`SYSTEM_AUDIO_VOLUME`].
/// - [`ClipKind::Audio`] (a standalone imported file) → tier 3,
///   [`IMPORTED_AUDIO_VOLUME`]; recording and voiceover callers pass their
///   tier explicitly through [`PlacementAsset::volume`] instead.
/// - everything else keeps full volume.
///
/// Only the starting point: the inspector volume slider can always move a
/// clip off its tier.
#[must_use]
pub fn default_volume_for_clip_kind(kind: ClipKind) -> f64 {
    match kind {
        ClipKind::Webcam => VOICE_VOLUME,
        ClipKind::Screen => SYSTEM_AUDIO_VOLUME,
        ClipKind::Audio => IMPORTED_AUDIO_VOLUME,
        ClipKind::Video | ClipKind::Image => VOICE_VOLUME,
    }
}

/// Resolves the clip duration, falling back to the per-kind defaults.
#[must_use]
pub fn duration_for_asset(asset: &PlacementAsset) -> f64 {
    if let Some(known) = asset.duration
        && known.is_finite()
        && known > 0.0
    {
        return known;
    }
    match asset.kind {
        MediaKind::Image => IMAGE_CLIP_DURATION,
        MediaKind::Audio => AUDIO_CLIP_DURATION,
        MediaKind::Video => VIDEO_CLIP_DURATION,
    }
}

fn round(value: f64) -> f64 {
    js_round(value * 1000.0) / 1000.0
}

/// Sensible first layout: video fills the padded canvas, webcam is a bubble, audio has no box.
#[must_use]
pub fn default_transform(
    clip_kind: ClipKind,
    canvas: &ezdit_model::Canvas,
    source: Option<(u32, u32)>,
) -> Transform {
    if clip_kind == ClipKind::Audio {
        return Transform {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            radius: 0.0,
        };
    }

    let canvas_width = f64::from(canvas.width.max(1));
    let canvas_height = f64::from(canvas.height.max(1));
    let aspect = source
        .filter(|(width, height)| *width > 0 && *height > 0)
        .map_or(16.0 / 9.0, |(width, height)| {
            f64::from(width) / f64::from(height)
        });

    if clip_kind == ClipKind::Webcam {
        let width = js_round(canvas_width * WEBCAM_WIDTH_FRACTION);
        let height = (js_round(width / aspect)).max(1.0);
        let margin = js_round(canvas_width * WEBCAM_MARGIN_FRACTION);
        return Transform {
            x: (canvas_width - width - margin).max(0.0),
            y: (canvas_height - height - margin).max(0.0),
            width,
            height,
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            radius: 18.0,
        };
    }

    let pad_x = canvas_width * PADDING_FRACTION;
    let pad_y = canvas_height * PADDING_FRACTION;
    let box_width = canvas_width - pad_x * 2.0;
    let box_height = canvas_height - pad_y * 2.0;
    let mut width = box_width;
    let mut height = box_width / aspect;
    if height > box_height {
        height = box_height;
        width = box_height * aspect;
    }
    Transform {
        x: round((canvas_width - width) / 2.0),
        y: round((canvas_height - height) / 2.0),
        width: round(width),
        height: round(height),
        scale: 1.0,
        rotation: 0.0,
        opacity: 1.0,
        radius: 18.0,
    }
}

/// Builds a clip for an asset at `start`.
#[must_use]
pub fn create_clip_for_asset(
    asset: &PlacementAsset,
    options: &PlacementOptions,
    start: f64,
) -> Clip {
    let kind = clip_kind_for_asset(asset);
    let duration = MIN_DURATION.max(duration_for_asset(asset));
    let has_audio_fade = kind != ClipKind::Image;
    Clip {
        id: ClipId::from(new_uuid()),
        name: if asset.name.is_empty() {
            "Untitled".to_owned()
        } else {
            asset.name.clone()
        },
        kind,
        start: round(start).max(0.0),
        duration: round(duration),
        source_in: 0.0,
        media_id: Some(asset.id.clone()),
        transform: default_transform(kind, &options.canvas, asset.width.zip(asset.height)),
        keyframes: ClipKeyframes::default(),
        volume: asset
            .volume
            .filter(|volume| volume.is_finite())
            .unwrap_or_else(|| default_volume_for_clip_kind(kind)),
        fade_in: if has_audio_fade {
            (duration * 0.2).min(0.15)
        } else {
            0.0
        },
        fade_out: if has_audio_fade {
            (duration * 0.25).min(0.30)
        } else {
            0.0
        },
        video_fade_in: 0.0,
        video_fade_out: 0.0,
        crossfade: None,
        muted: false,
        effects: ClipEffects {
            cursor: kind == ClipKind::Screen,
            motion_blur: 0.0,
            ..ClipEffects::default()
        },
        shadow: None,
        crop: None,
        mask: None,
        frame: None,
        extra: Default::default(),
    }
}

/// Id of the clip that already references this media file, if it is still on the timeline.
#[must_use]
pub fn find_clip_id_for_media(project: &Project, media_id: &AssetId) -> Option<ClipId> {
    project.tracks.iter().find_map(|track| {
        track
            .clips
            .iter()
            .find(|clip| clip.media_id.as_ref() == Some(media_id))
            .map(|clip| clip.id.clone())
    })
}

/// Whether a track has room for a clip in `[start, start + duration)`.
#[must_use]
pub fn track_has_room(track: &Track, start: f64, duration: f64) -> bool {
    let end = start + duration;
    !track
        .clips
        .iter()
        .any(|clip| start < clip.start + clip.duration - EPSILON && clip.start < end - EPSILON)
}

fn has_clip_kind(track: &Track, kind: ClipKind) -> bool {
    track.clips.iter().any(|clip| clip.kind == kind)
}

/// Picks an unlocked track of the right kind with room at `start`.
#[must_use]
pub fn find_placement_track<'a>(
    project: &'a Project,
    kind: TrackKind,
    clip_kind: ClipKind,
    start: f64,
    duration: f64,
    preferred_track_id: Option<&TrackId>,
) -> Option<&'a Track> {
    let candidates: Vec<&Track> = project
        .tracks
        .iter()
        .filter(|track| {
            track.kind == kind && !track.locked && track_has_room(track, start, duration)
        })
        .collect();
    if let Some(preferred) = preferred_track_id
        && let Some(track) = candidates.iter().find(|track| &track.id == preferred)
    {
        return Some(track);
    }
    candidates
        .iter()
        .find(|track| has_clip_kind(track, clip_kind))
        .or_else(|| candidates.first())
        .copied()
}

/// Inserts one asset at `at`, creating a track when every existing one is busy.
#[must_use]
pub fn insert_media_asset(
    project: &Project,
    asset: &PlacementAsset,
    options: &PlacementOptions,
) -> Option<PlacementResult> {
    let clip_kind = clip_kind_for_asset(asset);
    let track_kind = track_kind_for_clip(clip_kind);
    let duration = MIN_DURATION.max(duration_for_asset(asset));
    let offset = if asset.start_offset.is_finite() {
        asset.start_offset.max(0.0)
    } else {
        0.0
    };
    let start = if options.at.is_finite() {
        options.at.max(0.0) + offset
    } else {
        offset
    };
    let clip = create_clip_for_asset(asset, options, start);

    let mut working = project.clone();
    let mut track = find_placement_track(
        &working,
        track_kind,
        clip_kind,
        start,
        duration,
        options.track_id.as_ref(),
    )
    .cloned();

    if track.is_none() {
        let before: Vec<TrackId> = working
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .collect();
        working = add_track(&working, track_kind, None);
        track = working
            .tracks
            .iter()
            .find(|candidate| !before.contains(&candidate.id))
            .cloned();
    }
    let track = track?;

    let clip_id = clip.id.clone();
    let with_clip = add_clip(&working, &track.id, clip);
    if with_clip == working {
        return None;
    }
    let placed_track = with_clip
        .tracks
        .iter()
        .find(|candidate| candidate.clips.iter().any(|item| item.id == clip_id))?;
    Some(PlacementResult {
        track_id: placed_track.id.clone(),
        clip_id,
        project: with_clip,
    })
}

/// Inserts several assets starting at the same time.
#[must_use]
pub fn insert_media_assets(
    project: &Project,
    assets: &[PlacementAsset],
    options: &PlacementOptions,
) -> MultiPlacementResult {
    let mut working = project.clone();
    let mut clips = Vec::new();
    for asset in assets {
        if let Some(placed) = insert_media_asset(&working, asset, options) {
            working = placed.project;
            clips.push(PlacedClip {
                clip_id: placed.clip_id,
                track_id: placed.track_id,
            });
        }
    }
    MultiPlacementResult {
        project: working,
        clips,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::ProjectId;

    #[test]
    fn a_new_video_clip_fills_the_canvas_with_a_tight_frame() {
        let transform = default_transform(
            ClipKind::Video,
            &ezdit_model::Canvas {
                width: 1920,
                height: 1080,
                fps: 60.0,
            },
            Some((1920, 1080)),
        );
        // 2.5% inset per side: 48 px horizontally, 27 px vertically.
        assert!((transform.x - 48.0).abs() < 1e-6, "x={}", transform.x);
        assert!((transform.y - 27.0).abs() < 1e-6, "y={}", transform.y);
        assert!(
            (transform.width - 1824.0).abs() < 1e-6,
            "w={}",
            transform.width
        );
        assert!(
            (transform.height - 1026.0).abs() < 1e-6,
            "h={}",
            transform.height
        );
    }

    #[test]
    fn fresh_clips_start_at_their_audio_tier_volume() {
        // Tier 1 voice/mic, tier 2 system audio, tier 3 imported music.
        assert!((default_volume_for_clip_kind(ClipKind::Webcam) - VOICE_VOLUME).abs() < 1e-12);
        assert!(
            (default_volume_for_clip_kind(ClipKind::Screen) - SYSTEM_AUDIO_VOLUME).abs() < 1e-12
        );
        assert!(
            (default_volume_for_clip_kind(ClipKind::Audio) - IMPORTED_AUDIO_VOLUME).abs() < 1e-12
        );
        assert!((VOICE_VOLUME - 1.0).abs() < 1e-12);
        assert!((SYSTEM_AUDIO_VOLUME - 0.60).abs() < 1e-12);
        assert!((IMPORTED_AUDIO_VOLUME - 0.22).abs() < 1e-12);

        let canvas = ezdit_model::Canvas::default();
        let make = |kind: MediaKind, clip_kind: Option<ClipKind>, volume: Option<f64>| {
            create_clip_for_asset(
                &PlacementAsset {
                    id: AssetId::from("asset"),
                    name: "asset".into(),
                    kind,
                    clip_kind,
                    duration: Some(4.0),
                    start_offset: 0.0,
                    width: None,
                    height: None,
                    volume,
                },
                &PlacementOptions {
                    at: 0.0,
                    canvas,
                    track_id: None,
                },
                0.0,
            )
            .volume
        };
        // A plain import: imported audio lands at tier 3, imported video at full volume.
        assert!((make(MediaKind::Audio, None, None) - 0.22).abs() < 1e-12);
        assert!((make(MediaKind::Video, None, None) - 1.0).abs() < 1e-12);
        // Recording sources carry their tier explicitly, overriding the kind default:
        // a standalone mic is tier 1 even though it places as an audio clip.
        assert!(
            (make(MediaKind::Audio, Some(ClipKind::Audio), Some(VOICE_VOLUME)) - 1.0).abs() < 1e-12
        );
        assert!(
            (make(
                MediaKind::Audio,
                Some(ClipKind::Audio),
                Some(SYSTEM_AUDIO_VOLUME)
            ) - 0.60)
                .abs()
                < 1e-12
        );
        assert!((make(MediaKind::Video, Some(ClipKind::Screen), None) - 0.60).abs() < 1e-12);
        assert!((make(MediaKind::Video, Some(ClipKind::Webcam), None) - 1.0).abs() < 1e-12);
        // A non-finite override never lands on the timeline.
        assert!((make(MediaKind::Audio, None, Some(f64::NAN)) - 0.22).abs() < 1e-12);
    }

    #[test]
    fn a_late_starting_source_is_placed_at_its_offset() {
        // A webcam whose first frame arrived a second after the take started must land one
        // second into the timeline, not on top of the screen/mic clips it would lip-sync
        // against if it were shifted early.
        let project = Project::blank(ProjectId::from("placement-offset"), "Placement offset");
        let asset = PlacementAsset {
            id: AssetId::from("take-webcam"),
            name: "take-webcam".into(),
            kind: MediaKind::Video,
            clip_kind: Some(ClipKind::Webcam),
            duration: Some(9.0),
            start_offset: 1.25,
            width: Some(1280),
            height: Some(720),
            volume: None,
        };
        let placed = insert_media_asset(
            &project,
            &asset,
            &PlacementOptions {
                at: 0.0,
                canvas: project.canvas,
                track_id: None,
            },
        )
        .expect("asset places");
        let clip = placed
            .project
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == placed.clip_id)
            .expect("placed clip exists");
        assert!(
            (clip.start - 1.25).abs() < 1e-9,
            "clip starts at {}",
            clip.start
        );
        assert!((clip.duration - 9.0).abs() < 1e-9);
    }
}
