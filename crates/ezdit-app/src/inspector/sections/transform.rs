//! Transform card: opacity and rotation only.
//!
//! Position and size are edited by dragging/resizing the layer directly on the
//! preview canvas (Shift locks the aspect ratio), so this card deliberately has
//! no numeric X/Y/Width/Height/Scale controls.

use ezdit_model::{Clip, TransformPatch};
use rune::{El, col};

use super::super::{Host, Section, widgets};

/// Builds the transform card for one clip.
pub fn view<S: Host>(state: &S, clip: &Clip) -> El {
    let transform = clip.transform;
    let target = clip.id.clone();

    let opacity_id = target.clone();
    let opacity = widgets::slider(
        state,
        "transform/opacity",
        "Opacity",
        (transform.opacity * 100.0) as f32,
        0.0,
        100.0,
        "%",
        false,
        move |s, value| {
            s.edit_transform(
                "Opacity",
                &opacity_id,
                TransformPatch {
                    opacity: Some(value as f64 / 100.0),
                    ..Default::default()
                },
            );
        },
    );
    let rotation_id = target.clone();
    let rotation = widgets::scrub(
        state,
        "transform/rotation",
        "Rotate",
        transform.rotation,
        -180.0,
        180.0,
        1.0,
        "°",
        move |s, value| {
            s.edit_transform(
                "Rotate",
                &rotation_id,
                TransformPatch {
                    rotation: Some(value),
                    ..Default::default()
                },
            );
        },
    );

    let reset_id = target;
    let reset = Box::new(move |s: &mut S| {
        s.edit_transform(
            "Reset transform",
            &reset_id,
            TransformPatch {
                rotation: Some(0.0),
                opacity: Some(1.0),
                ..Default::default()
            },
        );
    });

    widgets::section(
        state,
        Section::Transform,
        None,
        Some(("Reset transform", reset)),
        move || {
            col()
                .gap(6.0)
                .child(widgets::pair(opacity, rotation))
                .child(widgets::note(
                    "Drag the layer on the preview to move it; drag a corner to resize \
                     (hold Shift to keep its aspect ratio).",
                ))
        },
    )
}
