//! Keys card: keystroke overlay style and the editable key blocks.

use ezdit_model::{KeystrokeChip, KeystrokePosition, KeystrokeStylePatch};
use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, col, el, row};

use super::super::pure;
use super::super::{Host, Section, widgets};

const POSITIONS: &[&str] = &[
    "Bottom left",
    "Bottom centre",
    "Bottom right",
    "Top left",
    "Top right",
];

fn position_index(position: KeystrokePosition) -> usize {
    match position {
        KeystrokePosition::BottomLeft => 0,
        KeystrokePosition::BottomCenter => 1,
        KeystrokePosition::BottomRight => 2,
        KeystrokePosition::TopLeft => 3,
        KeystrokePosition::TopRight => 4,
    }
}

fn position_at(index: usize) -> KeystrokePosition {
    match index {
        1 => KeystrokePosition::BottomCenter,
        2 => KeystrokePosition::BottomRight,
        3 => KeystrokePosition::TopLeft,
        4 => KeystrokePosition::TopRight,
        _ => KeystrokePosition::BottomLeft,
    }
}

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

/// Builds the keys card. `clip` enables regenerating chips from recording
/// telemetry through [`Host::regenerate_auto_edit`].
pub fn view<S: Host>(state: &S, clip: Option<&ezdit_model::Clip>) -> El {
    let p = crate::theme::palette();
    let fps = state.project().canvas.fps;
    let playhead = state.playhead();
    let style = state
        .project()
        .keystroke_style
        .clone()
        .unwrap_or_else(pure::default_keystroke_style);
    let blocks: Vec<KeystrokeChip> = state.project().keystrokes.clone().unwrap_or_default();
    let active = active_keystroke(state);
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

    let positions = widgets::select(
        state,
        "keys/position",
        position_index(style.position),
        POSITIONS,
        |s: &mut S, index| {
            s.edit_keystroke_style(
                "Keystroke position",
                KeystrokeStylePatch {
                    position: Some(position_at(index)),
                    ..Default::default()
                },
            );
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

    let mut list = col()
        .w_full()
        .gap(3.0)
        .max_h(150.0)
        .scroll(rune::ScrollSpec::default());
    for block in &blocks {
        let id = block.id.clone();
        let text = block.text.clone();
        let is_active = active.as_ref().is_some_and(|item| item.id == id);
        let remove_id = block.id.clone();
        list = list.child(
            row()
                .key(format!("key/{}", block.id))
                .role("option")
                .label(block.text.clone())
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
                    s.ui_mut().selected_keystroke = Some(id.clone());
                    s.ui_mut().keystroke_edit = TextEdit::new(&text);
                    s.ui_mut().keystroke_edit_id = Some(id.clone());
                })
                .child(super::super::meta(crate::shell::timecode(block.start, fps)))
                .child(
                    rune::text(block.text.clone())
                        .font(rune::tok::TextStyle::new(10.5, 470.0).mono())
                        .color(if is_active { p.ink } else { p.muted })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(crate::ui::icon_button(
                    &crate::icons::Trash,
                    "Delete keystroke",
                    crate::ui::Size::Sm,
                    move |s: &mut S| {
                        let mut next = s.project().keystrokes.clone().unwrap_or_default();
                        next.retain(|block| block.id != remove_id);
                        if s.ui().selected_keystroke.as_ref() == Some(&remove_id) {
                            s.ui_mut().selected_keystroke = None;
                            s.ui_mut().keystroke_edit_id = None;
                        }
                        s.set_keystrokes("Delete keystroke", next);
                    },
                )),
        );
    }

    let text_editor = active.map(|active| {
        let synced = state.ui().keystroke_edit_id.as_ref() == Some(&active.id);
        let fallback_edit;
        let draft = if synced {
            &state.ui().keystroke_edit
        } else {
            fallback_edit = TextEdit::new(&active.text);
            &fallback_edit
        };
        let changed = draft.text != active.text;
        col()
            .w_full()
            .gap(6.0)
            .child(crate::ui::section_label("KEY / SHORTCUT"))
            .child(
                row()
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
                    ),
            )
    });

    let add = move |s: &mut S| {
        let block = pure::create_keystroke(playhead);
        let id = block.id.clone();
        let text = block.text.clone();
        let mut next = s.project().keystrokes.clone().unwrap_or_default();
        next.push(block);
        s.set_keystrokes("Add keystroke", next);
        s.ui_mut().selected_keystroke = Some(id.clone());
        s.ui_mut().keystroke_edit = TextEdit::new(&text);
        s.ui_mut().keystroke_edit_id = Some(id);
    };
    let clear = |s: &mut S| s.set_keystrokes("Clear keystrokes", Vec::new());
    let regenerate_clip = clip.map(|clip| clip.id.clone());
    let can_regenerate = clip.is_some_and(|clip| state.can_regenerate_auto_edit(&clip.id));
    let regenerate = {
        let clip_id = regenerate_clip.clone();
        move |s: &mut S| {
            if let Some(clip_id) = &clip_id {
                s.regenerate_auto_edit(clip_id);
            }
        }
    };

    widgets::section(state, Section::Keys, badge, None, move || {
        let mut body = col()
            .gap(8.0)
            .child(toggle)
            .child(positions)
            .child(size)
            .child(opacity)
            .child(widgets::action(
                state,
                "Add block at playhead",
                crate::ui::Variant::Secondary,
                add,
            ))
            .child(crate::ui::hairline())
            .child(list);
        if let Some(editor) = text_editor {
            body = body.child(editor);
        }
        if regenerate_clip.is_some() {
            let button = crate::ui::button(
                "Regenerate from recording",
                crate::ui::Variant::Secondary,
                crate::ui::Size::Sm,
                regenerate,
            );
            let button = if can_regenerate {
                button
            } else {
                button.disabled(true).opacity(0.4)
            };
            body = body.child(button.w_full()).child(widgets::note(
                "Regenerating replaces the chips, zoom blocks and SFX generated from this \
                     clip's recorded input telemetry. Manual edits stay.",
            ));
        }
        if !blocks.is_empty() {
            body = body.child(widgets::action(
                state,
                "Clear all key blocks",
                crate::ui::Variant::Ghost,
                clear,
            ));
        }
        body.child(widgets::note(
            "Chips render in preview and export as a subtle overlay over the recording.",
        ))
    })
}
