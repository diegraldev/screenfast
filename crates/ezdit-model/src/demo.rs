//! The built-in demo project.
//!
//! A port of `createDemoProject()` from the reference schema: a 27-second 1080p60 stage with a
//! screen take, a circular webcam bubble and a narration lane. The shell opens this fixture
//! until the recorder and media engine land.

use crate::schema::{
    Background, BackgroundType, Canvas, Clip, ClipEffects, ClipKeyframes, ClipKind, DeviceFrame,
    MaskShape, MaskStyle, Project, Shadow, Track, TrackKind, Transform,
};
use crate::{Extra, ProjectId};

/// Id of the demo project.
pub const DEMO_PROJECT_ID: &str = "demo";

/// Creates the demo project shown on first launch.
#[must_use]
pub fn create_demo_project() -> Project {
    Project {
        version: crate::PROJECT_VERSION,
        id: ProjectId::from(DEMO_PROJECT_ID),
        name: "Demo — Ship faster".to_owned(),
        created_at: "2026-01-01T00:00:00.000Z".to_owned(),
        updated_at: "2026-01-01T00:00:00.000Z".to_owned(),
        canvas: Canvas {
            width: 1_920,
            height: 1_080,
            fps: 60.0,
        },
        background: Background {
            kind: BackgroundType::Gradient,
            from: "#151513".to_owned(),
            to: "#10100f".to_owned(),
            angle: 135.0,
            blur: 0.0,
            url: None,
            gradient: None,
            preset: None,
            asset_id: None,
            duration: None,
            padding: Some(0.0),
            extra: Extra::new(),
        },
        tracks: vec![
            Track {
                id: crate::TrackId::from("track-webcam"),
                kind: TrackKind::Video,
                name: "Webcam".to_owned(),
                muted: false,
                locked: false,
                clips: vec![base_clip(
                    "clip-webcam",
                    "Webcam",
                    ClipKind::Webcam,
                    base_transform(1_512.0, 672.0, 360.0, 360.0),
                    ClipOptions {
                        mask: Some(MaskStyle {
                            shape: MaskShape::Circle,
                            radius: None,
                            feather: Some(2.0),
                            border_width: Some(3.0),
                            border_color: Some("#ffffff".to_owned()),
                            keyframes: None,
                        }),
                        shadow: Some(Shadow {
                            opacity: Some(0.45),
                            blur: None,
                            offset_y: None,
                        }),
                    },
                )],
                extra: Extra::new(),
            },
            Track {
                id: crate::TrackId::from("track-screen"),
                kind: TrackKind::Video,
                name: "Screen".to_owned(),
                muted: false,
                locked: false,
                clips: vec![base_clip(
                    "clip-screen",
                    "Screen recording",
                    ClipKind::Screen,
                    Transform {
                        radius: 0.0,
                        ..base_transform(0.0, 0.0, 1_920.0, 1_080.0)
                    },
                    ClipOptions::default(),
                )],
                extra: Extra::new(),
            },
            Track {
                id: crate::TrackId::from("track-mic"),
                kind: TrackKind::Audio,
                name: "Microphone".to_owned(),
                muted: false,
                locked: false,
                clips: vec![base_clip(
                    "clip-mic",
                    "Narration",
                    ClipKind::Audio,
                    base_transform(0.0, 0.0, 0.0, 0.0),
                    ClipOptions::default(),
                )],
                extra: Extra::new(),
            },
            Track {
                id: crate::TrackId::from("track-system"),
                kind: TrackKind::Audio,
                name: "System audio".to_owned(),
                muted: true,
                locked: false,
                clips: Vec::new(),
                extra: Extra::new(),
            },
        ],
        captions: Vec::new(),
        zooms: Some(Vec::new()),
        blurs: None,
        camera_focus: Vec::new(),
        keystrokes: None,
        keystroke_style: None,
        assets: None,
        extra: Extra::new(),
    }
}

fn base_transform(x: f64, y: f64, width: f64, height: f64) -> Transform {
    Transform {
        x,
        y,
        width,
        height,
        scale: 1.0,
        rotation: 0.0,
        opacity: 1.0,
        radius: 18.0,
    }
}

#[derive(Default)]
struct ClipOptions {
    mask: Option<MaskStyle>,
    shadow: Option<Shadow>,
}

fn base_clip(
    id: &str,
    name: &str,
    kind: ClipKind,
    transform: Transform,
    options: ClipOptions,
) -> Clip {
    Clip {
        id: crate::ClipId::from(id),
        name: name.to_owned(),
        kind,
        start: 0.0,
        duration: 27.0,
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
            cursor_style: None,
            cursor_size: None,
            cursor_idle_hide: None,
            motion_blur: 0.0,
            matte: None,
            matte_softness: None,
            background_blur: None,
            background_blur_strength: None,
        },
        shadow: options.shadow,
        crop: None,
        mask: options.mask,
        frame: None::<DeviceFrame>,
        extra: Extra::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_opens_on_a_clean_stage() {
        let project = create_demo_project();
        assert_eq!(project.id.as_str(), DEMO_PROJECT_ID);
        assert_eq!(project.canvas.width, 1_920);
        assert_eq!(project.canvas.height, 1_080);
        assert_eq!(project.canvas.fps, 60.0);
        assert_eq!(project.background.padding, Some(0.0));
        assert_eq!(project.tracks.len(), 4);
        let screen = project
            .find_clip(&crate::ClipId::from("clip-screen"))
            .expect("screen clip");
        assert_eq!(screen.transform.x, 0.0);
        assert_eq!(screen.transform.width, 1_920.0);
        assert_eq!(screen.transform.height, 1_080.0);
        assert_eq!(screen.transform.radius, 0.0);
        assert!(screen.frame.is_none());
    }

    #[test]
    fn webcam_bubble_sits_bottom_right() {
        let project = create_demo_project();
        let webcam = project
            .find_clip(&crate::ClipId::from("clip-webcam"))
            .expect("webcam clip");
        let mask = webcam.mask.as_ref().expect("mask");
        assert_eq!(mask.shape, MaskShape::Circle);
        assert_eq!(webcam.transform.width, webcam.transform.height);
        assert!(webcam.transform.x > project.canvas.width as f64 / 2.0);
        assert!(webcam.transform.y > project.canvas.height as f64 / 2.0);
    }

    #[test]
    fn audio_lane_is_muted_not_the_narration() {
        let project = create_demo_project();
        let mic = project
            .tracks
            .iter()
            .find(|track| track.id.as_str() == "track-mic");
        let system = project
            .tracks
            .iter()
            .find(|track| track.id.as_str() == "track-system");
        assert!(!mic.expect("mic track").muted);
        assert!(system.expect("system track").muted);
    }
}
