//! Webcam card: mask shape, morphs, border, shadow and background blur.

use ezdit_model::{Clip, ClipEffects, ClipPatch, MaskShape, MaskStyle, Shadow};
use rune::{El, col, el, row};

use super::super::pure::{self, DEFAULT_MASK_BORDER, MAX_MASK_TRANSITION, MIN_MASK_TRANSITION};
use super::super::{Host, Section, Swatch, widgets};

const SHAPES: &[(&str, &str)] = &[
    ("circle", "Circle"),
    ("rounded", "Rounded"),
    ("square", "Square"),
    ("rect", "Rectangle"),
    ("full", "Full"),
];

const BORDERS: &[Swatch] = &[
    Swatch {
        hex: "#ffffff",
        name: "White",
    },
    Swatch {
        hex: "#141310",
        name: "Black",
    },
    Swatch {
        hex: "#a9bcc9",
        name: "Steel",
    },
    Swatch {
        hex: "#e9e4d8",
        name: "Bone",
    },
];

fn shape_at(index: usize) -> MaskShape {
    match index {
        1 => MaskShape::Rounded,
        2 => MaskShape::Square,
        3 => MaskShape::Rectangle,
        4 => MaskShape::Full,
        _ => MaskShape::Circle,
    }
}

fn shape_index(shape: MaskShape) -> usize {
    match shape {
        MaskShape::Circle => 0,
        MaskShape::Rounded => 1,
        MaskShape::Square => 2,
        MaskShape::Rectangle => 3,
        MaskShape::Full => 4,
    }
}

fn shape_label(shape: MaskShape) -> &'static str {
    SHAPES
        .get(shape_index(shape))
        .map(|(_, label)| *label)
        .unwrap_or("Shape")
}

fn clip_patch(mask: MaskStyle) -> ClipPatch {
    ClipPatch {
        mask: Some(Some(mask)),
        ..Default::default()
    }
}

/// Mini geometric glyph matching a mask shape, so the selector reads visually
/// instead of as text-only buttons.
fn shape_glyph(shape: MaskShape, active: bool) -> El {
    let p = crate::theme::palette();
    let fill = if active { p.bone } else { p.muted };
    match shape {
        MaskShape::Circle => el().size(18.0, 18.0).radius(9.0).fill(fill),
        MaskShape::Rounded => el().size(24.0, 17.0).radius(6.0).fill(fill),
        MaskShape::Square => el().size(18.0, 18.0).radius(4.0).fill(fill),
        MaskShape::Rectangle => el().size(24.0, 17.0).radius(1.0).fill(fill),
        // Full-bleed: an open frame with nothing masked out.
        MaskShape::Full => el()
            .size(24.0, 17.0)
            .radius(1.0)
            .border(1.5, fill)
            .child(el().size(8.0, 8.0).radius(1.0).fill(fill).center()),
    }
}

/// The shape selector: one visual icon button per [`MaskShape`], labelled and
/// tooltip'd, replacing the old text-only tabs.
fn shape_selector<S: Host>(
    shape: MaskShape,
    on_select: impl Fn(&mut S, MaskShape) + 'static,
) -> El {
    let p = crate::theme::palette();
    let on_select = std::rc::Rc::new(on_select);
    let mut group = row()
        .role("radiogroup")
        .label("Webcam shape")
        .w_full()
        .gap(4.0)
        .padding(3.0)
        .radius(8.0)
        .fill(p.sunken)
        .border(1.0, p.line);
    for (index, (_, label)) in SHAPES.iter().enumerate() {
        let candidate = shape_at(index);
        let active = candidate == shape;
        let select = std::rc::Rc::clone(&on_select);
        group = group.child(
            col()
                .key(format!("webcam/shape/{index}"))
                .role("radio")
                .label(*label)
                .help(*label)
                .checked(active)
                .focusable(true)
                .grow(1.0)
                .min_w(0.0)
                .h(46.0)
                .items_center()
                .justify_center()
                .gap(4.0)
                .radius(6.0)
                .fill(if active { p.raised } else { Default::default() })
                .hover_fill(if active { p.raised } else { p.hover })
                .border(
                    1.0,
                    if active {
                        p.line_control
                    } else {
                        rune::Color::default()
                    },
                )
                .on_press(move |s| select(s, candidate))
                .child(shape_glyph(candidate, active))
                .child(
                    rune::text(*label)
                        .font(rune::tok::TextStyle::new(9.5, 500.0))
                        .color(if active { p.ink } else { p.faint })
                        .truncate(),
                ),
        );
    }
    group
}

