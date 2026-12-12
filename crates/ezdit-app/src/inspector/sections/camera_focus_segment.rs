//! Camera fullscreen cards: adding a segment at the playhead from the
//! general Effects tab, and the transition length for the selected
//! Effects-lane camera focus block. Timing belongs to the timeline block:
//! drag it or its edges there.

use ezdit_model::{CameraFocusId, CameraFocusPatch, CameraFocusSegment};
use rune::{El, col};

use super::super::{ContextPanel, Host, Section, widgets};

fn update<S: Host>(
    state: &mut S,
    id: &CameraFocusId,
    label: &'static str,
    patch: CameraFocusPatch,
) {
    state.edit_camera_focus(label, id, patch);
}

/// Builds the general card on the Effects tab: adds a 4.0s camera
/// fullscreen segment at the playhead and opens its contextual card.
pub fn general<S: Host>(state: &S) -> El {
    let playhead = state.playhead();

    let add = move |s: &mut S| {
        let segment = super::super::pure::create_camera_focus_segment(playhead);
        let id = segment.id.clone();
        s.add_camera_focus("Add camera fullscreen", segment);
        s.ui_mut().selected_camera_focus = Some(id.clone());
        s.ui_mut().open_context(ContextPanel::CameraFocus(id));
    };

    widgets::section(state, Section::CameraFocusSegment, None, None, move || {
        col()
            .w_full()
            .gap(8.0)
            .child(widgets::action(
                state,
                "Camera Fullscreen",
                crate::ui::Variant::Secondary,
                add,
            ))
            .child(widgets::note(
                "Adds a 4-second segment at the playhead: the camera glides out of its \
                 picture-in-picture corner to fill the screen and back. Select the segment \
                 on the timeline to retime or adjust its transition.",
            ))
    })
}

/// Builds the contextual card for one camera fullscreen segment.
pub fn view<S: Host>(state: &S, segment: &CameraFocusSegment) -> El {
    let id = segment.id.clone();

    let transition_id = id.clone();
    let transition = widgets::slider(
        state,
        "camera-focus/transition",
        "Transition",
        (segment.transition_in * 1000.0) as f32,
        150.0,
        3000.0,
        "ms",
        false,
        move |s, value| {
            let seconds = f64::from(value) / 1000.0;
            update(
                s,
                &transition_id,
                "Camera focus transition",
                CameraFocusPatch {
                    transition_in: Some(seconds),
                    transition_out: Some(seconds),
                    ..CameraFocusPatch::default()
                },
            );
        },
    );

    let remove_id = id.clone();
    let remove = move |s: &mut S| {
        s.remove_camera_focus("Delete camera fullscreen", &remove_id);
        if s.ui().selected_camera_focus.as_ref() == Some(&remove_id) {
            s.ui_mut().selected_camera_focus = None;
        }
        s.ui_mut().close_context();
    };

    widgets::section(
        state,
        Section::CameraFocusSegment,
        Some(format!("{:.1}s", segment.end - segment.start)),
        None,
        move || {
            col()
                .gap(8.0)
                .child(transition)
                .child(widgets::note(
                    "The camera glides from its picture-in-picture corner into the \
                     screen's exact rectangle (margins and corner radius included) \
                     and back over this segment, while the screen shrinks and fades behind it. \
                     Drag the block on the timeline to move or retime it.",
                ))
                .child(widgets::action(
                    state,
                    "Delete camera fullscreen",
                    crate::ui::Variant::Danger,
                    remove,
                ))
        },
    )
}
