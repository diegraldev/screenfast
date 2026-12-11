//! Background card: gradient, solid, image and video fills behind every layer.

use ezdit_model::{BackgroundType, GradientMode, GradientPreset};
use rune::{El, col, el, row};

use super::super::pure::{self, BACKGROUND_PRESETS, BackgroundPreset};
use super::super::{Host, Section, Swatch, widgets};
use crate::engines::{BUNDLED_BACKGROUND_IMAGES, BUNDLED_BACKGROUND_VIDEOS, BundledBackground};

const TYPES: &[(&str, &str)] = &[
    ("gradient", "Gradient"),
    ("solid", "Solid"),
    ("image", "Image"),
    ("video", "Video"),
];

const MOTION: &[&str] = &[
    "None (static)",
    "Aurora",
    "Mesh",
    "Waves",
    "Plasma",
    "Sunset",
    "Silk",
];

const TONES: &[Swatch] = &[
    Swatch {
        hex: "#151513",
        name: "Graphite",
    },
    Swatch {
        hex: "#022c22",
        name: "Emerald",
    },
    Swatch {
        hex: "#083344",
        name: "Aurora",
    },
    Swatch {
        hex: "#172554",
        name: "Cobalt",
    },
    Swatch {
        hex: "#831843",
        name: "Sunset",
    },
    Swatch {
        hex: "#3b0764",
        name: "Orchid",
    },
    Swatch {
        hex: "#f2efe9",
        name: "Bone",
    },
];

fn type_index(kind: BackgroundType) -> usize {
    match kind {
        BackgroundType::Gradient => 0,
        BackgroundType::Color => 1,
        BackgroundType::Image => 2,
        BackgroundType::Video => 3,
    }
}

fn type_at(index: usize) -> BackgroundType {
    match index {
        1 => BackgroundType::Color,
        2 => BackgroundType::Image,
        3 => BackgroundType::Video,
        _ => BackgroundType::Gradient,
    }
}

fn motion_index(preset: Option<GradientPreset>) -> usize {
    match preset {
        Some(GradientPreset::Aurora) => 1,
        Some(GradientPreset::Mesh) => 2,
        Some(GradientPreset::Waves) => 3,
        Some(GradientPreset::Plasma) => 4,
        Some(GradientPreset::Sunset) => 5,
        Some(GradientPreset::Silk) => 6,
        None => 0,
    }
}

fn motion_at(index: usize) -> Option<GradientPreset> {
    match index {
        1 => Some(GradientPreset::Aurora),
        2 => Some(GradientPreset::Mesh),
        3 => Some(GradientPreset::Waves),
        4 => Some(GradientPreset::Plasma),
        5 => Some(GradientPreset::Sunset),
        6 => Some(GradientPreset::Silk),
        _ => None,
    }
}

fn apply_preset<S: Host>(state: &mut S, preset: &'static BackgroundPreset) {
    state.edit_project("Background preset", move |project| {
        project.background.kind = BackgroundType::Gradient;
        project.background.from = preset.from.to_owned();
        project.background.to = preset.to.to_owned();
        project.background.angle = preset.angle;
        project.background.preset = preset.motion;
        true
    });
}

fn apply_bundled<S: Host>(state: &mut S, preset: &'static BundledBackground, kind: BackgroundType) {
    let asset_id = preset.asset_id.to_owned();
    let duration = (preset.duration > 0.0).then_some(preset.duration);
    state.edit_project("Built-in background", move |project| {
        project.background.kind = kind;
        project.background.asset_id = Some(ezdit_model::AssetId::from(asset_id.as_str()));
        project.background.url = None;
        // Video presets store their loop length: the scene builder wraps
        // `time % duration`, so the seamless loops play forever.
        project.background.duration = duration;
        true
    });
}

