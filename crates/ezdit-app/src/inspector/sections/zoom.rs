//! Zoom card: the effect new zoom segments inherit, plus adding a segment.

use ezdit_model::{ZoomEffect, ZoomSegment};
use rune::{El, col};

use super::super::{Host, Section, widgets};

/// The only effects offered in the picker, in tab order: `EFFECTS` labels
/// must stay aligned with this list by index.
///
/// `Dynamic3d` and `Dolly` are deliberately absent: the variants stay in
/// `ezdit-model` so older projects still deserialize (and render), but new
/// segments can no longer select them. A legacy default therefore shows the
/// first tab selected until the user picks one of these four.
const PICKER_EFFECTS: &[ZoomEffect] = &[
    ZoomEffect::Classic,
    ZoomEffect::Tilt3d,
    ZoomEffect::Float,
    ZoomEffect::Lens,
];

const EFFECTS: &[(&str, &str)] = &[
    ("classic", "Classic"),
    ("tilt-3d", "3D"),
    ("float", "Float"),
    ("lens", "Lens"),
];

const _: () = assert!(EFFECTS.len() == PICKER_EFFECTS.len());

/// Builds the general zoom card.
pub fn general<S: Host>(state: &S) -> El {
    let playhead = state.playhead();
    let segments: Vec<ZoomSegment> = state.project().zooms.clone().unwrap_or_default();
    let effect_index = PICKER_EFFECTS
        .iter()
        .position(|effect| *effect == state.project().zoom_effect())
        .unwrap_or(0);

    let add_segment = {
        let segments = segments.clone();
        move |s: &mut S| {
            let segment = super::super::pure::create_zoom_segment(
                playhead,
                super::super::pure::ZOOM_DEFAULT_DURATION,
                super::super::pure::ZOOM_DEFAULT_SCALE,
            );
            let selected = segment.id.clone();
            let mut next = segments.clone();
            next.push(segment);
            s.set_zooms("Add zoom segment", next);
            s.ui_mut().selected_zoom = Some(selected.clone());
            s.ui_mut()
                .open_context(super::super::ContextPanel::Zoom(selected));
        }
    };

    let effect_tabs = widgets::tabs(
        state,
        "zoom/default-effect",
        EFFECTS,
        effect_index,
        |s, index| {
            let effect = PICKER_EFFECTS[index.min(PICKER_EFFECTS.len() - 1)];
            s.edit_project("Zoom effect", move |project| {
                project.set_zoom_effect(effect);
                true
            });
        },
    );

    widgets::section(state, Section::Zoom, None, None, move || {
        col()
            .w_full()
            .gap(8.0)
            .child(crate::ui::section_label("ZOOM EFFECT"))
            .child(effect_tabs)
            .child(widgets::action(
                state,
                "Add segment here",
                crate::ui::Variant::Secondary,
                add_segment,
            ))
            .child(widgets::note(
                "The effect new zoom segments inherit. Select a segment on the timeline to \
                 override its zoom effect — 3D orbits, Float sways handheld and Lens warps \
                 optically. All ease back to flat at 1×.",
            ))
    })
}