/// Builds the webcam card.
pub fn view<S: Host>(state: &S, clip: &Clip) -> El {
    let mask = clip.mask.clone();
    let effects = clip.effects;
    let transitions = pure::mask_transitions(mask.as_ref());
    let animated = !transitions.is_empty();
    let shape = transitions
        .last()
        .map(|frame| frame.shape)
        .or_else(|| mask.as_ref().map(|mask| mask.shape))
        .unwrap_or(MaskShape::Rounded);
    let duration = pure::mask_transition_duration(mask.as_ref());
    let border_width = mask
        .as_ref()
        .and_then(|mask| mask.border_width)
        .unwrap_or(0.0);
    let border_color = mask
        .as_ref()
        .and_then(|mask| mask.border_color.clone())
        .unwrap_or_else(|| DEFAULT_MASK_BORDER.to_owned());
    let shadow_opacity = clip
        .shadow
        .as_ref()
        .and_then(|shadow| shadow.opacity)
        .unwrap_or(0.35);
    // Background blur is the only matte mode now; legacy `matte: true`
    // documents map onto it (see `ClipEffects::background_blur_enabled`).
    let blur_on = effects.background_blur_enabled();
    let blur_strength = effects.background_blur_strength_value();
    let playhead = state.playhead();
    let target = clip.id.clone();
    let fps = state.project().canvas.fps;

    let shape_id = target.clone();
    let shape_mask = mask.clone();
    let shape_tabs = shape_selector::<S>(shape, move |s, candidate| {
        let next =
            pure::with_mask_shape(shape_mask.as_ref(), candidate, playhead, animated, duration);
        s.edit_clip("Mask shape", &shape_id, clip_patch(next));
    });

    let animate_id = target.clone();
    let animate_mask = mask.clone();
    let animate = crate::ui::toggle("Animate shape changes", animated, move |s: &mut S, on| {
        let next = if on {
            pure::add_mask_transition(animate_mask.as_ref(), playhead, shape, duration)
        } else {
            pure::clear_mask_transitions(animate_mask.as_ref(), playhead)
        };
        s.edit_clip("Animate mask", &animate_id, clip_patch(next));
    });

    let duration_id = target.clone();
    let duration_mask = mask.clone();
    let transition = widgets::slider(
        state,
        "webcam/transition",
        "Transition",
        (duration * 1000.0) as f32,
        (MIN_MASK_TRANSITION * 1000.0) as f32,
        (MAX_MASK_TRANSITION * 1000.0) as f32,
        "ms",
        !animated,
        move |s, value| {
            let next =
                pure::set_mask_transition_duration(duration_mask.as_ref(), value as f64 / 1000.0);
            s.edit_clip("Mask transition", &duration_id, clip_patch(next));
        },
    );

    let mut morphs = col().w_full().gap(3.0);
    for frame in &transitions {
        let time = frame.time;
        let remove_id = target.clone();
        let remove_mask = mask.clone();
        morphs = morphs.child(
            row()
                .w_full()
                .h(24.0)
                .px(6.0)
                .gap(6.0)
                .items_center()
                .radius(5.0)
                .fill(crate::theme::palette().sunken)
                .child(super::super::meta(crate::shell::timecode(time, fps)))
                .child(
                    rune::text(shape_label(frame.shape))
                        .font(rune::tok::TextStyle::new(10.0, 440.0))
                        .color(crate::theme::palette().faint)
                        .grow(1.0)
                        .truncate(),
                )
                .child(crate::ui::icon_button(
                    &crate::icons::Trash,
                    "Delete shape transition",
                    crate::ui::Size::Sm,
                    move |s: &mut S| {
                        let next = pure::remove_mask_transition(remove_mask.as_ref(), time);
                        s.edit_clip("Delete shape transition", &remove_id, clip_patch(next));
                    },
                )),
        );
    }

    let border_id = target.clone();
    let border_mask = mask.clone();
    let border = widgets::slider(
        state,
        "webcam/border",
        "Border",
        border_width as f32,
        0.0,
        24.0,
        "px",
        false,
        move |s, value| {
            let mut next = border_mask.clone().unwrap_or_default();
            next.border_width = Some(value as f64);
            s.edit_clip("Mask border", &border_id, clip_patch(next));
        },
    );

    let color_id = target.clone();
    let color_mask = mask.clone();
    let colors = widgets::colors(
        state,
        "webcam/border-color",
        "Border colour",
        &border_color,
        BORDERS,
        move |s, hex| {
            let mut next = color_mask.clone().unwrap_or_default();
            next.border_color = Some(hex.to_owned());
            s.edit_clip("Border colour", &color_id, clip_patch(next));
        },
    );

    let shadow_id = target.clone();
    let shadow = widgets::slider(
        state,
        "webcam/shadow",
        "Shadow",
        (shadow_opacity * 100.0) as f32,
        0.0,
        100.0,
        "%",
        false,
        move |s, value| {
            let next = Shadow {
                opacity: Some(value as f64 / 100.0),
                ..Default::default()
            };
            s.edit_clip(
                "Webcam shadow",
                &shadow_id,
                ClipPatch {
                    shadow: Some(Some(next)),
                    ..Default::default()
                },
            );
        },
    );

    // Only Background Blur is offered (no transparent cutout). The legacy
    // `matte` flag is kept in sync so older builds/exports that read it keep
    // requesting the segmentation, but rendering never cuts the speaker out.
    let blur_id = target.clone();
    let blur_toggle = crate::ui::toggle("Background blur", blur_on, move |s: &mut S, on| {
        s.edit_clip(
            "Background blur",
            &blur_id,
            ClipPatch {
                effects: Some(ClipEffects {
                    background_blur: Some(on),
                    matte: Some(on),
                    ..effects
                }),
                ..Default::default()
            },
        );
    });
    let strength_id = target;
    let strength_slider = widgets::slider(
        state,
        "webcam/blur-strength",
        "Blur strength",
        (blur_strength * 100.0) as f32,
        0.0,
        100.0,
        "%",
        !blur_on,
        move |s, value| {
            s.edit_clip(
                "Blur strength",
                &strength_id,
                ClipPatch {
                    effects: Some(ClipEffects {
                        background_blur_strength: Some(value as f64 / 100.0),
                        ..effects
                    }),
                    ..Default::default()
                },
            );
        },
    );

    widgets::section(state, Section::Webcam, None, None, move || {
        col()
            .gap(8.0)
            .child(shape_tabs)
            .child(animate)
            .child(transition)
            .child(morphs)
            .child(crate::ui::hairline())
            .child(border)
            .child(colors)
            .child(shadow)
            .child(crate::ui::hairline())
            .child(blur_toggle)
            .child(strength_slider)
    })
}