/// Thumbnail grid of the built-in background presets for the active tab
/// (images under Image, loops under Video), above the media-library picks.
fn bundled_grid<S: Host>(kind: BackgroundType, background: &ezdit_model::Background) -> El {
    let p = crate::theme::palette();
    let presets: &[BundledBackground] = if kind == BackgroundType::Video {
        BUNDLED_BACKGROUND_VIDEOS
    } else {
        BUNDLED_BACKGROUND_IMAGES
    };
    let mut grid = col().w_full().gap(4.0).child(
        rune::text(if kind == BackgroundType::Video {
            "Built-in loops"
        } else {
            "Built-in images"
        })
        .font(rune::tok::TextStyle::new(10.5, 440.0))
        .color(p.faint),
    );
    for chunk in presets.chunks(2) {
        let mut line = row().w_full().gap(4.0);
        for preset in chunk {
            let from = rune::color::hex(preset.from).unwrap_or_default();
            let to = rune::color::hex(preset.to).unwrap_or_default();
            let active = background
                .asset_id
                .as_ref()
                .is_some_and(|id| id.as_str() == preset.asset_id);
            // Real preview when the embedded thumbnail decoded, dominant-colour
            // blocks only as the fallback.
            let thumb = match crate::engines::bundled_thumbnail(preset.asset_id) {
                Some(surface) => el()
                    .w_full()
                    .h(38.0)
                    .radius(3.0)
                    .native_surface(surface, rune::SurfaceFit::Fill),
                None => el()
                    .w_full()
                    .h(38.0)
                    .radius(3.0)
                    .fill(from)
                    .child(el().w_full().h_full().radius(3.0).fill(to.alpha(0.45))),
            };
            line = line.child(
                col()
                    .key(format!("background/bundled/{}", preset.asset_id))
                    .role("button")
                    .label(format!("{} background", preset.name))
                    .checked(active)
                    .focusable(true)
                    .grow(1.0)
                    .h(64.0)
                    .gap(3.0)
                    .radius(6.0)
                    .padding(3.0)
                    .border(
                        if active { 1.5 } else { 1.0 },
                        if active {
                            p.steel_bright
                        } else {
                            p.line_strong
                        },
                    )
                    .hover_border(p.steel_bright)
                    .on_press(move |s: &mut S| apply_bundled(s, preset, kind))
                    .child(thumb)
                    .child(
                        rune::text(preset.name)
                            .font(rune::tok::TextStyle::new(8.5, 500.0))
                            .color(if active { p.ink } else { p.muted })
                            .truncate(),
                    ),
            );
        }
        grid = grid.child(line);
    }
    grid
}

fn set_from<S: Host>(state: &mut S, hex: &'static str) {
    state.edit_project("Gradient start", move |project| {
        project.background.from = hex.to_owned();
        true
    });
}

fn set_to<S: Host>(state: &mut S, hex: &'static str) {
    state.edit_project("Gradient end", move |project| {
        project.background.to = hex.to_owned();
        true
    });
}

