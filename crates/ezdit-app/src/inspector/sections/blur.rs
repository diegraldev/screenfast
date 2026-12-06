//! Blur / redaction card: the project's blur blocks and their geometry, strength and timing.

use ezdit_model::{BlurBlock, BlurBlockId, BlurFollowMode};
use rune::{El, col, row};

use super::super::{Host, Section, widgets};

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

/// Builds the blur card.
pub fn view<S: Host>(state: &S) -> El {
    let p = crate::theme::palette();
    let fps = state.project().canvas.fps;
    let timeline = state.project().duration().max(0.1);
    let max_start = (timeline - 0.1).max(0.0);
    let blocks: Vec<BlurBlock> = {
        let mut blocks = state.project().blurs.clone().unwrap_or_default();
        blocks.sort_by(|a, b| a.start.total_cmp(&b.start));
        blocks
    };
    let selected = state
        .ui()
        .selected_blur
        .clone()
        .or_else(|| blocks.first().map(|block| block.id.clone()));
    let badge = (!blocks.is_empty()).then(|| blocks.len().to_string());
    let playhead = state.playhead();

    let mut list = col().w_full().gap(3.0);
    for (index, block) in blocks.iter().enumerate() {
        let id = block.id.clone();
        let is_active = selected.as_ref() == Some(&id);
        list = list.child(
            row()
                .key(format!("blur/{}", block.id))
                .role("option")
                .label(format!("Blur {}", index + 1))
                .checked(is_active)
                .focusable(true)
                .w_full()
                .h(26.0)
                .px(6.0)
                .gap(6.0)
                .items_center()
                .radius(5.0)
                .fill(if is_active { p.steel_soft } else { p.sunken })
                .border(1.0, if is_active { p.line_control } else { p.line })
                .hover_fill(p.hover)
                .on_press(move |s: &mut S| {
                    s.ui_mut().selected_blur = Some(id.clone());
                })
                .child(
                    rune::text(format!("Blur {}", index + 1))
                        .font(rune::tok::TextStyle::new(10.5, 460.0))
                        .color(if is_active { p.ink } else { p.muted })
                        .grow(1.0)
                        .truncate(),
                )
                .child(super::super::meta(format!(
                    "{} · {:.1}s",
                    crate::shell::timecode(block.start, fps),
                    block.duration
                ))),
        );
    }

    let mut body = col().w_full().gap(8.0);
    let add = move |s: &mut S| {
        let block = super::super::pure::create_blur_block(playhead);
        let id = block.id.clone();
        let mut next = s.project().blurs.clone().unwrap_or_default();
        next.push(block);
        next.sort_by(|a, b| a.start.total_cmp(&b.start));
        s.set_blurs("Add blur block", next);
        s.ui_mut().selected_blur = Some(id);
    };

    let Some(block) = blocks
        .iter()
        .find(|block| selected.as_ref() == Some(&block.id))
        .cloned()
    else {
        body = body
            .child(widgets::note("No blur blocks yet."))
            .child(widgets::action(
                state,
                "Add block at playhead",
                crate::ui::Variant::Secondary,
                add,
            ));
        return widgets::section(state, Section::Blur, badge, None, move || body);
    };

    let follow = widgets::tabs(state, "blur/follow", FOLLOW, follow_index(block.follow), {
        let id = block.id.clone();
        move |s, index| {
            update(s, &id, "Blur follow", timeline, |block| {
                block.follow = follow_at(index);
            });
        }
    });

    let mut fields = col().w_full().gap(8.0);
    fields = fields.child(follow);
    let pairs = [
        (
            "Rotation",
            "blur/rotation",
            block.rotation,
            -180.0,
            180.0,
            1.0,
            "°",
        ),
        (
            "Corner",
            "blur/corner",
            (block.radius.unwrap_or(0.22)) * 100.0,
            0.0,
            50.0,
            1.0,
            "%",
        ),
    ];
    let mut index = 0;
    while index + 1 < pairs.len() {
        let fields_pair =
            [pairs[index], pairs[index + 1]].map(|(label, key, value, min, max, step, suffix)| {
                let id = block.id.clone();
                widgets::scrub(
                    state,
                    key,
                    label,
                    value,
                    min,
                    max,
                    step,
                    suffix,
                    move |s, value| {
                        update(s, &id, label, timeline, |block| match key {
                            "blur/rotation" => block.rotation = value,
                            _ => block.radius = Some(value / 100.0),
                        });
                    },
                )
            });
        let mut fields_pair = fields_pair.into_iter();
        if let (Some(left), Some(right)) = (fields_pair.next(), fields_pair.next()) {
            fields = fields.child(widgets::pair(left, right));
        }
        index += 2;
    }

    let strength_id = block.id.clone();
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
    let feather_id = block.id.clone();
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
    let start_id = block.id.clone();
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
    let duration_id = block.id.clone();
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
    let fade_id = block.id.clone();
    let fade = widgets::slider(
        state,
        "blur/fade",
        "Fade",
        block.fade.unwrap_or(0.0) as f32,
        0.0,
        0.6,
        "s",
        false,
        move |s, value| {
            update(s, &fade_id, "Blur fade", timeline, |block| {
                block.fade = Some(value as f64);
            });
        },
    );

    let remove_id = block.id.clone();
    let remove = move |s: &mut S| {
        let mut next = s.project().blurs.clone().unwrap_or_default();
        next.retain(|block| block.id != remove_id);
        s.set_blurs("Remove blur block", next);
        s.ui_mut().selected_blur = None;
    };

    body = body
        .child(list)
        .child(widgets::action(
            state,
            "Add block at playhead",
            crate::ui::Variant::Secondary,
            add,
        ))
        .child(crate::ui::hairline())
        .child(fields)
        .child(strength)
        .child(feather)
        .child(crate::ui::section_label("TIMING"))
        .child(widgets::pair(start, duration))
        .child(fade)
        .child(widgets::action(
            state,
            "Remove block",
            crate::ui::Variant::Danger,
            remove,
        ));

    widgets::section(state, Section::Blur, badge, None, move || body)
}
