//! Keystroke cards: general overlay style and the selected chip's editor.

use ezdit_model::{KeystrokeChip, KeystrokePosition, KeystrokeStylePatch};
use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, col, el, row};

use super::super::pure;
use super::super::{Host, Section, widgets};

/// Accessible names for the global 9-point grid, in [`KeystrokePosition::ALL9`] order.
const ANCHOR_LABELS: [&str; 9] = [
    "Top left",
    "Top centre",
    "Top right",
    "Middle left",
    "Centre",
    "Middle right",
    "Bottom left",
    "Bottom centre",
    "Bottom right",
];

fn active_keystroke<S: Host>(state: &S) -> Option<KeystrokeChip> {
    let blocks = state.project().keystrokes.as_deref().unwrap_or_default();
    let selected = state.ui().selected_keystroke.as_ref();
    blocks
        .iter()
        .find(|block| selected == Some(&block.id))
        .or_else(|| blocks.first())
        .cloned()
}

fn edit_keystroke_text<S: Host>(state: &mut S) -> &mut TextEdit {
    if let Some(active) = active_keystroke(state)
        && state.ui().keystroke_edit_id.as_ref() != Some(&active.id)
    {
        state.ui_mut().keystroke_edit = TextEdit::new(&active.text);
        state.ui_mut().keystroke_edit_id = Some(active.id);
    }
    &mut state.ui_mut().keystroke_edit
}

fn commit_keystroke_text<S: Host>(state: &mut S) {
    let Some(active) = active_keystroke(state) else {
        return;
    };
    let text = state.ui().keystroke_edit.text.clone();
    let updated = pure::retext_keystroke(&active, &text);
    if updated.text == active.text {
        return;
    }
    let mut next = state.project().keystrokes.clone().unwrap_or_default();
    if let Some(block) = next.iter_mut().find(|block| block.id == active.id) {
        *block = updated;
    }
    state.set_keystrokes("Edit keystroke", next);
}

fn add_keystroke<S: Host>(state: &mut S) {
    let playhead = state.playhead();
    let block = pure::create_keystroke(playhead);
    let id = block.id.clone();
    let text = block.text.clone();
    let mut next = state.project().keystrokes.clone().unwrap_or_default();
    next.push(block);
    state.set_keystrokes("Add keystroke", next);
    state.ui_mut().selected_keystroke = Some(id.clone());
    state.ui_mut().keystroke_edit = TextEdit::new(&text);
    state.ui_mut().keystroke_edit_id = Some(id);
}

/// Builds the general keystroke overlay card.
pub fn general<S: Host>(state: &S, _clip: Option<&ezdit_model::Clip>) -> El {
    let style = state
        .project()
        .keystroke_style
        .clone()
        .unwrap_or_else(pure::default_keystroke_style);
    let blocks = state.project().keystrokes.as_deref().unwrap_or_default();
    let badge = (!blocks.is_empty()).then(|| blocks.len().to_string());

    let toggle = crate::ui::toggle("Keystroke overlay", style.enabled, |s: &mut S, on| {
        s.edit_keystroke_style(
            "Keystroke overlay",
            KeystrokeStylePatch {
                enabled: Some(on),
                ..Default::default()
            },
        );
    });
    // Picking a cell moves ALL chips there and clears drag overrides (one undo).
    let positions = widgets::position_grid(
        state,
        "keys/anchor",
        &ANCHOR_LABELS,
        Some(style.position.index9()),
        |s: &mut S, index| {
            let position = KeystrokePosition::ALL9
                .get(index)
                .copied()
                .unwrap_or_default();
            s.set_all_keystroke_positions(position);
        },
    );
    let size = widgets::slider(
        state,
        "keys/size",
        "Size",
        style.size as f32,
        12.0,
        64.0,
        "px",
        false,
        |s: &mut S, value| {
            s.edit_keystroke_style(
                "Keystroke size",
                KeystrokeStylePatch {
                    size: Some(value as f64),
                    ..Default::default()
                },
            );
        },
    );
    let opacity = widgets::slider(
        state,
        "keys/opacity",
        "Opacity",
        (style.opacity * 100.0) as f32,
        20.0,
        100.0,
        "%",
        false,
        |s: &mut S, value| {
            s.edit_keystroke_style(
                "Keystroke opacity",
                KeystrokeStylePatch {
                    opacity: Some(value as f64 / 100.0),
                    ..Default::default()
                },
            );
        },
    );
    let margin = widgets::slider(
        state,
        "keys/margin",
        "Space from border",
        style.margin_value() as f32,
        0.0,
        ezdit_model::MAX_EDGE_MARGIN as f32,
        "px",
        false,
        |s: &mut S, value| {
            s.edit_keystroke_style(
                "Keystroke space from border",
                KeystrokeStylePatch {
                    margin: Some((value as f64).clamp(0.0, ezdit_model::MAX_EDGE_MARGIN)),
                    ..Default::default()
                },
            );
        },
    );

    widgets::section(state, Section::Keys, badge, None, move || {
        col()
            .w_full()
            .gap(8.0)
            .child(toggle)
            .child(crate::ui::section_label("POSITION — ALL KEYSTROKES"))
            .child(positions)
            .child(size)
            .child(opacity)
            .child(margin)
            .child(widgets::action(
                state,
                "Add block at playhead",
                crate::ui::Variant::Secondary,
                add_keystroke::<S>,
            ))
            .child(widgets::note(
                "Chips render in preview and export as a subtle overlay over the recording. \
                 Select one on the timeline to edit its text.",
            ))
    })
}