/// A row of colour swatches with a separated inner fill, so the active ring stays crisp even
/// on the palest tone and the row never clips at the inspector width.
fn color_swatches<S: Host>(
    id: &'static str,
    label: &'static str,
    value: &str,
    options: &'static [Swatch],
    set: fn(&mut S, &'static str),
) -> El {
    let p = crate::theme::palette();
    let mut swatches = row().w_full().gap(5.0).items_center();
    for swatch in options {
        let active = swatch.hex.eq_ignore_ascii_case(value);
        let fill = rune::color::hex(swatch.hex).unwrap_or_default();
        swatches = swatches.child(
            el().key(format!("{id}/{}", swatch.hex))
                .role("radio")
                .label(swatch.name)
                .help(swatch.name)
                .checked(active)
                .focusable(true)
                .size(22.0, 22.0)
                .padding(3.0)
                .radius(6.0)
                .border(
                    if active { 1.5 } else { 1.0 },
                    if active {
                        p.steel_bright
                    } else {
                        p.line_strong
                    },
                )
                .hover_border(p.steel_bright)
                .on_press(move |s: &mut S| set(s, swatch.hex))
                .child(el().w_full().h_full().radius(3.0).fill(fill)),
        );
    }
    swatches = swatches.child(
        rune::text(value.to_owned())
            .font(rune::tok::TextStyle::new(9.5, 440.0).mono())
            .color(p.ghost)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    col()
        .w_full()
        .gap(4.0)
        .child(
            rune::text(label)
                .font(rune::tok::TextStyle::new(10.5, 440.0))
                .color(p.faint),
        )
        .child(swatches)
}

/// Builds the background card.
pub fn view<S: Host>(state: &S) -> El {
    let p = crate::theme::palette();
    let background = state.project().background.clone();
    let kind = background.kind;

    let types = widgets::tabs(
        state,
        "background/type",
        TYPES,
        type_index(kind),
        |s, index| {
            let next = type_at(index);
            s.edit_project("Background type", move |project| {
                project.background.kind = next;
                true
            });
        },
    );

    let mut preview = el().w_full().h(56.0).radius(6.0).border(1.0, p.line);
    if kind == BackgroundType::Color {
        preview = preview.fill(rune::color::hex(&background.from).unwrap_or_default());
    } else {
        preview = preview.child(
            el().w_full()
                .h_full()
                .radius(6.0)
                .fill(rune::color::hex(&background.from).unwrap_or_default())
                .child(
                    el().w_full().h_full().radius(6.0).fill(
                        rune::color::hex(&background.to)
                            .unwrap_or_default()
                            .alpha(0.55),
                    ),
                ),
        );
    }

    let mut presets = col().w_full().gap(4.0);
    for chunk in BACKGROUND_PRESETS.chunks(4) {
        let mut line = row().w_full().gap(4.0);
        for preset in chunk {
            let from = rune::color::hex(preset.from).unwrap_or_default();
            let to = rune::color::hex(preset.to).unwrap_or_default();
            let active = kind == BackgroundType::Gradient
                && background.from.eq_ignore_ascii_case(preset.from)
                && background.to.eq_ignore_ascii_case(preset.to);
            line = line.child(
                col()
                    .key(format!("background/preset/{}", preset.name))
                    .role("button")
                    .label(format!("{} background", preset.name))
                    .checked(active)
                    .focusable(true)
                    .grow(1.0)
                    .h(42.0)
                    .gap(3.0)
                    .radius(6.0)
                    .padding(3.0)
                    .border(
                        if active { 1.5 } else { 1.0 },
                        if active {
                            p.steel_bright
                        } else {
                            p.line_strong
                        },
                    )
                    .hover_border(p.steel_bright)
                    .on_press(move |s: &mut S| apply_preset(s, preset))
                    .child(
                        el().w_full()
                            .h(22.0)
                            .radius(3.0)
                            .fill(from)
                            .child(el().w_full().h_full().radius(3.0).fill(to.alpha(0.5))),
                    )
                    .child(
                        rune::text(preset.name)
                            .font(rune::tok::TextStyle::new(8.5, 500.0))
                            .color(if active { p.ink } else { p.muted })
                            .truncate(),
                    ),
            );
        }
        presets = presets.child(line);
    }

    let from = color_swatches(
        "background/from",
        "Gradient start",
        &background.from,
        TONES,
        set_from::<S>,
    );
    let to = color_swatches(
        "background/to",
        "Gradient end",
        &background.to,
        TONES,
        set_to::<S>,
    );

    let angle = widgets::scrub(
        state,
        "background/angle",
        "Angle",
        background.angle,
        0.0,
        360.0,
        1.0,
        "°",
        move |s, value| {
            s.edit_project("Gradient angle", move |project| {
                project.background.angle = value;
                true
            });
        },
    );

    let motion = widgets::select(
        state,
        "background/motion",
        motion_index(background.preset),
        MOTION,
        |s, index| {
            let next = motion_at(index);
            s.edit_project("Background motion", move |project| {
                project.background.preset = next;
                true
            });
        },
    );

    let radial = crate::ui::toggle(
        "Radial gradient",
        background.gradient == Some(GradientMode::Radial),
        |s: &mut S, on| {
            s.edit_project("Gradient mode", move |project| {
                project.background.gradient = Some(if on {
                    GradientMode::Radial
                } else {
                    GradientMode::Linear
                });
                true
            });
        },
    );

    let padding = widgets::scrub(
        state,
        "background/padding",
        "Scene padding",
        background.padding.unwrap_or(0.0),
        0.0,
        100.0,
        1.0,
        "%",
        |s, value| {
            s.edit_project("Scene padding", move |project| {
                project.background.padding = Some(value);
                true
            });
        },
    );
    let blur = widgets::scrub(
        state,
        "background/blur",
        "Background blur",
        background.blur,
        0.0,
        100.0,
        1.0,
        "px",
        |s, value| {
            s.edit_project("Background blur", move |project| {
                project.background.blur = value;
                true
            });
        },
    );

    // Image/video fills pick from the built-in presets first, then from the
    // project's media library (the custom upload path): the chosen asset id
    // is what the scene builder samples on every frame.
    let mut media_choices = col()
        .w_full()
        .gap(6.0)
        .child(bundled_grid::<S>(kind, &background))
        .child(
            rune::text("From this project")
                .font(rune::tok::TextStyle::new(10.5, 440.0))
                .color(p.faint),
        );
    let media_assets: Vec<&ezdit_model::ProjectAsset> = state
        .project()
        .assets
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|asset| {
            matches!(
                asset.metadata.kind,
                ezdit_model::MediaKind::Image | ezdit_model::MediaKind::Video
            )
        })
        .collect();
    if media_assets.is_empty() {
        media_choices = media_choices.child(widgets::note(
            "Import an image or video from the media library, then pick it here as the \
             background fill.",
        ));
    }
    for asset in media_assets {
        let url = asset
            .abs_path
            .clone()
            .or_else(|| asset.rel_path.clone())
            .unwrap_or_default();
        let name = asset.name.clone();
        let active = background.asset_id.as_ref() == Some(&asset.id);
        let pick_id = asset.id.clone();
        let pick_url = url.clone();
        let pick_duration = asset.metadata.duration;
        media_choices = media_choices.child(
            row()
                .key(format!("background/media/{}", asset.id.as_str()))
                .role("option")
                .label(name.clone())
                .checked(active)
                .focusable(true)
                .w_full()
                .h(28.0)
                .px(7.0)
                .gap(6.0)
                .items_center()
                .radius(5.0)
                .fill(if active { p.steel_soft } else { p.sunken })
                .border(1.0, if active { p.line_control } else { p.line })
                .hover_fill(p.hover)
                .on_press(move |s: &mut S| {
                    let pick_id = pick_id.clone();
                    let pick_url = pick_url.clone();
                    s.edit_project("Background media", move |project| {
                        project.background.kind = kind;
                        project.background.asset_id = Some(pick_id.clone());
                        if !pick_url.is_empty() {
                            project.background.url = Some(pick_url.clone());
                        }
                        // A video fill loops via `time % duration` in the
                        // scene builder, so record the clip's real length.
                        project.background.duration =
                            (pick_duration > 0.0).then_some(pick_duration);
                        true
                    });
                })
                .child(
                    rune::text(name)
                        .font(rune::tok::TextStyle::new(10.5, 470.0))
                        .color(if active { p.ink } else { p.muted })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    widgets::section(state, Section::Background, None, None, move || {
        let mut body = col().w_full().gap(8.0).child(preview).child(types);
        match kind {
            BackgroundType::Gradient => {
                body = body
                    .child(presets)
                    .child(from)
                    .child(to)
                    .child(angle)
                    .child(motion)
                    .child(radial);
            }
            BackgroundType::Color => {
                body = body.child(from);
            }
            BackgroundType::Image | BackgroundType::Video => {
                body = body.child(media_choices);
            }
        }
        body.child(crate::ui::hairline())
            .child(widgets::pair(padding, blur))
    })
}

/// The preset list, re-exported for tests.
pub fn presets() -> &'static [BackgroundPreset] {
    pure::BACKGROUND_PRESETS
}
