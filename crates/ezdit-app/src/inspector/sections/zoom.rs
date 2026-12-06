//! Zoom card: scale keyframes on the clip plus shortcuts to the zoom segments.

use ezdit_model::{Clip, ClipKeyframes, ClipPatch, Easing, Keyframe, ZoomId, ZoomSegment};
use rune::{El, col, row};

use super::super::{Host, Section, widgets};

fn write_keyframes<S: Host>(state: &mut S, clip: &Clip, frames: Vec<Keyframe>) {
    let mut sorted = frames;
    sorted.sort_by(|a, b| a.time.total_cmp(&b.time));
    state.edit_clip(
        "Zoom keyframes",
        &clip.id,
        ClipPatch {
            keyframes: Some(ClipKeyframes {
                scale: Some(sorted),
                ..clip.keyframes.clone()
            }),
            ..Default::default()
        },
    );
}

/// Builds the zoom card.
pub fn view<S: Host>(state: &S, clip: &Clip) -> El {
    let p = crate::theme::palette();
    let fps = state.project().canvas.fps;
    let playhead = state.playhead();
    let segments: Vec<ZoomSegment> = state.project().zooms.clone().unwrap_or_default();
    let selected = state.ui().selected_zoom.clone();
    let mut frames = clip.keyframes.scale.clone().unwrap_or_default();
    frames.sort_by(|a, b| a.time.total_cmp(&b.time));
    let badge = {
        let count = frames.len() + segments.len();
        (count > 0).then(|| count.to_string())
    };

    let default_scale = state.ui().zoom_default_scale;
    let default_lead_in = state.ui().zoom_default_lead_in;
    let default_tail = state.ui().zoom_default_tail;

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
            s.ui_mut().selected_zoom = Some(selected);
        }
    };

    let default_scale_slider = widgets::slider(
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
    let default_lead_in_scrub = widgets::scrub(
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
    let default_tail_scrub = widgets::scrub(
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

    let mut segment_list = col().w_full().gap(3.0);
    for segment in &segments {
        let id: ZoomId = segment.id.clone();
        let active = selected.as_ref() == Some(&id);
        segment_list = segment_list.child(
            row()
                .key(format!("zoom/segment/{}", segment.id))
                .role("option")
                .label(format!("Zoom {:.2} at {}", segment.scale, segment.start))
                .checked(active)
                .focusable(true)
                .w_full()
                .h(26.0)
                .px(7.0)
                .gap(6.0)
                .items_center()
                .radius(5.0)
                .fill(if active { p.steel_soft } else { p.sunken })
                .border(1.0, if active { p.line_control } else { p.line })
                .hover_fill(p.hover)
                .on_press(move |s: &mut S| {
                    let current = s.ui().selected_zoom.clone();
                    s.ui_mut().selected_zoom = if current.as_ref() == Some(&id) {
                        None
                    } else {
                        Some(id.clone())
                    };
                })
                .child(super::super::meta(crate::shell::timecode(
                    segment.start,
                    fps,
                )))
                .child(
                    rune::text(format!("×{:.2}", segment.scale))
                        .font(rune::tok::TextStyle::new(10.0, 500.0).mono())
                        .color(p.steel)
                        .grow(1.0)
                        .truncate(),
                ),
        );
    }

    let add_id = clip.id.clone();
    let add_keyframe = move |s: &mut S| {
        let Some(clip) = s.project().find_clip(&add_id).cloned() else {
            return;
        };
        let value = if clip.transform.scale > 1.0 {
            clip.transform.scale
        } else {
            super::super::pure::ZOOM_DEFAULT_SCALE
        };
        let mut frames = clip.keyframes.scale.clone().unwrap_or_default();
        frames.retain(|frame| (frame.time - playhead).abs() > 0.05);
        frames.push(Keyframe {
            time: (playhead * 100.0).round() / 100.0,
            value,
            easing: Some(Easing::EaseInOut),
        });
        write_keyframes(s, &clip, frames);
    };

    let mut keyframe_list = col().w_full().gap(3.0);
    for frame in &frames {
        let time = frame.time;
        let row_id = clip.id.clone();
        let delete_id = clip.id.clone();
        keyframe_list = keyframe_list.child(
            row()
                .w_full()
                .h(26.0)
                .gap(5.0)
                .items_center()
                .child(super::super::meta(crate::shell::timecode(time, fps)))
                .child({
                    widgets::scrub(
                        state,
                        format!("zoom/keyframe/{time}"),
                        "Zoom",
                        (frame.value * 100.0).round(),
                        100.0,
                        500.0,
                        5.0,
                        "%",
                        move |s, value| {
                            let Some(clip) = s.project().find_clip(&row_id).cloned() else {
                                return;
                            };
                            let frames: Vec<Keyframe> = clip
                                .keyframes
                                .scale
                                .clone()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|candidate| {
                                    if (candidate.time - time).abs() < 1e-9 {
                                        Keyframe {
                                            value: value / 100.0,
                                            easing: Some(Easing::EaseInOut),
                                            ..candidate
                                        }
                                    } else {
                                        candidate
                                    }
                                })
                                .collect();
                            write_keyframes(s, &clip, frames);
                        },
                    )
                    .grow(1.0)
                })
                .child(crate::ui::icon_button(
                    &crate::icons::Trash,
                    "Delete keyframe",
                    crate::ui::Size::Sm,
                    move |s: &mut S| {
                        let Some(clip) = s.project().find_clip(&delete_id).cloned() else {
                            return;
                        };
                        let frames: Vec<Keyframe> = clip
                            .keyframes
                            .scale
                            .clone()
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|candidate| (candidate.time - time).abs() >= 1e-9)
                            .collect();
                        write_keyframes(s, &clip, frames);
                    },
                )),
        );
    }

    let mut content = col()
        .w_full()
        .gap(8.0)
        .child(crate::ui::section_label("SEGMENTS"))
        .child(segment_list)
        .child(default_scale_slider)
        .child(widgets::pair(default_lead_in_scrub, default_tail_scrub))
        .child(widgets::action(
            state,
            "Add segment here",
            crate::ui::Variant::Secondary,
            add_segment,
        ))
        .child(crate::ui::hairline())
        .child(crate::ui::section_label("KEYFRAMES"))
        .child(keyframe_list);
    content = content.child(widgets::action(
        state,
        "Add keyframe here",
        crate::ui::Variant::Ghost,
        add_keyframe,
    ));
    content = content.child(widgets::note(
        "Segments carry focus and spotlight; keyframes fine-tune scale. Generate segments from \
         the Cursor card.",
    ));

    widgets::section(state, Section::Zoom, badge, None, move || content)
}
