//! Camera fullscreen segment card: timing and transition length for the
//! selected Effects-lane camera focus block.

use ezdit_model::{CameraFocusId, CameraFocusPatch, CameraFocusSegment};
use rune::{El, col, row};

use super::super::{Host, Section, widgets};

fn update<S: Host>(
    state: &mut S,
    id: &CameraFocusId,
    label: &'static str,
    patch: CameraFocusPatch,
) {
    state.edit_camera_focus(label, id, patch);
}

/// Builds the contextual card for one camera fullscreen segment.
pub fn view<S: Host>(state: &S, segment: &CameraFocusSegment) -> El {
    let p = crate::theme::palette();
    let fps = state.project().canvas.fps;
    let timeline = state.project().duration().max(segment.end).max(0.1);
    let id = segment.id.clone();

    let start_id = id.clone();
    let start = widgets::scrub(
        state,
        "camera-focus/start",
        "Start",
        segment.start,
        0.0,
        (segment.end - 0.1).max(0.0),
        0.05,
        "s",
        move |s, value| {
            update(
                s,
                &start_id,
                "Camera focus start",
                CameraFocusPatch {
                    start: Some(value),
                    ..CameraFocusPatch::default()
                },
            );
        },
    );
    let end_id = id.clone();
    let end = widgets::scrub(
        state,
        "camera-focus/end",
        "End",
        segment.end,
        (segment.start + 0.1).min(timeline),
        timeline,
        0.05,
        "s",
        move |s, value| {
            update(
                s,
                &end_id,
                "Camera focus end",
                CameraFocusPatch {
                    end: Some(value),
                    ..CameraFocusPatch::default()
                },
            );
        },
    );

    let transition_id = id.clone();
    let transition = widgets::slider(
        state,
        "camera-focus/transition",
        "Transition",
        (segment.transition_in * 1000.0) as f32,
        0.0,
        2000.0,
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

    let range = row()
        .w_full()
        .h(24.0)
        .px(6.0)
        .items_center()
        .justify_between()
        .radius(5.0)
        .fill(p.sunken)
        .child(
            rune::text("Range")
                .font(rune::tok::TextStyle::new(10.0, 440.0))
                .color(p.faint),
        )
        .child(super::super::meta(format!(
            "{} → {}",
            crate::shell::timecode(segment.start, fps),
            crate::shell::timecode(segment.end, fps)
        )));

    widgets::section(
        state,
        Section::CameraFocusSegment,
        Some(format!("{:.1}s", segment.end - segment.start)),
        None,
        move || {
            col()
                .gap(8.0)
                .child(range)
                .child(widgets::pair(start, end))
                .child(transition)
                .child(widgets::note(
                    "The camera glides from its picture-in-picture corner to fullscreen \
                     and back over this segment, while the screen shrinks and fades behind it.",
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
