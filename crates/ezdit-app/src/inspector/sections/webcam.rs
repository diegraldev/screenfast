//! Webcam card: mask shape, shadow, camera fullscreen and background blur.

use ezdit_model::{CameraFocusId, Clip, ClipEffects, ClipPatch, MaskShape, MaskStyle, Shadow};
use rune::{El, col, el, row};

use super::super::pure;
use super::super::{BlurStatus, ContextPanel, Host, Section, widgets};

const SHAPES: &[(&str, &str)] = &[
    ("circle", "Circle"),
    ("rounded", "Rounded"),
    ("square", "Square"),
    ("rect", "Rectangle"),
    ("full", "Full"),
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

/// Status row under the blur controls: preparing progress, the missing-model
/// download affordance, or the failure reason with retry. `None` when ready —
/// background blur must never fail silently, so every non-ready state lands
/// here (the shell logs and toasts alongside).
fn blur_status_view<S: Host>(status: BlurStatus) -> Option<El> {
    let p = crate::theme::palette();
    let note = |text: String, color: rune::Color| {
        rune::text(text)
            .font(rune::tok::TextStyle::new(10.0, 430.0))
            .color(color)
    };
    let percent = |fraction: f64| (fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
    Some(match status {
        BlurStatus::Ready => return None,
        BlurStatus::Preparing(progress) => note(
            format!("Preparing background blur… {}%", percent(progress)),
            p.faint,
        ),
        BlurStatus::MissingModel => col()
            .w_full()
            .gap(6.0)
            .child(note(
                "Background blur needs the webcam model: one-time 0.44 MB download, \
                 then it works offline."
                    .to_owned(),
                p.muted,
            ))
            .child(
                crate::ui::button(
                    "Download model",
                    crate::ui::Variant::Primary,
                    crate::ui::Size::Sm,
                    |s: &mut S| s.download_matte_model(),
                )
                .key("webcam/blur/download"),
            ),
        BlurStatus::Downloading(progress) => col()
            .w_full()
            .gap(6.0)
            .child(note(
                format!("Downloading webcam model… {}%", percent(progress)),
                p.faint,
            ))
            .child(
                crate::ui::button(
                    "Cancel download",
                    crate::ui::Variant::Ghost,
                    crate::ui::Size::Sm,
                    |s: &mut S| s.cancel_matte_download(),
                )
                .key("webcam/blur/download-cancel"),
            ),
        BlurStatus::Failed(message) => col()
            .w_full()
            .gap(6.0)
            .child(note(message, p.danger))
            .child(
                crate::ui::button(
                    "Retry",
                    crate::ui::Variant::Secondary,
                    crate::ui::Size::Sm,
                    |s: &mut S| s.download_matte_model(),
                )
                .key("webcam/blur/retry"),
            ),
    })
}

/// Builds the webcam card.
pub fn view<S: Host>(state: &S, clip: &Clip) -> El {
    let mask = clip.mask.clone();
    let effects = clip.effects;
    // The static authored shape is the only shape: legacy shape-transition
    // keyframes are never evaluated or edited here any more.
    let shape = mask.as_ref().map_or(MaskShape::Rounded, |mask| mask.shape);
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
        let mut next = shape_mask.clone().unwrap_or_default();
        next.shape = candidate;
        // Picking a shape also drops the legacy border/shape-transition data
        // so stale values can never resurface on this clip.
        next.border_width = None;
        next.border_color = None;
        next.keyframes = None;
        s.edit_clip("Mask shape", &shape_id, clip_patch(next));
    });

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

    // Camera fullscreen: one prominent action adds a 3.0s segment at the
    // playhead, and the list below edits/deletes whatever already exists.
    let add_focus = move |s: &mut S| {
        let segment = pure::create_camera_focus_segment(playhead);
        let id = segment.id.clone();
        s.add_camera_focus("Add camera fullscreen", segment);
        s.ui_mut().selected_camera_focus = Some(id.clone());
        s.ui_mut().open_context(ContextPanel::CameraFocus(id));
    };
    let fullscreen = widgets::action(
        state,
        "Camera Fullscreen",
        crate::ui::Variant::Primary,
        add_focus,
    );

    let mut segments = state.project().camera_focus.clone();
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut focuses = col().w_full().gap(3.0);
    for segment in &segments {
        let segment_id: CameraFocusId = segment.id.clone();
        let select_id = segment.id.clone();
        let delete_id = segment.id.clone();
        let range = format!(
            "{} → {}",
            crate::shell::timecode(segment.start, fps),
            crate::shell::timecode(segment.end, fps)
        );
        focuses = focuses.child(
            row()
                .key(format!("webcam/camera-focus/{}", segment.id))
                .w_full()
                .h(24.0)
                .px(6.0)
                .gap(6.0)
                .items_center()
                .radius(5.0)
                .fill(crate::theme::palette().sunken)
                .role("button")
                .label("Camera Fullscreen segment")
                .focusable(true)
                .on_press(move |s: &mut S| {
                    s.ui_mut().selected_camera_focus = Some(select_id.clone());
                    s.ui_mut()
                        .open_context(ContextPanel::CameraFocus(select_id.clone()));
                })
                .child(
                    rune::text("Camera Fullscreen")
                        .font(rune::tok::TextStyle::new(10.0, 440.0))
                        .color(crate::theme::palette().faint)
                        .grow(1.0)
                        .truncate(),
                )
                .child(super::super::meta(range))
                .child(
                    crate::ui::icon_button(
                        &crate::icons::Trash,
                        "Delete camera fullscreen segment",
                        crate::ui::Size::Sm,
                        move |s: &mut S| {
                            s.remove_camera_focus("Delete camera fullscreen", &delete_id);
                            if s.ui().selected_camera_focus.as_ref() == Some(&delete_id) {
                                s.ui_mut().selected_camera_focus = None;
                            }
                        },
                    )
                    .key(format!("webcam/camera-focus-delete/{segment_id}")),
                ),
        );
    }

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

    let blur_status = blur_status_view::<S>(state.background_blur_status(clip));

    widgets::section(state, Section::Webcam, None, None, move || {
        let mut card = col()
            .gap(8.0)
            .child(shape_tabs)
            .child(crate::ui::hairline())
            .child(shadow)
            .child(crate::ui::hairline())
            .child(fullscreen)
            .child(focuses)
            .child(widgets::note(
                "Camera Fullscreen glides the camera from its corner to fullscreen \
                 and back, while the screen fades behind it.",
            ))
            .child(crate::ui::hairline())
            .child(blur_toggle)
            .child(strength_slider);
        if let Some(status) = blur_status {
            card = card.child(status);
        }
        card
    })
}
