//! Appearance card: corner radius, layer shadow and device frame.

use ezdit_model::{Clip, ClipPatch, DeviceFrame, DeviceFrameKind, Shadow, TransformPatch};
use rune::{El, col, row};

use super::super::pure::DEFAULT_LAYER_RADIUS;
use super::super::{Host, Section, Swatch, widgets};

const FRAMES: &[(&str, &str)] = &[
    ("none", "None"),
    ("macos", "macOS"),
    ("browser", "Browser"),
    ("laptop", "Laptop"),
    ("phone", "Phone"),
];

/// Chrome finishes for the frame material: dark graphite, light silver and
/// neutral stone. The shader derives each frame's material from the chosen
/// colour's luminance (dark/light/neutral).
const CHROME: &[Swatch] = &[
    Swatch {
        hex: "#0b0f14",
        name: "Graphite",
    },
    Swatch {
        hex: "#e6e7e9",
        name: "Silver",
    },
    Swatch {
        hex: "#8e9299",
        name: "Stone",
    },
];

/// A one-click Look preset: a sensible radius/shadow/frame combination applied
/// to the clip in a single undoable edit. Fine-tuning stays on the sliders below.
#[derive(Clone, Copy)]
struct LookPreset {
    slug: &'static str,
    label: &'static str,
    radius: f64,
    shadow_opacity: Option<f64>,
    frame: Option<DeviceFrameKind>,
}

const LOOKS: [LookPreset; 4] = [
    LookPreset {
        slug: "clean",
        label: "Clean",
        radius: 18.0,
        shadow_opacity: None,
        frame: None,
    },
    LookPreset {
        slug: "window",
        label: "Window",
        radius: 18.0,
        shadow_opacity: Some(0.35),
        frame: Some(DeviceFrameKind::Macos),
    },
    LookPreset {
        slug: "browser",
        label: "Browser",
        radius: 12.0,
        shadow_opacity: Some(0.35),
        frame: Some(DeviceFrameKind::Browser),
    },
    LookPreset {
        slug: "full-bleed",
        label: "Full-bleed",
        radius: 0.0,
        shadow_opacity: None,
        frame: None,
    },
];

fn frame_kind(value: &str) -> Option<DeviceFrameKind> {
    match value {
        "macos" => Some(DeviceFrameKind::Macos),
        "browser" => Some(DeviceFrameKind::Browser),
        "laptop" => Some(DeviceFrameKind::Laptop),
        "phone" => Some(DeviceFrameKind::Phone),
        _ => None,
    }
}

fn selected_frame(clip: &Clip) -> usize {
    match clip.frame.as_ref().map(|frame| frame.kind) {
        Some(DeviceFrameKind::Macos) => 1,
        Some(DeviceFrameKind::Browser) => 2,
        Some(DeviceFrameKind::Laptop) => 3,
        Some(DeviceFrameKind::Phone) => 4,
        _ => 0,
    }
}

