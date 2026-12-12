//! Background card: gradient, solid, image and video fills behind every layer.

use ezdit_model::{BackgroundType, GradientMode};
use rune::{El, col, el, row};

use super::super::{Host, Section, widgets};
use crate::engines::{BUNDLED_BACKGROUND_IMAGES, BUNDLED_BACKGROUND_VIDEOS, BundledBackground};

const TYPES: &[(&str, &str)] = &[
    ("gradient", "Gradient"),
    ("solid", "Solid"),
    ("image", "Image"),
    ("video", "Video"),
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

/// Formats an RGB triple as the `#rrggbb` hex the project stores.
fn rgb_hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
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
                // Selecting the gradient fill renders the custom
                // start/end gradient, not a legacy animated preset.
                if next == BackgroundType::Gradient {
                    project.background.preset = None;
                }
                true
            });
        },
    );

    // Start/end colours are edited as RGB sliders (0-255 per channel); each
    // drag is one scrub gesture / one undo entry, and editing either colour
    // clears any legacy preset so the custom gradient renders.
    let from = widgets::rgb(
        state,
        "background/from",
        if kind == BackgroundType::Color {
            "Colour"
        } else {
            "Start colour"
        },
        &background.from,
        |s, rgb| {
            let hex = rgb_hex(rgb);
            s.edit_project("Gradient start", move |project| {
                project.background.from = hex;
                project.background.preset = None;
                true
            });
        },
    );
    let to = widgets::rgb(
        state,
        "background/to",
        "End colour",
        &background.to,
        |s, rgb| {
            let hex = rgb_hex(rgb);
            s.edit_project("Gradient end", move |project| {
                project.background.to = hex;
                project.background.preset = None;
                true
            });
        },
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
                project.background.preset = None;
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
                project.background.preset = None;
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
        let mut body = col().w_full().gap(8.0).child(types);
        match kind {
            BackgroundType::Gradient => {
                body = body.child(from).child(to).child(angle).child(radial);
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