/// Builds the contextual card for one keystroke chip.
pub fn item<S: Host>(state: &S, chip: &KeystrokeChip, _clip: Option<&ezdit_model::Clip>) -> El {
    let p = crate::theme::palette();
    let fps = state.project().canvas.fps;
    let active = active_keystroke(state).unwrap_or_else(|| chip.clone());
    let synced = state.ui().keystroke_edit_id.as_ref() == Some(&active.id);
    let fallback_edit;
    let draft = if synced {
        &state.ui().keystroke_edit
    } else {
        fallback_edit = TextEdit::new(&active.text);
        &fallback_edit
    };
    let changed = draft.text != active.text;

    let text_row = row()
        .w_full()
        .gap(6.0)
        .items_center()
        .child(
            el().grow(1.0)
                .h(28.0)
                .px(7.0)
                .radius(5.0)
                .fill(p.field)
                .border(1.0, p.line)
                .items_center()
                .child(
                    rune::text_input(draft, TextStyle::new(11.0, 460.0).mono())
                        .key("keys/text")
                        .label("Keystroke text")
                        .grow(1.0)
                        .single_line()
                        .placeholder("Key or shortcut", p.ghost)
                        .on_edit(edit_keystroke_text::<S>)
                        .on_submit(|s: &mut S, _| commit_keystroke_text(s)),
                ),
        )
        .child(
            crate::ui::button(
                "Apply",
                crate::ui::Variant::Secondary,
                crate::ui::Size::Sm,
                |s: &mut S| commit_keystroke_text(s),
            )
            .key("keys/apply")
            .disabled(!changed)
            .opacity(if changed { 1.0 } else { 0.45 }),
        );

    let start_id = active.id.clone();
    let start = widgets::scrub(
        state,
        "keys/start",
        "Start",
        active.start,
        0.0,
        3600.0,
        0.01,
        "s",
        move |s, value| {
            let mut next = s.project().keystrokes.clone().unwrap_or_default();
            if let Some(block) = next.iter_mut().find(|block| block.id == start_id) {
                let shift = value - block.start;
                block.start = value.max(0.0);
                block.end = (block.end + shift).max(block.start + 0.1);
            }
            s.set_keystrokes("Keystroke start", next);
        },
    );
    let end_id = active.id.clone();
    let end = widgets::scrub(
        state,
        "keys/end",
        "End",
        active.end,
        active.start + 0.1,
        3600.0,
        0.01,
        "s",
        move |s, value| {
            let mut next = s.project().keystrokes.clone().unwrap_or_default();
            if let Some(block) = next.iter_mut().find(|block| block.id == end_id) {
                block.end = value.max(block.start + 0.1);
            }
            s.set_keystrokes("Keystroke end", next);
        },
    );

    let remove_id = active.id.clone();
    let remove = move |s: &mut S| {
        let mut next = s.project().keystrokes.clone().unwrap_or_default();
        next.retain(|block| block.id != remove_id);
        s.ui_mut().selected_keystroke = None;
        s.ui_mut().keystroke_edit_id = None;
        s.set_keystrokes("Delete keystroke", next);
        s.ui_mut().close_context();
    };

    widgets::section(
        state,
        Section::Keys,
        Some(crate::shell::timecode(active.start, fps)),
        None,
        move || {
            col()
                .w_full()
                .gap(8.0)
                .child(crate::ui::section_label("KEY / SHORTCUT"))
                .child(text_row)
                .child(widgets::pair(start, end))
                .child(widgets::action(
                    state,
                    "Delete keystroke",
                    crate::ui::Variant::Danger,
                    remove,
                ))
        },
    )
}
