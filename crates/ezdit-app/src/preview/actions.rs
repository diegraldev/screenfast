//! Canvas actions for the preview transport bar.
//!
//! Both actions pick the largest visible video element (the screen recording under a webcam
//! bubble, or the only clip on screen) and write one undo entry. The preview viewport itself
//! stays strictly locked to the project's 16:9 canvas; these move the *content* inside it.

use ezdit_core::Size;
use ezdit_editor::preview_gestures;
use ezdit_model::{Clip, ClipId, ClipKind, Project, Store, Transform};

fn is_video(clip: &Clip) -> bool {
    matches!(
        clip.kind,
        ClipKind::Screen | ClipKind::Webcam | ClipKind::Video | ClipKind::Image
    )
}

fn area(clip: &Clip) -> f64 {
    let rect = preview_gestures::effective_rect(&clip.transform);
    rect.width.max(0.0) * rect.height.max(0.0)
}

/// The largest video element visible at `time`, falling back to the whole project when the
/// playhead sits in a gap.
#[must_use]
pub fn largest_video_clip(project: &Project, time: f64) -> Option<Clip> {
    let visible: Vec<Clip> = preview_gestures::visible_clips(project, time)
        .into_iter()
        .filter(is_video)
        .collect();
    if let Some(largest) = visible
        .into_iter()
        .max_by(|a, b| area(a).total_cmp(&area(b)))
    {
        return Some(largest);
    }
    project
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .filter(|clip| is_video(clip))
        .max_by(|a, b| area(a).total_cmp(&area(b)))
        .cloned()
}

fn canvas(store: &Store) -> Size {
    let project = store.project();
    Size::new(
        f64::from(project.canvas.width.max(1)),
        f64::from(project.canvas.height.max(1)),
    )
}

/// Centres the largest video element in the 16:9 canvas.
///
/// Returns `true` when an edit was committed.
pub fn center_canvas(store: &mut Store, time: f64) -> bool {
    let Some(clip) = largest_video_clip(store.project(), time) else {
        return false;
    };
    let canvas = canvas(store);
    let transform = clip.transform;
    let centered = Transform {
        x: (canvas.width - transform.width) / 2.0,
        y: (canvas.height - transform.height) / 2.0,
        ..transform
    };
    apply(store, &clip.id, centered, "Center canvas")
}

/// Fills the canvas with the largest video element: it covers the whole 16:9
/// composition cleanly (see [`fit_canvas`]). This is the preview header's `Fill` button.
pub fn fill_canvas(store: &mut Store, time: f64) -> bool {
    fit_canvas(store, time)
}

/// Fits the largest video element so it cleanly covers the 16:9 canvas.
///
/// The source aspect is preserved (cover, not stretch), padding/margins collapse, and rotation,
/// scale and corner radius reset. Returns `true` when an edit was committed.
pub fn fit_canvas(store: &mut Store, time: f64) -> bool {
    let Some(clip) = largest_video_clip(store.project(), time) else {
        return false;
    };
    let canvas = canvas(store);
    let source_width = if clip.transform.width.is_finite() && clip.transform.width > 0.0 {
        clip.transform.width
    } else {
        canvas.width
    };
    let source_height = if clip.transform.height.is_finite() && clip.transform.height > 0.0 {
        clip.transform.height
    } else {
        canvas.height
    };
    let scale = (canvas.width / source_width).max(canvas.height / source_height);
    let width = source_width * scale;
    let height = source_height * scale;
    let fitted = Transform {
        x: (canvas.width - width) / 2.0,
        y: (canvas.height - height) / 2.0,
        width,
        height,
        scale: 1.0,
        rotation: 0.0,
        radius: 0.0,
        opacity: clip.transform.opacity,
    };
    apply(store, &clip.id, fitted, "Fill canvas")
}

fn apply(store: &mut Store, id: &ClipId, transform: Transform, label: &'static str) -> bool {
    let id = id.clone();
    store.execute(
        label,
        Box::new(move |project| {
            for track in &mut project.tracks {
                for clip in &mut track.clips {
                    if clip.id == id && clip.transform != transform {
                        clip.transform = transform;
                        return true;
                    }
                }
            }
            false
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_model::{ProjectId, Track, TrackId, TrackKind};

    fn store() -> Store {
        let mut project = Project::blank(ProjectId::from("canvas-ops"), "Canvas ops");
        project.canvas.width = 1920;
        project.canvas.height = 1080;
        project.tracks = vec![Track {
            id: TrackId::from("screen"),
            kind: TrackKind::Video,
            name: "Screen".to_string(),
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::from("clip"),
                name: "Screen".to_string(),
                kind: ClipKind::Screen,
                start: 0.0,
                duration: 4.0,
                source_in: 0.0,
                media_id: None,
                transform: Transform {
                    x: 10.0,
                    y: 10.0,
                    width: 100.0,
                    height: 80.0,
                    ..Transform::default()
                },
                keyframes: Default::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: Default::default(),
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Default::default(),
            }],
            extra: Default::default(),
        }];
        Store::new(project)
    }

    fn transform(store: &Store) -> Transform {
        store
            .project()
            .find_clip(&ClipId::from("clip"))
            .expect("clip exists")
            .transform
    }

    #[test]
    fn center_moves_the_element_to_the_canvas_middle() {
        let mut store = store();
        assert!(center_canvas(&mut store, 1.0));
        let after = transform(&store);
        assert_eq!(after.x, (1920.0 - 100.0) / 2.0);
        assert_eq!(after.y, (1080.0 - 80.0) / 2.0);
        assert!(store.undo(), "center is one undo entry");
        assert_eq!(transform(&store).x, 10.0);
    }

    #[test]
    fn fit_covers_the_sixteen_by_nine_canvas_without_distorting() {
        let mut store = store();
        assert!(fit_canvas(&mut store, 1.0));
        let after = transform(&store);
        assert_eq!(after.scale, 1.0);
        assert_eq!(after.rotation, 0.0);
        assert_eq!(after.radius, 0.0);
        assert!(after.width >= 1920.0, "covers the canvas width");
        assert!(after.height >= 1080.0, "covers the canvas height");
        let source_aspect = 100.0 / 80.0;
        assert!((after.width / after.height - source_aspect).abs() < 1e-9);
        assert!((after.x * 2.0 + after.width - 1920.0).abs() < 1e-9);
        assert!(store.undo(), "fit is one undo entry");
    }

    #[test]
    fn the_largest_visible_element_wins() {
        let mut store = store();
        let mut small = store
            .project()
            .find_clip(&ClipId::from("clip"))
            .unwrap()
            .clone();
        small.id = ClipId::from("webcam");
        small.kind = ClipKind::Webcam;
        small.transform = Transform {
            x: 1600.0,
            y: 800.0,
            width: 40.0,
            height: 40.0,
            ..Transform::default()
        };
        store.execute(
            "Add webcam",
            Box::new(move |project| {
                project.tracks[0].clips.push(small);
                true
            }),
        );
        let largest = largest_video_clip(store.project(), 1.0).expect("a clip is visible");
        assert_eq!(
            largest.id,
            ClipId::from("clip"),
            "the screen recording is larger"
        );
    }
}