/// Builds the appearance card. `show_shadow` is off for webcam clips, which own a shadow control.
pub fn view<S: Host>(state: &S, clip: &Clip, show_shadow: bool) -> El {
    let radius = clip.transform.radius;
    let shadow_opacity = clip
        .shadow
        .as_ref()
        .and_then(|shadow| shadow.opacity)
        .unwrap_or(0.35);
    let radius_id = clip.id.clone();
    let shadow_id = clip.id.clone();
    let frame_id = clip.id.clone();
    let shadow = clip.shadow;
    let frame_color = clip.frame.as_ref().and_then(|frame| frame.color.clone());
    let current_frame = selected_frame(clip);

    let mut look_row = row().w_full().gap(4.0).items_center();
    for look in LOOKS {
        let look_id = clip.id.clone();
        let look_frame_color = frame_color.clone();
        look_row = look_row.child(
            crate::ui::button(
                look.label,
                crate::ui::Variant::Secondary,
                crate::ui::Size::Sm,
                move |s: &mut S| {
                    let look_id = look_id.clone();
                    let look_frame_color = look_frame_color.clone();
                    s.edit_project("Look preset", move |project| {
                        for track in &mut project.tracks {
                            for item in &mut track.clips {
                                if item.id != look_id {
                                    continue;
                                }
                                item.transform.radius = look.radius;
                                if show_shadow {
                                    item.shadow = look.shadow_opacity.map(|opacity| Shadow {
                                        opacity: Some(opacity),
                                        ..Shadow::default()
                                    });
                                }
                                item.frame = look.frame.map(|kind| DeviceFrame {
                                    kind,
                                    color: look_frame_color.clone(),
                                });
                                return true;
                            }
                        }
                        false
                    });
                },
            )
            .key(format!("appearance/look/{}", look.slug))
            .grow(1.0)
            .min_w(0.0),
        );
    }
    let look_row = col()
        .w_full()
        .gap(5.0)
        .child(crate::ui::section_label("LOOK"))
        .child(look_row);

    let radius_slider = widgets::slider(
        state,
        "appearance/radius",
        "Corner radius",
        radius as f32,
        0.0,
        160.0,
        "px",
        false,
        move |s, value| {
            s.edit_transform(
                "Corner radius",
                &radius_id,
                TransformPatch {
                    radius: Some(value as f64),
                    ..Default::default()
                },
            );
        },
    );
    let shadow_slider = widgets::slider(
        state,
        "appearance/shadow",
        "Layer shadow",
        (shadow_opacity * 100.0) as f32,
        0.0,
        100.0,
        "%",
        false,
        move |s, value| {
            let next = Shadow {
                opacity: Some(value as f64 / 100.0),
                ..shadow.unwrap_or_default()
            };
            s.edit_clip(
                "Layer shadow",
                &shadow_id,
                ClipPatch {
                    shadow: Some(Some(next)),
                    ..Default::default()
                },
            );
        },
    );

    let chrome_value = frame_color
        .clone()
        .unwrap_or_else(|| String::from("#0b0f14"));
    let chrome_kind = clip.frame.as_ref().map(|frame| frame.kind);
    let chrome = (current_frame > 0).then(|| {
        let chrome_id = frame_id.clone();
        widgets::colors(
            state,
            "appearance/frame-color",
            "Chrome",
            &chrome_value,
            CHROME,
            move |s, hex| {
                let Some(kind) = chrome_kind else {
                    return;
                };
                s.edit_clip(
                    "Frame chrome",
                    &chrome_id,
                    ClipPatch {
                        frame: Some(Some(DeviceFrame {
                            kind,
                            color: Some(hex.to_owned()),
                        })),
                        ..Default::default()
                    },
                );
            },
        )
    });

    let frame_tabs = widgets::tabs(
        state,
        "appearance/frame",
        FRAMES,
        current_frame,
        move |s, index| {
            let kind = FRAMES.get(index).and_then(|(key, _)| frame_kind(key));
            let frame = kind.map(|kind| DeviceFrame {
                kind,
                color: frame_color.clone(),
            });
            s.edit_clip(
                "Device frame",
                &frame_id,
                ClipPatch {
                    frame: Some(frame),
                    ..Default::default()
                },
            );
        },
    );

    let reset_id = clip.id.clone();
    let reset = Box::new(move |s: &mut S| {
        let reset_id = reset_id.clone();
        s.edit_project("Reset appearance", move |project| {
            for track in &mut project.tracks {
                for item in &mut track.clips {
                    if item.id != reset_id {
                        continue;
                    }
                    item.transform.radius = DEFAULT_LAYER_RADIUS;
                    if show_shadow {
                        item.shadow = None;
                    }
                    item.frame = None;
                    return true;
                }
            }
            false
        });
    });

    widgets::section(
        state,
        Section::Appearance,
        None,
        Some(("Reset appearance", reset)),
        move || {
            let mut body = col().gap(8.0).child(look_row).child(radius_slider);
            if show_shadow {
                body = body.child(shadow_slider);
            }
            let mut frame_body = col()
                .w_full()
                .gap(5.0)
                .child(
                    rune::text("FRAME")
                        .font(rune::tok::TextStyle::new(9.0, 600.0).tracking(0.8))
                        .color(crate::theme::palette().faint),
                )
                .child(frame_tabs);
            if let Some(chrome) = chrome {
                frame_body = frame_body.child(chrome);
            }
            body.child(frame_body)
        },
    )
}
