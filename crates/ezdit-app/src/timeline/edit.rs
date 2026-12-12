//! Pure timeline edits that have no home in `ezdit-editor`: clip trimming, lane block moves and
//! deletions. Every function returns the input unchanged when nothing changes, so callers can
//! wrap them in one store transaction per gesture.

use ezdit_editor::keys_lane::{
    add_keystroke_block, create_keystroke_block, move_keystroke_block, remove_keystroke_block,
    trim_keystroke_block,
};
use ezdit_editor::{
    TimelineSelection, add_camera_focus, add_caption, add_zoom, create_caption, move_camera_focus,
    move_caption, move_zoom, remove_camera_focus, remove_caption, remove_clips, remove_zoom,
    split_clips_at_time, trim_camera_focus, trim_caption, trim_zoom,
};
use ezdit_model::{
    BlurBlock, BlurBlockId, CameraFocusId, CaptionId, ClipId, KeystrokeId, KeystrokeKind, Project,
    TrackId, ZoomId, now_iso8601,
};

use super::state::{Edge, SegmentRef};

/// Shortest clip the timeline allows.
const MIN_CLIP: f64 = 0.1;
/// Shortest blur block.
const MIN_BLUR: f64 = 0.1;

fn touch(project: &Project, tracks: Vec<ezdit_model::Track>) -> Project {
    Project {
        tracks,
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Trims one clip edge. The left edge also shifts `source_in` so the visible content stays
/// pinned to the timeline.
#[must_use]
pub fn trim_clip(project: &Project, clip_id: &ClipId, edge: Edge, time: f64) -> Project {
    let Some(track) = project.find_track_of_clip(clip_id) else {
        return project.clone();
    };
    if track.locked {
        return project.clone();
    }
    let Some(clip) = project.find_clip(clip_id) else {
        return project.clone();
    };
    let end = clip.start + clip.duration;
    let mut next = clip.clone();
    match edge {
        Edge::Start => {
            let start = time.clamp(0.0, end - MIN_CLIP);
            let delta = start - clip.start;
            if delta.abs() < 1e-9 {
                return project.clone();
            }
            next.start = start;
            next.duration = end - start;
            next.source_in = (clip.source_in + delta).max(0.0);
        }
        Edge::End => {
            let duration = (time - clip.start).max(MIN_CLIP);
            if (duration - clip.duration).abs() < 1e-9 {
                return project.clone();
            }
            next.duration = duration;
        }
    }
    next.crossfade = None;
    let tracks = project
        .tracks
        .iter()
        .map(|current| {
            if current.id != track.id {
                return current.clone();
            }
            let mut clips = current.clips.clone();
            if let Some(slot) = clips.iter_mut().find(|candidate| &candidate.id == clip_id) {
                *slot = next.clone();
            }
            ezdit_model::Track {
                clips,
                ..current.clone()
            }
        })
        .collect();
    touch(project, tracks)
}

/// The `(fade_in, fade_out)` pair a clip actually renders with: audio clips ramp their
/// gain, visual clips ramp against black.
#[must_use]
pub fn clip_fades(clip: &ezdit_model::Clip) -> (f64, f64) {
    if clip.kind == ezdit_model::ClipKind::Audio {
        (clip.fade_in, clip.fade_out)
    } else {
        (clip.video_fade_in, clip.video_fade_out)
    }
}

/// Sets one side of a clip's fade, clamped to `[0, duration - other_fade]` so the two
/// ramps never overlap. Returns the input unchanged for locked tracks, missing clips and
/// no-ops, so callers can wrap a whole pin drag in one store transaction.
#[must_use]
pub fn set_clip_fade(project: &Project, clip_id: &ClipId, edge: Edge, value: f64) -> Project {
    let Some(track) = project.find_track_of_clip(clip_id) else {
        return project.clone();
    };
    if track.locked {
        return project.clone();
    }
    let Some(clip) = project.find_clip(clip_id) else {
        return project.clone();
    };
    let (fade_in, fade_out) = clip_fades(clip);
    let (current, other) = match edge {
        Edge::Start => (fade_in, fade_out),
        Edge::End => (fade_out, fade_in),
    };
    let clamped = ezdit_editor::clamp_fade(value, clip.duration, other);
    if (clamped - current).abs() < 1e-9 {
        return project.clone();
    }
    let fades = match edge {
        Edge::Start => ezdit_model::ClipFades {
            fade_in: Some(clamped),
            fade_out: None,
        },
        Edge::End => ezdit_model::ClipFades {
            fade_in: None,
            fade_out: Some(clamped),
        },
    };
    let next = ezdit_model::set_clip_fades(&std::sync::Arc::new(project.clone()), clip_id, fades);
    (*next).clone()
}

/// Moves a lane block to a new start time, preserving its length.
#[must_use]
pub fn move_segment(project: &Project, target: &SegmentRef, start: f64) -> Project {
    match target {
        SegmentRef::Zoom(id) => move_zoom(project, id, start.max(0.0)),
        SegmentRef::Caption(id) => move_caption(project, id, start.max(0.0)),
        SegmentRef::Keystroke(id) => move_keystroke_block(project, id, start.max(0.0)),
        SegmentRef::Blur(id) => update_blur(project, id, |blur| {
            blur.start = start.max(0.0);
        }),
        SegmentRef::CameraFocus(id) => move_camera_focus(project, id, start),
    }
}

/// Trims a lane block edge.
#[must_use]
pub fn trim_segment(project: &Project, target: &SegmentRef, edge: Edge, time: f64) -> Project {
    let edge_name = match edge {
        Edge::Start => "start",
        Edge::End => "end",
    };
    match target {
        SegmentRef::Zoom(id) => trim_zoom(project, id, edge_name, time),
        SegmentRef::Caption(id) => trim_caption(project, id, edge_name, time),
        SegmentRef::Keystroke(id) => trim_keystroke_block(project, id, edge_name, time),
        SegmentRef::Blur(id) => update_blur(project, id, |blur| match edge {
            Edge::Start => {
                let end = blur.start + blur.duration;
                let start = time.clamp(0.0, end - MIN_BLUR);
                blur.start = start;
                blur.duration = (end - start).max(MIN_BLUR);
            }
            Edge::End => {
                blur.duration = (time - blur.start).max(MIN_BLUR);
            }
        }),
        SegmentRef::CameraFocus(id) => trim_camera_focus(project, id, edge_name, time),
    }
}

fn update_blur(
    project: &Project,
    id: &BlurBlockId,
    mut edit: impl FnMut(&mut BlurBlock),
) -> Project {
    let Some(blocks) = project.blurs.as_ref() else {
        return project.clone();
    };
    let mut changed = false;
    let next: Vec<BlurBlock> = blocks
        .iter()
        .map(|block| {
            if &block.id != id {
                return block.clone();
            }
            let mut edited = block.clone();
            edit(&mut edited);
            if edited != *block {
                changed = true;
            }
            edited
        })
        .collect();
    if !changed {
        return project.clone();
    }
    Project {
        blurs: Some(next),
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Returns the start and end of a lane block.
#[must_use]
pub fn segment_bounds(project: &Project, target: &SegmentRef) -> Option<(f64, f64)> {
    match target {
        SegmentRef::Zoom(id) => project
            .zooms
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|zoom| &zoom.id == id)
            .map(|zoom| (zoom.start, zoom.end)),
        SegmentRef::Caption(id) => project
            .captions
            .iter()
            .find(|caption| &caption.id == id)
            .map(|caption| (caption.start, caption.end)),
        SegmentRef::Keystroke(id) => project
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|chip| &chip.id == id)
            .map(|chip| (chip.start, chip.end)),
        SegmentRef::Blur(id) => project
            .blurs
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|blur| &blur.id == id)
            .map(|blur| (blur.start, blur.start + blur.duration)),
        SegmentRef::CameraFocus(id) => project
            .camera_focus
            .iter()
            .find(|segment| &segment.id == id)
            .map(|segment| (segment.start, segment.end)),
    }
}

/// Removes the selected block, or every selected clip.
#[must_use]
pub fn delete_selection(project: &Project, selection: &TimelineSelection) -> Project {
    match selection {
        TimelineSelection::Clip(id) => remove_clips(project, &[ClipId::from(id.clone())]),
        TimelineSelection::Zoom(id) => remove_zoom(project, &ZoomId::from(id.clone())),
        TimelineSelection::Caption(id) => remove_caption(project, &CaptionId::from(id.clone())),
        TimelineSelection::Keystroke(id) => {
            remove_keystroke_block(project, &KeystrokeId::from(id.clone()))
        }
        TimelineSelection::CameraFocus(id) => {
            remove_camera_focus(project, &CameraFocusId::from(id.clone()))
        }
        TimelineSelection::Blur(id) => delete_blur(project, &BlurBlockId::from(id.clone())),
    }
}

/// Removes one lane block.
fn delete_segment(project: &Project, segment: &SegmentRef) -> Project {
    match segment {
        SegmentRef::Zoom(id) => remove_zoom(project, id),
        SegmentRef::Caption(id) => remove_caption(project, id),
        SegmentRef::Keystroke(id) => remove_keystroke_block(project, id),
        SegmentRef::Blur(id) => delete_blur(project, id),
        SegmentRef::CameraFocus(id) => remove_camera_focus(project, id),
    }
}

/// Removes every listed lane block in one project edit (one undo entry upstream).
#[must_use]
pub fn delete_segments(project: &Project, segments: &[SegmentRef]) -> Project {
    let mut next = project.clone();
    for segment in segments {
        next = delete_segment(&next, segment);
    }
    next
}

/// Removes clips and lane blocks together in one project edit, so a marquee
/// selection spanning the effects, track and text lanes deletes as a single
/// undoable step upstream.
#[must_use]
pub fn delete_items(project: &Project, clips: &[ClipId], segments: &[SegmentRef]) -> Project {
    let next = if clips.is_empty() {
        project.clone()
    } else {
        remove_clips(project, clips)
    };
    delete_segments(&next, segments)
}

/// Removes every blur block (the lane has no per-block selection type in the shared enum).
#[must_use]
pub fn delete_blur(project: &Project, id: &BlurBlockId) -> Project {
    let Some(blocks) = project.blurs.as_ref() else {
        return project.clone();
    };
    let next: Vec<BlurBlock> = blocks
        .iter()
        .filter(|block| &block.id != id)
        .cloned()
        .collect();
    if next.len() == blocks.len() {
        return project.clone();
    }
    Project {
        blurs: Some(next),
        updated_at: now_iso8601(),
        ..project.clone()
    }
}

/// Splits every splittable clip in `clips` at `time`.
#[must_use]
pub fn split_at(project: &Project, clips: &[ClipId], time: f64) -> Project {
    split_clips_at_time(project, clips, time)
}

/// Adds a 1.25× zoom block with 1s lead-in/tail at `time` and returns its id.
#[must_use]
pub fn insert_zoom_at(project: &Project, time: f64) -> (Project, ZoomId) {
    let zoom = crate::inspector::pure::create_zoom_segment(
        time.max(0.0),
        crate::inspector::pure::ZOOM_DEFAULT_DURATION,
        crate::inspector::pure::ZOOM_DEFAULT_SCALE,
    );
    let id = zoom.id.clone();
    (add_zoom(project, zoom), id)
}

/// Adds a 1.25× zoom block at `time`.
#[cfg(test)]
#[must_use]
pub fn add_zoom_at(project: &Project, time: f64) -> Project {
    insert_zoom_at(project, time).0
}

/// Adds a two-second caption at `time` and returns its id.
#[must_use]
pub fn insert_caption_at(project: &Project, time: f64) -> (Project, CaptionId) {
    let id = CaptionId::from(ezdit_model::fresh_id());
    let caption = create_caption(id.clone(), time.max(0.0), 2.0, "New caption");
    (add_caption(project, caption), id)
}

/// Adds a two-second caption at `time`.
#[cfg(test)]
#[must_use]
pub fn add_caption_at(project: &Project, time: f64) -> Project {
    insert_caption_at(project, time).0
}

/// Adds a one-second keystroke chip at `time` and returns its id.
#[must_use]
pub fn insert_keystroke_at(project: &Project, time: f64) -> (Project, KeystrokeId) {
    let id = KeystrokeId::from(ezdit_model::fresh_id());
    let chip = create_keystroke_block(id.clone(), time.max(0.0), "Enter", KeystrokeKind::Key);
    (add_keystroke_block(project, chip), id)
}

/// Adds a one-second keystroke chip at `time`.
#[cfg(test)]
#[must_use]
pub fn add_keystroke_at(project: &Project, time: f64) -> Project {
    insert_keystroke_at(project, time).0
}

/// Adds a blur block at `time` and returns its id.
#[must_use]
pub fn insert_blur_at(project: &Project, time: f64) -> (Project, BlurBlockId) {
    let block = crate::inspector::pure::create_blur_block(time.max(0.0));
    let id = block.id.clone();
    let mut blocks = project.blurs.clone().unwrap_or_default();
    blocks.push(block);
    blocks.sort_by(|a, b| a.start.total_cmp(&b.start));
    (
        Project {
            blurs: Some(blocks),
            updated_at: now_iso8601(),
            ..project.clone()
        },
        id,
    )
}

/// Adds a 4.0s camera fullscreen segment at `time` and returns its id.
#[must_use]
pub fn insert_camera_focus_at(project: &Project, time: f64) -> (Project, CameraFocusId) {
    let segment = crate::inspector::pure::create_camera_focus_segment(time.max(0.0));
    let id = segment.id.clone();
    (add_camera_focus(project, segment), id)
}

/// Adds a 4.0s camera fullscreen segment at `time`.
#[cfg(test)]
#[must_use]
pub fn add_camera_focus_at(project: &Project, time: f64) -> Project {
    insert_camera_focus_at(project, time).0
}

/// Adds a blur block at `time`.
#[cfg(test)]
#[must_use]
pub fn add_blur_at(project: &Project, time: f64) -> Project {
    insert_blur_at(project, time).0
}

/// Toggles a track's mute flag.
#[must_use]
pub fn set_track_muted(project: &Project, track_id: &TrackId, muted: bool) -> Project {
    set_track(project, track_id, |track| track.muted = muted)
}

/// Toggles a track's lock flag.
#[must_use]
pub fn set_track_locked(project: &Project, track_id: &TrackId, locked: bool) -> Project {
    set_track(project, track_id, |track| track.locked = locked)
}

/// Sets the mute flag on every generated SFX track at once (the unified SFX lane).
#[must_use]
pub fn set_sfx_muted(project: &Project, muted: bool) -> Project {
    set_sfx(project, |track| track.muted = muted)
}

/// Sets the lock flag on every generated SFX track at once (the unified SFX lane).
#[must_use]
pub fn set_sfx_locked(project: &Project, locked: bool) -> Project {
    set_sfx(project, |track| track.locked = locked)
}

fn set_sfx(project: &Project, mut edit: impl FnMut(&mut ezdit_model::Track)) -> Project {
    let mut changed = false;
    let tracks: Vec<ezdit_model::Track> = project
        .tracks
        .iter()
        .map(|track| {
            if !super::geometry::is_sfx_track(track) {
                return track.clone();
            }
            let mut next = track.clone();
            edit(&mut next);
            if next != *track {
                changed = true;
            }
            next
        })
        .collect();
    if !changed {
        return project.clone();
    }
    touch(project, tracks)
}

fn set_track(
    project: &Project,
    track_id: &TrackId,
    mut edit: impl FnMut(&mut ezdit_model::Track),
) -> Project {
    let mut changed = false;
    let tracks: Vec<ezdit_model::Track> = project
        .tracks
        .iter()
        .map(|track| {
            if &track.id != track_id {
                return track.clone();
            }
            let mut next = track.clone();
            edit(&mut next);
            if next != *track {
                changed = true;
            }
            next
        })
        .collect();
    if !changed {
        return project.clone();
    }
    touch(project, tracks)
}

#[cfg(test)]
mod tests {
    use ezdit_model::create_demo_project;

    use super::*;

    #[test]
    fn trimming_the_start_keeps_the_timeline_end_and_shifts_source_in() {
        let project = create_demo_project();
        let id = ClipId::from("clip-screen");
        let trimmed = trim_clip(&project, &id, Edge::Start, 4.0);
        let clip = trimmed.find_clip(&id).expect("clip");
        assert_eq!(clip.start, 4.0);
        assert_eq!(clip.duration, 23.0);
        assert_eq!(clip.source_in, 4.0);
    }

    #[test]
    fn trimming_never_shortens_a_clip_below_the_minimum() {
        let project = create_demo_project();
        let id = ClipId::from("clip-screen");
        let trimmed = trim_clip(&project, &id, Edge::End, 0.0);
        let clip = trimmed.find_clip(&id).expect("clip");
        assert!(clip.duration >= MIN_CLIP);
    }

    #[test]
    fn no_op_trims_return_the_same_project() {
        let project = create_demo_project();
        let id = ClipId::from("clip-screen");
        let trimmed = trim_clip(&project, &id, Edge::Start, 0.0);
        assert_eq!(trimmed, project);
    }

    #[test]
    fn fade_pins_clamp_against_the_other_fade_and_the_clip_duration() {
        let project = create_demo_project();
        let id = ClipId::from("clip-screen"); // 27 s screen clip, video fades
        // Fade-in grows freely…
        let faded = set_clip_fade(&project, &id, Edge::Start, 2.0);
        let clip = faded.find_clip(&id).expect("clip");
        assert!((clip_fades(clip).0 - 2.0).abs() < 1e-9);
        assert_eq!(
            clip.fade_in, 0.15,
            "visual clips keep their audio fades untouched"
        );
        // …but never past the clip end minus the existing fade-out.
        let out = set_clip_fade(&faded, &id, Edge::End, 3.0);
        let clamped = set_clip_fade(&out, &id, Edge::Start, 100.0);
        let clip = clamped.find_clip(&id).expect("clip");
        let (fade_in, fade_out) = clip_fades(clip);
        assert!(
            (fade_in + fade_out - clip.duration).abs() < 1e-9,
            "ramps meet but never overlap: {fade_in} + {fade_out} of {}",
            clip.duration
        );
        // Negative drags clamp to zero.
        let zeroed = set_clip_fade(&clamped, &id, Edge::Start, -5.0);
        assert_eq!(clip_fades(zeroed.find_clip(&id).expect("clip")).0, 0.0);
    }

    #[test]
    fn audio_fade_pins_use_the_audio_fade_fields() {
        let project = create_demo_project();
        let id = ClipId::from("clip-mic");
        let faded = set_clip_fade(&project, &id, Edge::End, 0.75);
        let clip = faded.find_clip(&id).expect("clip");
        assert!((clip.fade_out - 0.75).abs() < 1e-9);
        assert_eq!(
            clip.video_fade_out, 0.0,
            "audio clips keep their video fades untouched"
        );
    }

    #[test]
    fn no_op_fade_edits_return_the_same_project() {
        let project = create_demo_project();
        let id = ClipId::from("clip-screen");
        let current = clip_fades(project.find_clip(&id).expect("clip")).0;
        assert_eq!(set_clip_fade(&project, &id, Edge::Start, current), project);
        assert_eq!(
            set_clip_fade(&project, &ClipId::from("missing"), Edge::Start, 1.0),
            project
        );
    }

    #[test]
    fn lane_blocks_move_without_changing_duration() {
        let project = add_zoom_at(&create_demo_project(), 2.0);
        let zoom = project.zooms.as_deref().unwrap_or_default()[0].clone();
        let target = SegmentRef::Zoom(zoom.id.clone());
        let moved = move_segment(&project, &target, 8.0);
        let after = moved.zooms.as_deref().unwrap_or_default()[0].clone();
        assert_eq!(after.start, 8.0);
        assert!((after.end - after.start - (zoom.end - zoom.start)).abs() < 1e-9);
    }

    #[test]
    fn camera_focus_blocks_move_trim_and_delete() {
        let project = add_camera_focus_at(&create_demo_project(), 2.0);
        let segment = project.camera_focus[0].clone();
        assert_eq!((segment.start, segment.end), (2.0, 6.0));
        assert_eq!(segment.transition_in, 0.85);
        assert_eq!(segment.transition_out, 0.85);
        let target = SegmentRef::CameraFocus(segment.id.clone());

        let moved = move_segment(&project, &target, 8.0);
        assert_eq!(moved.camera_focus[0].start, 8.0);
        assert_eq!(
            moved.camera_focus[0].end, 12.0,
            "moving keeps the 4s length"
        );

        let trimmed = trim_segment(&moved, &target, Edge::End, 9.5);
        assert_eq!(trimmed.camera_focus[0].end, 9.5);
        let trimmed_start = trim_segment(&trimmed, &target, Edge::Start, 0.0);
        assert_eq!(trimmed_start.camera_focus[0].start, 0.0);

        let deleted = delete_selection(
            &trimmed_start,
            &TimelineSelection::CameraFocus(segment.id.to_string()),
        );
        assert!(
            deleted.camera_focus.is_empty(),
            "Delete removes the segment"
        );
    }

    #[test]
    fn deleting_items_removes_clips_and_every_lane_block_together() {
        // The pure half of the marquee contract: one edit removes a clip plus a
        // zoom, blur, camera-focus, caption and keystroke in a single project.
        let mut project = add_zoom_at(&create_demo_project(), 1.0);
        project = add_blur_at(&project, 2.0);
        project = add_camera_focus_at(&project, 3.0);
        project = add_caption_at(&project, 1.0);
        project = add_keystroke_at(&project, 2.0);
        let zoom_id = project.zooms.as_deref().expect("zooms")[0].id.clone();
        let blur_id = project.blurs.as_deref().expect("blurs")[0].id.clone();
        let focus_id = project.camera_focus[0].id.clone();
        let caption_id = project.captions[0].id.clone();
        let keystroke_id = project.keystrokes.as_deref().expect("keystrokes")[0]
            .id
            .clone();

        let deleted = delete_items(
            &project,
            &[ClipId::from("clip-screen")],
            &[
                SegmentRef::Zoom(zoom_id),
                SegmentRef::Blur(blur_id),
                SegmentRef::CameraFocus(focus_id),
                SegmentRef::Caption(caption_id),
                SegmentRef::Keystroke(keystroke_id),
            ],
        );

        assert!(
            deleted.find_clip(&ClipId::from("clip-screen")).is_none(),
            "the clip is gone"
        );
        assert!(
            deleted.zooms.as_deref().unwrap_or_default().is_empty(),
            "the zoom is gone"
        );
        assert!(
            deleted.blurs.as_deref().unwrap_or_default().is_empty(),
            "the blur is gone"
        );
        assert!(deleted.camera_focus.is_empty(), "the camera focus is gone");
        assert!(deleted.captions.is_empty(), "the caption is gone");
        assert!(
            deleted.keystrokes.as_deref().unwrap_or_default().is_empty(),
            "the keystroke is gone"
        );
        // Untouched clips survive the same edit.
        assert!(deleted.find_clip(&ClipId::from("clip-webcam")).is_some());
    }

    #[test]
    fn deleting_a_selected_zoom_removes_it() {
        let project = add_zoom_at(&create_demo_project(), 2.0);
        let zoom_id = project.zooms.as_deref().unwrap_or_default()[0].id.clone();
        let deleted = delete_selection(&project, &TimelineSelection::Zoom(zoom_id.to_string()));
        assert!(deleted.zooms.as_deref().unwrap_or_default().is_empty());
    }
}
