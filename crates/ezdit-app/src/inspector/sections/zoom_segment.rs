//! Zoom segment card: scale, transition, effect and spotlight for the
//! selected Effects block.
//!
//! Block timing (start/end/duration) belongs to the timeline block itself:
//! drag it or its edges there. Focus follows the recorded pointer telemetry
//! by default.

use ezdit_model::{ZoomEffect, ZoomId, ZoomSegment};
use rune::{El, col};

use super::super::pure;
use super::super::{Host, Section, widgets};

/// The only effects offered in the picker, in tab order after `Inherit`:
/// `EFFECTS[1..]` labels must stay aligned with this list by index.
///
/// `Dynamic3d` and `Dolly` are deliberately absent: the variants stay in
/// `ezdit-model` so older projects still deserialize (and render), but a
/// segment can no longer select them here. A legacy segment holding one of
/// them shows `Inherit` selected until the user picks again; its stored
/// effect is left untouched in the meantime.
const PICKER_EFFECTS: &[ZoomEffect] = &[
    ZoomEffect::Classic,
    ZoomEffect::Tilt3d,
    ZoomEffect::Float,
    ZoomEffect::Lens,
];

const EFFECTS: &[(&str, &str)] = &[
    ("inherit", "Inherit"),
    ("classic", "Classic"),
    ("tilt-3d", "3D"),
    ("float", "Float"),
    ("lens", "Lens"),
];

const _: () = assert!(EFFECTS.len() == PICKER_EFFECTS.len() + 1);

fn update<S: Host>(
    state: &mut S,
    id: &ZoomId,
    label: &'static str,
    edit: impl FnOnce(&mut ZoomSegment),
) {
    let mut zooms = state.project().zooms.clone().unwrap_or_default();
    if let Some(segment) = zooms.iter_mut().find(|segment| &segment.id == id) {
        edit(segment);
    }
    state.set_zooms(label, zooms);
}

/// Builds the zoom segment card.
pub fn view<S: Host>(state: &S, segment: &ZoomSegment) -> El {
    let id = segment.id.clone();
    let spotlight = segment.spotlight.unwrap_or_else(pure::default_spotlight);

    let scale_id = id.clone();
    let scale = widgets::slider(
        state,
        "zoom-segment/scale",
        "Zoom",
        (segment.scale * 100.0) as f32,
        (pure::ZOOM_MIN * 100.0) as f32,
        (pure::ZOOM_MAX * 100.0) as f32,
        "%",
        false,
        move |s, value| {
            update(s, &scale_id, "Zoom scale", |segment| {
                segment.scale = value as f64 / 100.0;
            });
        },
    );

    // One Transition slider drives both ramps together (lead-in and tail),
    // mirroring the camera fullscreen card: scrubbing sets `ramp_in` and
    // `ramp_out` in a single gesture / one undo entry.
    let transition_ms = (segment
        .ramp_in
        .or(segment.ramp_out)
        .unwrap_or(pure::ZOOM_DEFAULT_LEAD_IN)
        * 1000.0) as f32;
    let transition_id = id.clone();
    let transition = widgets::slider(
        state,
        "zoom-segment/transition",
        "Transition",
        transition_ms,
        150.0,
        2000.0,
        "ms",
        false,
        move |s, value| {
            let seconds = f64::from(value) / 1000.0;
            update(s, &transition_id, "Zoom transition", |segment| {
                segment.ramp_in = Some(seconds);
                segment.ramp_out = Some(seconds);
            });
        },
    );

    let effect_index = segment.effect.map_or(0, |effect| {
        PICKER_EFFECTS
            .iter()
            .position(|candidate| *candidate == effect)
            .map_or(0, |position| position + 1)
    });
    let effect_id = id.clone();
    let effect_tabs = widgets::tabs(
        state,
        "zoom-segment/effect",
        EFFECTS,
        effect_index,
        move |s, index| {
            update(s, &effect_id, "Zoom effect", |segment| {
                segment.effect = if index == 0 {
                    None
                } else {
                    PICKER_EFFECTS.get(index - 1).copied()
                };
            });
        },
    );

    let spot_id = id.clone();
    let spot_toggle = crate::ui::toggle("Spotlight", spotlight.enabled, move |s: &mut S, on| {
        update(s, &spot_id, "Spotlight", |segment| {
            let mut next = segment.spotlight.unwrap_or_else(pure::default_spotlight);
            next.enabled = on;
            segment.spotlight = Some(next);
        });
    });

    let dim_id = id.clone();
    let dim = widgets::slider(
        state,
        "zoom-segment/dim",
        "Dim",
        (spotlight.dim * 100.0) as f32,
        0.0,
        100.0,
        "%",
        !spotlight.enabled,
        move |s, value| {
            update(s, &dim_id, "Spotlight dim", |segment| {
                let mut next = segment.spotlight.unwrap_or_else(pure::default_spotlight);
                next.dim = value as f64 / 100.0;
                segment.spotlight = Some(next);
            });
        },
    );
    let radius_id = id.clone();
    let radius = widgets::slider(
        state,
        "zoom-segment/radius",
        "Radius",
        (spotlight.radius * 100.0) as f32,
        5.0,
        90.0,
        "%",
        !spotlight.enabled,
        move |s, value| {
            update(s, &radius_id, "Spotlight radius", |segment| {
                let mut next = segment.spotlight.unwrap_or_else(pure::default_spotlight);
                next.radius = value as f64 / 100.0;
                segment.spotlight = Some(next);
            });
        },
    );
    let feather_id = id.clone();
    let feather = widgets::slider(
        state,
        "zoom-segment/feather",
        "Feather",
        (spotlight.feather * 100.0) as f32,
        0.0,
        100.0,
        "%",
        !spotlight.enabled,
        move |s, value| {
            update(s, &feather_id, "Spotlight feather", |segment| {
                let mut next = segment.spotlight.unwrap_or_else(pure::default_spotlight);
                next.feather = value as f64 / 100.0;
                segment.spotlight = Some(next);
            });
        },
    );

    let remove_id = id.clone();
    let remove = move |s: &mut S| {
        let mut zooms = s.project().zooms.clone().unwrap_or_default();
        zooms.retain(|segment| segment.id != remove_id);
        s.set_zooms("Delete zoom segment", zooms);
        s.ui_mut().selected_zoom = None;
    };

    let badge = Some(format!("×{:.2}", segment.scale));

    widgets::section(
        state,
        Section::ZoomSegment,
        badge,
        Some(("Delete segment", Box::new(remove))),
        move || {
            col()
                .gap(8.0)
                .child(scale)
                .child(transition)
                .child(crate::ui::section_label("ZOOM EFFECT"))
                .child(effect_tabs)
                .child(crate::ui::hairline())
                .child(spot_toggle)
                .child(dim)
                .child(radius)
                .child(feather)
                .child(widgets::note(
                    "Focus follows pointer telemetry from the take. Drag the block on the \
                     timeline to move it, and its edges to retime it.",
                ))
        },
    )
}
