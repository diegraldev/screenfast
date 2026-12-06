//! Captions card: the caption list and the selected caption's timing and typography.

use ezdit_model::{Caption, CaptionFont, CaptionPatch, CaptionPosition, CaptionStyle};
use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, col, el, row};

use super::super::pure;
use super::super::{Host, Section, sorted_captions, widgets};

const FONTS: &[(&str, &str)] = &[("sans", "Sans"), ("serif", "Serif"), ("mono", "Mono")];
const POSITIONS: &[(&str, &str)] = &[("top", "Top"), ("middle", "Middle"), ("bottom", "Bottom")];

fn font_index(font: CaptionFont) -> usize {
    match font {
        CaptionFont::Sans => 0,
        CaptionFont::Serif => 1,
        CaptionFont::Mono => 2,
    }
}

fn font_at(index: usize) -> CaptionFont {
    match index {
        1 => CaptionFont::Serif,
        2 => CaptionFont::Mono,
        _ => CaptionFont::Sans,
    }
}

fn position_index(position: CaptionPosition) -> usize {
    match position {
        CaptionPosition::Top => 0,
        CaptionPosition::Middle => 1,
        CaptionPosition::Bottom => 2,
    }
}

fn position_at(index: usize) -> CaptionPosition {
    match index {
        0 => CaptionPosition::Top,
        1 => CaptionPosition::Middle,
        _ => CaptionPosition::Bottom,
    }
}

fn write_style<S: Host>(state: &mut S, caption: &Caption, style: CaptionStyle) {
    state.edit_caption(
        "Caption style",
        &caption.id,
        CaptionPatch {
            style: Some(Some(style)),
            ..Default::default()
        },
    );
}

fn active_caption<S: Host>(state: &S) -> Option<Caption> {
    let captions = sorted_captions(state.project());
    let selected = state.ui().selected_caption.as_ref();
    captions
        .iter()
        .find(|caption| selected == Some(&caption.id))
        .or_else(|| captions.first())
        .cloned()
}

fn edit_caption_text<S: Host>(state: &mut S) -> &mut TextEdit {
    if let Some(active) = active_caption(state)
        && state.ui().caption_edit_id.as_ref() != Some(&active.id)
    {
        state.ui_mut().caption_edit = TextEdit::new(&active.text);
        state.ui_mut().caption_edit_id = Some(active.id);
    }
    &mut state.ui_mut().caption_edit
}

fn commit_caption_text<S: Host>(state: &mut S) {
    let Some(active) = active_caption(state) else {
        return;
    };
    let text = state.ui().caption_edit.text.clone();
    let next = pure::retext_caption(&active, &text);
    if next.text == active.text {
        return;
    }
    state.edit_caption(
        "Edit caption",
        &next.id,
        CaptionPatch {
            text: Some(next.text),
            words: Some(next.words),
            ..Default::default()
        },
    );
}

