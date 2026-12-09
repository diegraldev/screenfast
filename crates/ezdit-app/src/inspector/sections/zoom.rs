//! Zoom card: the general defaults every new zoom segment starts from.

use ezdit_model::ZoomSegment;
use rune::{El, col};

use super::super::{Host, Section, widgets};

/// Builds the general zoom defaults card.
pub fn general<S: Host>(state: &S) -> El {
    let playhead = state.playhead();
    let default_scale = state.ui().zoom_default_scale;
    let default_lead_in = state.ui().zoom_default_lead_in;
    let default_tail = state.ui().zoom_default_tail;
    let segments: Vec<ZoomSegment> = state.project().zooms.clone().unwrap_or_default();

    let add_segment = {
        let segments = segments.clone();
        move |s: &mut S| {
            let mut segment = super::super::pure::create_zoom_segment(
                playhead,
                super::super::pure::ZOOM_DEFAULT_DURATION,
                default_scale,
            );
            segment.ramp_in = Some(default_lead_in);
            segment.ramp_out = Some(default_tail);
            let selected = segment.id.clone();
            let mut next = segments.clone();
            next.push(segment);
            s.set_zooms("Add zoom segment", next);
            s.ui_mut().selected_zoom = Some(selected.clone());
            s.ui_mut()
                .open_context(super::super::ContextPanel::Zoom(selected));
        }
    };

    let scale = widgets::slider(
        state,
        "zoom/default-scale",
        "Intensity",
        (default_scale * 100.0) as f32,
        105.0,
        250.0,
        "%",
        false,
        |s, value| {
            s.ui_mut().zoom_default_scale = value as f64 / 100.0;
        },
    );
    let lead_in = widgets::scrub(
        state,
        "zoom/default-lead-in",
        "Lead-in",
        default_lead_in,
        0.0,
        3.0,
        0.05,
        "s",
        |s, value| {
            s.ui_mut().zoom_default_lead_in = value;
        },
    );
    let tail = widgets::scrub(
        state,
        "zoom/default-tail",
        "Tail",
        default_tail,
        0.0,
        3.0,
        0.05,
        "s",
        |s, value| {
            s.ui_mut().zoom_default_tail = value;
        },
    );

    widgets::section(state, Section::Zoom, None, None, move || {
        col()
            .w_full()
            .gap(8.0)
            .child(scale)
            .child(widgets::pair(lead_in, tail))
            .child(widgets::action(
                state,
                "Add segment here",
                crate::ui::Variant::Secondary,
                add_segment,
            ))
            .child(widgets::note(
                "Defaults for every new zoom segment. Select a segment on the timeline to edit it.",
            ))
    })
}
