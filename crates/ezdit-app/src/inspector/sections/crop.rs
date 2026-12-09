//! Crop card: the selected clip's normalized source crop.

use ezdit_model::{Clip, ClipPatch, CropRect};
use rune::{El, col};

use super::super::{Host, Section, widgets};

fn crop_of(clip: &Clip) -> CropRect {
    clip.crop.unwrap_or(CropRect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    })
}

/// Builds the crop card for one clip.
pub fn view<S: Host>(state: &S, clip: &Clip) -> El {
    let crop = crop_of(clip);
    let target = clip.id.clone();

    let field = |label: &'static str,
                 id: &'static str,
                 value: f64,
                 min: f64,
                 max: f64,
                 build: fn(CropRect, f64) -> CropRect|
     -> El {
        let clip_id = target.clone();
        widgets::scrub(
            state,
            id,
            label,
            value * 100.0,
            min * 100.0,
            max * 100.0,
            1.0,
            "%",
            move |s, value| {
                let next = build(crop, value / 100.0);
                s.edit_clip(
                    "Crop clip",
                    &clip_id,
                    ClipPatch {
                        crop: Some(Some(next)),
                        ..Default::default()
                    },
                );
            },
        )
    };

    let x = field("X", "crop/x", crop.x, 0.0, 90.0, |crop, value| CropRect {
        x: value.clamp(0.0, 1.0 - crop.width),
        ..crop
    });
    let y = field("Y", "crop/y", crop.y, 0.0, 90.0, |crop, value| CropRect {
        y: value.clamp(0.0, 1.0 - crop.height),
        ..crop
    });
    let width = field(
        "Width",
        "crop/width",
        crop.width,
        10.0,
        100.0,
        |crop, value| CropRect {
            width: value.clamp(0.02, 1.0 - crop.x),
            ..crop
        },
    );
    let height = field(
        "Height",
        "crop/height",
        crop.height,
        10.0,
        100.0,
        |crop, value| CropRect {
            height: value.clamp(0.02, 1.0 - crop.y),
            ..crop
        },
    );

    let reset_id = target;
    let reset = Box::new(move |s: &mut S| {
        s.edit_clip(
            "Reset crop",
            &reset_id,
            ClipPatch {
                crop: Some(None),
                ..Default::default()
            },
        );
    });

    widgets::section(
        state,
        Section::Crop,
        None,
        Some(("Reset crop", reset)),
        move || {
            col()
                .gap(6.0)
                .child(widgets::pair(x, y))
                .child(widgets::pair(width, height))
        },
    )
}