/// Builds the captions card.
pub fn view<S: Host>(state: &S) -> El {
    let p = crate::theme::palette();
    let project = state.project();
    let fps = project.canvas.fps;
    let playhead = state.playhead();
    let captions = sorted_captions(project);
    let selected = state.ui().selected_caption.clone();
    let badge = (!captions.is_empty()).then(|| captions.len().to_string());

    let add_caption = move |s: &mut S| {
        let caption = pure::create_caption(playhead);
        let id = caption.id.clone();
        let text = caption.text.clone();
        let mut next = s.project().captions.clone();
        next.push(caption);
        s.set_captions("Add caption", next);
        s.ui_mut().selected_caption = Some(id.clone());
        s.ui_mut().caption_edit = TextEdit::new(&text);
        s.ui_mut().caption_edit_id = Some(id);
    };

    if captions.is_empty() {
        return widgets::section(state, Section::Captions, None, None, || {
            col()
                .gap(8.0)
                .child(widgets::note(
                    "No captions yet. Add a caption at the playhead or generate word-level \
                     captions from the timeline audio with Whisper.",
                ))
                .child(widgets::action(
                    state,
                    "Add caption",
                    crate::ui::Variant::Secondary,
                    add_caption,
                ))
                .child(
                    crate::ui::button(
                        "Generate captions",
                        crate::ui::Variant::Secondary,
                        crate::ui::Size::Sm,
                        |s: &mut S| s.open_captions(),
                    )
                    .w_full(),
                )
        });
    }

    let active = captions
        .iter()
        .find(|caption| selected.as_ref() == Some(&caption.id))
        .or_else(|| captions.first());
    let Some(active) = active.cloned() else {
        return col();
    };
    let style = pure::resolve_caption_style(&active);

    let mut list = col()
        .w_full()
        .gap(3.0)
        .max_h(132.0)
        .scroll(rune::ScrollSpec::default());
    for caption in &captions {
        let id = caption.id.clone();
        let text = caption.text.clone();
        let is_active = caption.id == active.id;
        list = list.child(
            row()
                .key(format!("caption/{}", caption.id))
                .role("option")
                .label(caption.text.clone())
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
                    s.ui_mut().selected_caption = Some(id.clone());
                    s.ui_mut().caption_edit = TextEdit::new(&text);
                    s.ui_mut().caption_edit_id = Some(id.clone());
                })
                .child(super::super::meta(crate::shell::timecode(
                    caption.start,
                    fps,
                )))
                .child(
                    rune::text(caption.text.clone())
                        .font(rune::tok::TextStyle::new(10.5, 440.0))
                        .color(if is_active { p.ink } else { p.muted })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    let start_id = active.id.clone();
    let active_for_start = active.clone();
    let start = widgets::scrub(
        state,
        "captions/start",
        "Start",
        active.start,
        0.0,
        3600.0,
        0.01,
        "s",
        move |s, value| {
            let next = pure::retime_caption(&active_for_start, value, active_for_start.end);
            s.edit_caption(
                "Caption start",
                &start_id,
                CaptionPatch {
                    start: Some(next.start),
                    end: Some(next.end),
                    words: Some(next.words),
                    ..Default::default()
                },
            );
        },
    );
    let end_id = active.id.clone();
    let active_for_end = active.clone();
    let end = widgets::scrub(
        state,
        "captions/end",
        "End",
        active.end,
        active.start + pure::MIN_CAPTION_DURATION,
        3600.0,
        0.01,
        "s",
        move |s, value| {
            let next = pure::retime_caption(&active_for_end, active_for_end.start, value);
            s.edit_caption(
                "Caption end",
                &end_id,
                CaptionPatch {
                    start: Some(next.start),
                    end: Some(next.end),
                    words: Some(next.words),
                    ..Default::default()
                },
            );
        },
    );

    let font_style = style.clone();
    let font_active = active.clone();
    let fonts = widgets::tabs(
        state,
        "captions/font",
        FONTS,
        font_index(style.font),
        move |s, index| {
            let mut next = font_style.clone();
            next.font = font_at(index);
            write_style(s, &font_active, next);
        },
    );

    let size_style = style.clone();
    let size_active = active.clone();
    let size = widgets::scrub(
        state,
        "captions/size",
        "Size",
        style.size,
        16.0,
        96.0,
        1.0,
        "px",
        move |s, value| {
            let mut next = size_style.clone();
            next.size = value;
            write_style(s, &size_active, next);
        },
    );

    let position_style = style.clone();
    let position_active = active.clone();
    let positions = widgets::tabs(
        state,
        "captions/position",
        POSITIONS,
        position_index(style.position),
        move |s, index| {
            let mut next = position_style.clone();
            next.position = position_at(index);
            write_style(s, &position_active, next);
        },
    );

    let highlight_style = style.clone();
    let highlight_active = active.clone();
    let highlight = crate::ui::toggle(
        "Highlight current word",
        style.highlight_word,
        move |s: &mut S, on| {
            let mut next = highlight_style.clone();
            next.highlight_word = on;
            write_style(s, &highlight_active, next);
        },
    );

    let synced = state.ui().caption_edit_id.as_ref() == Some(&active.id);
    let fallback_edit;
    let draft = if synced {
        &state.ui().caption_edit
    } else {
        fallback_edit = TextEdit::new(&active.text);
        &fallback_edit
    };
    let text_changed = draft.text != active.text;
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
                    rune::text_input(draft, TextStyle::new(11.0, 440.0))
                        .key("captions/text")
                        .label("Caption text")
                        .grow(1.0)
                        .single_line()
                        .placeholder("Caption text", p.ghost)
                        .on_edit(edit_caption_text::<S>)
                        .on_submit(|s: &mut S, _| commit_caption_text(s)),
                ),
        )
        .child(
            crate::ui::button(
                "Apply",
                crate::ui::Variant::Secondary,
                crate::ui::Size::Sm,
                |s: &mut S| commit_caption_text(s),
            )
            .key("captions/apply")
            .disabled(!text_changed)
            .opacity(if text_changed { 1.0 } else { 0.45 }),
        );

    let remove_id = active.id.clone();
    let remove = move |s: &mut S| {
        let mut next = s.project().captions.clone();
        next.retain(|caption| caption.id != remove_id);
        s.set_captions("Delete caption", next);
        s.ui_mut().selected_caption = None;
        s.ui_mut().caption_edit_id = None;
    };

    let add_btn = widgets::action(
        state,
        "Add caption",
        crate::ui::Variant::Secondary,
        add_caption,
    );
    let generate_btn = crate::ui::button(
        "Generate captions",
        crate::ui::Variant::Secondary,
        crate::ui::Size::Sm,
        |s: &mut S| s.open_captions(),
    )
    .w_full();

    widgets::section(state, Section::Captions, badge, None, move || {
        col()
            .gap(8.0)
            .child(list)
            .child(widgets::pair(add_btn, generate_btn))
            .child(crate::ui::hairline())
            .child(crate::ui::section_label("TEXT"))
            .child(text_row)
            .child(widgets::pair(start, end))
            .child(crate::ui::section_label("TYPOGRAPHY"))
            .child(fonts)
            .child(size)
            .child(crate::ui::section_label("POSITION"))
            .child(positions)
            .child(highlight)
            .child(widgets::action(
                state,
                "Delete caption",
                crate::ui::Variant::Danger,
                remove,
            ))
    })
}
