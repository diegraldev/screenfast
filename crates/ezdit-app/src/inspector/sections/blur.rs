//! Blur / redaction cards: general defaults and the selected block's own settings.

use ezdit_model::{BlurBlock, BlurBlockId, BlurFollowMode};
use rune::{El, col};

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

/// Builds the general blur card: add a block at the playhead.
pub fn general<S: Host>(state: &S) -> El {
    let playhead = state.playhead();

    let add = move |s: &mut S| {
        let block = super::super::pure::create_blur_block(playhead);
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
            .child(widgets::action(
                state,
                "Add block at playhead",
                crate::ui::Variant::Secondary,
                add,
            ))
            .child(widgets::note(
                "New blocks start with sensible defaults. Drag blocks directly on the preview \
                 to move and resize them; select one on the timeline to edit its follow mode, \
                 strength and feather.",
            ))
    })
}

/// Builds the contextual card for one blur block.
pub fn item<S: Host>(state: &S, block: &BlurBlock) -> El {
    let timeline = state.project().duration().max(0.1);
    let id = block.id.clone();

    let follow = widgets::tabs(state, "blur/follow", FOLLOW, follow_index(block.follow), {
        let id = id.clone();
        move |s, index| {
            update(s, &id, "Blur follow", timeline, |block| {
                block.follow = follow_at(index);
            });
        }
    });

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
    let remove_id = id.clone();
    let remove = move |s: &mut S| {
        let mut next = s.project().blurs.clone().unwrap_or_default();
        next.retain(|block| block.id != remove_id);
        s.set_blurs("Remove blur block", next);
        s.ui_mut().selected_blur = None;
        s.ui_mut().close_context();
    };

    widgets::section(
        state,
        Section::Blur,
        Some(format!("{:.0}%", block.strength * 100.0)),
        None,
        move || {
            col()
                .w_full()
                .gap(8.0)
                .child(follow)
                .child(strength)
                .child(feather)
                .child(corner)
                .child(widgets::note(
                    "Drag the block on the timeline or preview to move it, and its edges to \
                     retime it.",
                ))
                .child(widgets::action(
                    state,
                    "Remove block",
                    crate::ui::Variant::Danger,
                    remove,
                ))
        },
    )
}
