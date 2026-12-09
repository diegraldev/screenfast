//! Blur / redaction cards: general defaults and the selected block's own settings.

use ezdit_model::{BlurBlock, BlurBlockId, BlurFollowMode};
use rune::{El, col, row};

use super::super::{ContextPanel, Host, Section, widgets};

const FOLLOW: &[(&str, &str)] = &[("fixed", "Fixed"), ("cursor", "Cursor"), ("zoom", "Zoom")];

fn follow_index(follow: BlurFollowMode) -> usize {
    match follow {
        BlurFollowMode::Fixed => 0,
        BlurFollowMode::Cursor => 1,
        BlurFollowMode::Zoom => 2,
    }
}

fn follow_at(index: usize) -> BlurFollowMode {
    match index {
        1 => BlurFollowMode::Cursor,
        2 => BlurFollowMode::Zoom,
        _ => BlurFollowMode::Fixed,
    }
}

fn update<S: Host>(
    state: &mut S,
    id: &BlurBlockId,
    label: &'static str,
    timeline: f64,
    edit: impl FnOnce(&mut BlurBlock),
) {
    let mut blocks = state.project().blurs.clone().unwrap_or_default();
    if let Some(block) = blocks.iter_mut().find(|block| &block.id == id) {
        edit(block);
        let max_start = (timeline - 0.1).max(0.0);
        block.start = block.start.clamp(0.0, max_start);
        let max_duration = (timeline - block.start).max(0.1);
        block.duration = block.duration.clamp(0.1, max_duration);
    }
    blocks.sort_by(|a, b| a.start.total_cmp(&b.start));
    state.set_blurs(label, blocks);
}

/// Builds the general blur defaults card: what a new block starts from.
pub fn general<S: Host>(state: &S) -> El {
    let playhead = state.playhead();
    let strength = state.ui().blur_default_strength;
    let feather = state.ui().blur_default_feather;
    let radius = state.ui().blur_default_radius;
    let follow = state.ui().blur_default_follow;

    let strength_slider = widgets::slider(
        state,
        "blur/default-strength",
        "Strength",
        (strength * 100.0) as f32,
        0.0,
        100.0,
        "%",
        false,
        |s, value| {
            s.ui_mut().blur_default_strength = value as f64 / 100.0;
        },
    );
    let feather_slider = widgets::slider(
        state,
        "blur/default-feather",
        "Feather",
        (feather * 100.0) as f32,
        0.0,
        50.0,
        "%",
        false,
        |s, value| {
            s.ui_mut().blur_default_feather = value as f64 / 100.0;
        },
    );
    let radius_slider = widgets::slider(
        state,
        "blur/default-corner",
        "Corner",
        (radius * 100.0) as f32,
        0.0,
        50.0,
        "%",
        false,
        |s, value| {
            s.ui_mut().blur_default_radius = value as f64 / 100.0;
        },
    );
    let follow_tabs = widgets::tabs(
        state,
        "blur/default-follow",
        FOLLOW,
        follow_index(follow),
        {
            move |s, index| {
                s.ui_mut().blur_default_follow = follow_at(index);
            }
        },
    );

    let add = move |s: &mut S| {
        let mut block = super::super::pure::create_blur_block(playhead);
        block.strength = s.ui().blur_default_strength;
        block.feather = s.ui().blur_default_feather;
        block.radius = Some(s.ui().blur_default_radius);
        block.follow = s.ui().blur_default_follow;
        let id = block.id.clone();
        let mut next = s.project().blurs.clone().unwrap_or_default();
        next.push(block);
        next.sort_by(|a, b| a.start.total_cmp(&b.start));
        s.set_blurs("Add blur block", next);
        s.ui_mut().selected_blur = Some(id.clone());
        s.ui_mut().open_context(ContextPanel::Blur(id));
    };

    widgets::section(state, Section::Blur, None, None, move || {
        col()
            .w_full()
            .gap(8.0)
            .child(follow_tabs)
            .child(strength_slider)
            .child(feather_slider)
            .child(radius_slider)
            .child(widgets::action(
                state,
                "Add block at playhead",
                crate::ui::Variant::Secondary,
                add,
            ))
            .child(widgets::note(
                "Defaults for every new blur block. Drag blocks directly on the preview to move \
                 and resize them.",
            ))
    })
}

