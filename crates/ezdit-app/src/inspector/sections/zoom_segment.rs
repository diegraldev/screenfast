//! Zoom segment card: scale, focus, ease and spotlight for the selected Effects block.

use ezdit_model::{ZoomEase, ZoomEffect, ZoomFocusMode, ZoomId, ZoomSegment};
use rune::{El, col, row};

use super::super::pure;
use super::super::{Host, Section, widgets};

const FOCUS_MODES: &[(&str, &str)] = &[("auto", "Follow cursor"), ("fixed", "Fixed point")];
const EASES: &[(&str, &str)] = &[
    ("spring", "Spring"),
    ("ease", "Smooth"),
    ("linear", "Linear"),
];

const EFFECTS: &[(&str, &str)] = &[
    ("inherit", "Inherit"),
    ("classic", "Classic"),
    ("tilt-3d", "3D Stage"),
    ("dynamic-3d", "Parallax"),
    ("dolly", "Dolly"),
    ("float", "Float"),
    ("lens", "Lens Focus"),
];

fn ease_index(ease: ZoomEase) -> usize {
    match ease {
        ZoomEase::Spring => 0,
        ZoomEase::EaseInOut => 1,
        ZoomEase::Linear => 2,
    }
}

fn ease_at(index: usize) -> ZoomEase {
    match index {
        1 => ZoomEase::EaseInOut,
        2 => ZoomEase::Linear,
        _ => ZoomEase::Spring,
    }
}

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
    let p = crate::theme::palette();
    let fps = state.project().canvas.fps;
    let id = segment.id.clone();
    let spotlight = segment.spotlight.unwrap_or_else(pure::default_spotlight);
    let mode = segment.focus.mode;
    let focus = segment.focus;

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

    let mode_id = id.clone();
    let focus_tabs = widgets::tabs(
        state,
        "zoom-segment/focus",
        FOCUS_MODES,
        if mode == ZoomFocusMode::Auto { 0 } else { 1 },
        move |s, index| {
            update(s, &mode_id, "Zoom focus", |segment| {
                segment.focus.mode = if index == 0 {
                    ZoomFocusMode::Auto
                } else {
                    ZoomFocusMode::Fixed
                };
            });
        },
    );

    let focus_x_id = id.clone();
    let focus_x = widgets::scrub(
        state,
        "zoom-segment/focus-x",
        "Focus X",
        (focus.x * 100.0).round(),
        0.0,
        100.0,
        1.0,
        "%",
        move |s, value| {
            update(s, &focus_x_id, "Zoom focus", |segment| {
                segment.focus.x = value / 100.0;
            });
        },
    );
    let focus_y_id = id.clone();
    let focus_y = widgets::scrub(
        state,
        "zoom-segment/focus-y",
        "Focus Y",
        (focus.y * 100.0).round(),
        0.0,
        100.0,
        1.0,
        "%",
        move |s, value| {
            update(s, &focus_y_id, "Zoom focus", |segment| {
                segment.focus.y = value / 100.0;
            });
        },
    );

    let effect_index = segment.effect.map_or(0, |effect| {
        ZoomEffect::ALL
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
                    ZoomEffect::ALL.get(index - 1).copied()
                };
            });
        },
    );

    let ease_id = id.clone();
    let ease_tabs = widgets::tabs(
        state,
        "zoom-segment/ease",
        EASES,
        ease_index(segment.ease.unwrap_or_default()),
        move |s, index| {
            update(s, &ease_id, "Zoom easing", |segment| {
                segment.ease = Some(ease_at(index));
            });
        },
    );

    let lead_in_id = id.clone();
    let lead_in = widgets::scrub(
        state,
        "zoom-segment/lead-in",
        "Lead-in",
        segment.ramp_in.unwrap_or(pure::ZOOM_DEFAULT_LEAD_IN),
        0.0,
        3.0,
        0.05,
        "s",
        move |s, value| {
            update(s, &lead_in_id, "Zoom lead-in", |segment| {
                segment.ramp_in = Some(value);
            });
        },
    );
    let tail_id = id.clone();
    let tail = widgets::scrub(
        state,
        "zoom-segment/tail",
        "Tail",
        segment.ramp_out.unwrap_or(pure::ZOOM_DEFAULT_TAIL),
        0.0,
        3.0,
        0.05,
        "s",
        move |s, value| {
            update(s, &tail_id, "Zoom tail", |segment| {
                segment.ramp_out = Some(value);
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

    let badge = Some(format!("×{:.2}", segment.scale));

    widgets::section(
        state,
        Section::ZoomSegment,
        badge,
        Some(("Delete segment", Box::new(remove))),
        move || {
            col().gap(8.0)
                .child(range)
                .child(scale)
                .child(crate::ui::section_label("FOCUS"))
                .child(focus_tabs)
                .child(if mode == ZoomFocusMode::Fixed {
                    widgets::pair(focus_x, focus_y)
                } else {
                    widgets::note(
                        "Follows pointer telemetry from the take, smoothed with a distance-adaptive \
                         filter.",
                    )
                })
                .child(crate::ui::section_label("EASE"))
                .child(ease_tabs)
                .child(widgets::pair(lead_in, tail))
                .child(crate::ui::section_label("ZOOM EFFECT"))
                .child(effect_tabs)
                .child(crate::ui::hairline())
                .child(spot_toggle)
                .child(dim)
                .child(radius)
                .child(feather)
        },
    )
}
