//! Blank project and track constructors.
//!
//! Mirrors `src/state/factory.ts`: a new project has one video and one audio track so the
//! timeline has a drop target, but no clips and no hidden media.

use crate::schema::{Background, BackgroundType, Canvas, Project, Track, TrackKind};
use crate::time;
use crate::{Extra, ProjectId};

/// Canvas used by new projects.
#[must_use]
pub fn default_canvas() -> Canvas {
    Canvas {
        width: 1_920,
        height: 1_080,
        fps: 60.0,
    }
}

/// Background used by new projects (the darker factory palette, not the schema fallback).
#[must_use]
pub fn default_background() -> Background {
    Background {
        kind: BackgroundType::Gradient,
        from: "#0e2a24".to_owned(),
        to: "#070b12".to_owned(),
        angle: 135.0,
        blur: 0.0,
        url: None,
        gradient: None,
        preset: None,
        asset_id: None,
        duration: None,
        padding: None,
        extra: Extra::new(),
    }
}

/// Generates a fresh UUID v4 string, the desktop equivalent of `crypto.randomUUID()`.
#[must_use]
pub fn fresh_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Builds an empty track. `position` is the 1-based number shown in the name.
#[must_use]
pub fn create_track(kind: TrackKind, position: usize, id: Option<crate::TrackId>) -> Track {
    let label = match kind {
        TrackKind::Video => "Video",
        TrackKind::Audio => "Audio",
    };
    Track {
        id: id.unwrap_or_else(|| crate::TrackId::from(fresh_id())),
        kind,
        name: format!("{label} {position}"),
        muted: false,
        locked: false,
        clips: Vec::new(),
        extra: Extra::new(),
    }
}

/// Creates a blank project stamped with the current time.
#[must_use]
pub fn create_empty_project(name: &str) -> Project {
    create_empty_project_at(name, &time::now_iso8601())
}

/// Creates a blank project with an explicit `createdAt`/`updatedAt` timestamp.
///
/// An empty or whitespace-only name falls back to `Untitled project`, matching the reference.
#[must_use]
pub fn create_empty_project_at(name: &str, now: &str) -> Project {
    let trimmed = name.trim();
    let name = if trimmed.is_empty() {
        "Untitled project"
    } else {
        trimmed
    };
    Project {
        version: crate::PROJECT_VERSION,
        id: ProjectId::from(fresh_id()),
        name: name.to_owned(),
        created_at: now.to_owned(),
        updated_at: now.to_owned(),
        canvas: default_canvas(),
        background: default_background(),
        tracks: vec![
            create_track(TrackKind::Video, 1, None),
            create_track(TrackKind::Audio, 1, None),
        ],
        captions: Vec::new(),
        zooms: None,
        blurs: None,
        camera_focus: Vec::new(),
        keystrokes: None,
        keystroke_style: None,
        assets: None,
        extra: Extra::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_project_has_a_video_and_audio_lane() {
        let project = create_empty_project_at("  Launch demo  ", "2026-01-01T00:00:00.000Z");
        assert_eq!(project.name, "Launch demo");
        assert_eq!(project.version, crate::PROJECT_VERSION);
        assert_eq!(project.canvas, default_canvas());
        assert_eq!(project.tracks.len(), 2);
        assert_eq!(project.tracks[0].kind, TrackKind::Video);
        assert_eq!(project.tracks[0].name, "Video 1");
        assert_eq!(project.tracks[1].kind, TrackKind::Audio);
        assert_eq!(project.tracks[1].name, "Audio 1");
        assert!(project.tracks.iter().all(|track| track.clips.is_empty()));
    }

    #[test]
    fn blank_name_falls_back() {
        let project = create_empty_project_at("   ", "2026-01-01T00:00:00.000Z");
        assert_eq!(project.name, "Untitled project");
    }
}