/// Builds the contextual card for one blur block.
pub fn item<S: Host>(state: &S, block: &BlurBlock) -> El {
    let timeline = state.project().duration().max(0.1);
    let max_start = (timeline - 0.1).max(0.0);
    let id = block.id.clone();

    let follow = widgets::tabs(state, "blur/follow", FOLLOW, follow_index(block.follow), {
        let id = id.clone();
        move |s, index| {
            update(s, &id, "Blur follow", timeline, |block| {
                block.follow = follow_at(index);
            });
        }
    });

    let rotation_id = id.clone();
    let rotation = widgets::scrub(
        state,
        "blur/rotation",
        "Rotation",
        block.rotation,
        -180.0,
        180.0,
        1.0,
        "°",
        move |s, value| {
            update(s, &rotation_id, "Blur rotation", timeline, |block| {
                block.rotation = value;
            });
        },
    );
    let corner_id = id.clone();
    let corner = widgets::scrub(
        state,
        "blur/corner",
        "Corner",
        block.radius.unwrap_or(0.22) * 100.0,
        0.0,
        50.0,
        1.0,
        "%",
        move |s, value| {
            update(s, &corner_id, "Blur corner", timeline, |block| {
                block.radius = Some(value / 100.0);
            });
        },
    );
    let strength_id = id.clone();
    let strength = widgets::slider(
        state,
        "blur/strength",
        "Strength",
        (block.strength * 100.0) as f32,
        0.0,
        100.0,
        "%",
        false,
        move |s, value| {
            update(s, &strength_id, "Blur strength", timeline, |block| {
                block.strength = value as f64 / 100.0;
            });
        },
    );
    let feather_id = id.clone();
    let feather = widgets::slider(
        state,
        "blur/feather",
        "Feather",
        (block.feather * 100.0) as f32,
        0.0,
        50.0,
        "%",
        false,
        move |s, value| {
            update(s, &feather_id, "Blur feather", timeline, |block| {
                block.feather = value as f64 / 100.0;
            });
        },
    );
    let start_id = id.clone();
    let start = widgets::scrub(
        state,
        "blur/start",
        "Start",
        block.start,
        0.0,
        max_start,
        0.05,
        "s",
        move |s, value| {
            update(s, &start_id, "Blur start", timeline, |block| {
                block.start = value;
            });
        },
    );
    let duration_id = id.clone();
    let duration = widgets::scrub(
        state,
        "blur/duration",
        "Duration",
        block.duration,
        0.1,
        (timeline - block.start).max(0.1),
        0.05,
        "s",
        move |s, value| {
            update(s, &duration_id, "Blur duration", timeline, |block| {
                block.duration = value;
            });
        },
    );

    let remove_id = id.clone();
    let remove = move |s: &mut S| {
        let mut next = s.project().blurs.clone().unwrap_or_default();
        next.retain(|block| block.id != remove_id);
        s.set_blurs("Remove blur block", next);
        s.ui_mut().selected_blur = None;
        s.ui_mut().close_context();
    };

    let p = crate::theme::palette();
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
            crate::shell::timecode(block.start, state.project().canvas.fps),
            crate::shell::timecode(block.start + block.duration, state.project().canvas.fps)
        )));

    widgets::section(
        state,
        Section::Blur,
        Some(format!("{:.0}%", block.strength * 100.0)),
        None,
        move || {
            col()
                .w_full()
                .gap(8.0)
                .child(range)
                .child(follow)
                .child(strength)
                .child(feather)
                .child(widgets::pair(rotation, corner))
                .child(crate::ui::section_label("TIMING"))
                .child(widgets::pair(start, duration))
                .child(widgets::action(
                    state,
                    "Remove block",
                    crate::ui::Variant::Danger,
                    remove,
                ))
        },
    )
}
