//! Captions cards: general typography defaults and the selected caption's editor.

use ezdit_model::{
    CAPTION_PRESETS, Caption, CaptionFont, CaptionPatch, CaptionPosition, CaptionPreset,
    CaptionStyle,
};
use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, col, el, row, text};

use super::super::pure;
use super::super::{Host, Section, sorted_captions, widgets};

const FONTS: &[(&str, &str)] = &[("sans", "Sans"), ("serif", "Serif"), ("mono", "Mono")];
/// Accessible names for the global 9-point grid, in [`CaptionPosition::ALL9`] order.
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

/// Where a style edit lands: the general card edits **every** caption plus
/// the project-wide default; the contextual card edits only its caption.
#[derive(Clone)]
enum StyleTarget {
    /// All captions + the project default style.
    Global,
    /// Just this caption.
    Caption(Box<Caption>),
}

fn write_style<S: Host>(state: &mut S, target: &StyleTarget, style: CaptionStyle) {
    match target {
        StyleTarget::Global => state.set_all_caption_style(style),
        StyleTarget::Caption(caption) => state.edit_caption(
            "Caption style",
            &caption.id,
            CaptionPatch {
                style: Some(Some(style)),
                ..Default::default()
            },
        ),
    }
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

fn add_caption<S: Host>(state: &mut S) {
    let playhead = state.playhead();
    let mut caption = pure::create_caption(playhead);
    // New captions inherit the project-wide default picked on the general
    // card, instead of falling back to hard-coded panel defaults.
    caption.style = state.project().caption_style();
    let id = caption.id.clone();
    let text = caption.text.clone();
    let mut next = state.project().captions.clone();
    next.push(caption);
    state.set_captions("Add caption", next);
    state.ui_mut().selected_caption = Some(id.clone());
    state.ui_mut().caption_edit = TextEdit::new(&text);
    state.ui_mut().caption_edit_id = Some(id);
}

fn generate_button<S: Host>() -> El {
    crate::ui::button(
        "Generate captions",
        crate::ui::Variant::Secondary,
        crate::ui::Size::Sm,
        |s: &mut S| s.open_captions(),
    )
    .key("captions/generate")
    .w_full()
}

fn preset_color(hex: &str, opacity: Option<f64>) -> rune::Color {
    let color = rune::color::hex(hex).unwrap_or_default();
    match opacity {
        // A fully transparent plate (Minimal) must read as "no plate".
        Some(opacity) => color.alpha(opacity.clamp(0.0, 1.0) as f32),
        None => color,
    }
}

/// One preset as a visual mini-preview card: sample words painted with the
/// preset's own plate, outline and highlight accent, on a button that applies
/// the whole look (one undo entry) while preserving the caption's position.
fn preset_card<S: Host>(
    target: &StyleTarget,
    preset: &'static CaptionPreset,
    selected: bool,
) -> El {
    let p = crate::theme::palette();
    let plate = preset_color(preset.background_color, Some(preset.background_opacity));
    let ink = preset_color(preset.text_color, None);
    let accent = preset_color(preset.highlight_color, None);
    let outline = preset.outline_color.map(|hex| preset_color(hex, None));
    let outline_width = preset
        .outline_width
        .filter(|width| *width > 0.0)
        .map_or(0.0, |width| (width as f32).clamp(0.5, 2.5));
    let radius = (preset.background_radius as f32).clamp(0.0, 12.0);
    let mut sample_style = TextStyle::new(14.0, preset.font_weight as f32);
    if preset.font == CaptionFont::Mono {
        sample_style = sample_style.mono();
    }
    let target = target.clone();
    col()
        .key(format!("captions/preset/{}", preset.id))
        .role("radio")
        .label(preset.name)
        .help(preset.name)
        .checked(selected)
        .focusable(true)
        .grow(1.0)
        .min_w(0.0)
        .padding(6.0)
        .gap(5.0)
        .items_center()
        .radius(8.0)
        .fill(p.sunken)
        .border(
            if selected { 1.5 } else { 1.0 },
            if selected { p.bone } else { p.line },
        )
        .hover_fill(p.hover)
        .on_press(move |s: &mut S| match &target {
            StyleTarget::Global => s.set_all_caption_preset(preset),
            StyleTarget::Caption(caption) => {
                let next = pure::apply_caption_preset(caption, preset);
                write_style(s, &target, next);
            }
        })
        .child(
            el().radius(radius)
                .fill(plate)
                .border(outline_width, outline.unwrap_or_default())
                .px(8.0)
                .py(4.0)
                .child(text("Aa Hello").font(sample_style).color(ink)),
        )
        .child(
            row()
                .items_center()
                .gap(5.0)
                .child(el().size(10.0, 3.0).radius(1.5).fill(accent))
                .child(
                    text(preset.name)
                        .font(TextStyle::new(10.0, 500.0))
                        .color(if selected { p.ink } else { p.faint })
                        .truncate(),
                ),
        )
}

/// The preset gallery: two visual preview cards per row.
fn preset_cards<S: Host>(target: &StyleTarget, style: &CaptionStyle) -> El {
    let mut grid = col().w_full().gap(6.0);
    for pair in CAPTION_PRESETS.chunks(2) {
        let mut row_el = row().w_full().gap(6.0);
        for preset in pair {
            row_el = row_el.child(preset_card::<S>(target, preset, preset.matches(style)));
        }
        grid = grid.child(row_el);
    }
    col()
        .w_full()
        .gap(6.0)
        .child(crate::ui::section_label("STYLE PRESETS"))
        .child(grid)
}

fn style_controls<S: Host>(state: &S, style: &CaptionStyle, target: &StyleTarget) -> El {
    let font_style = style.clone();
    let font_target = target.clone();
    let fonts = widgets::tabs(
        state,
        "captions/font",
        FONTS,
        font_index(style.font),
        move |s, index| {
            let mut next = font_style.clone();
            next.font = font_at(index);
            write_style(s, &font_target, next);
        },
    );

    let size_style = style.clone();
    let size_target = target.clone();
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
            write_style(s, &size_target, next);
        },
    );

    let margin_style = style.clone();
    let margin_target = target.clone();
    let margin = widgets::scrub(
        state,
        "captions/margin",
        "Space from border",
        style.margin_value(),
        0.0,
        ezdit_model::MAX_EDGE_MARGIN,
        1.0,
        "px",
        move |s, value| {
            let mut next = margin_style.clone();
            next.margin = Some(value.clamp(0.0, ezdit_model::MAX_EDGE_MARGIN));
            write_style(s, &margin_target, next);
        },
    );

    let highlight_style = style.clone();
    let highlight_target = target.clone();
    let highlight = crate::ui::toggle(
        "Highlight current word",
        style.highlight_word,
        move |s: &mut S, on| {
            let mut next = highlight_style.clone();
            next.highlight_word = on;
            write_style(s, &highlight_target, next);
        },
    );

    col()
        .w_full()
        .gap(8.0)
        .child(preset_cards::<S>(target, style))
        .child(crate::ui::hairline())
        .child(crate::ui::section_label("TYPOGRAPHY"))
        .child(fonts)
        .child(size)
        .child(margin)
        .child(highlight)
}

/// The active global cell: every caption at the same anchor with no drag override.
fn global_caption_anchor(captions: &[Caption]) -> Option<usize> {
    let first = captions.first()?;
    if captions.iter().any(|caption| caption.placement().is_some()) {
        return None;
    }
    let position = pure::resolve_caption_style(first).position;
    captions
        .iter()
        .all(|caption| pure::resolve_caption_style(caption).position == position)
        .then(|| position.index9())
}

/// Builds the general captions card: actions, the global 9-point position grid, and
/// the selected caption's style.
pub fn general<S: Host>(state: &S) -> El {
    let captions = sorted_captions(state.project());
    let badge = (!captions.is_empty()).then(|| captions.len().to_string());
    // Picking a cell moves ALL captions there and clears drag overrides (one undo).
    let grid = widgets::position_grid(
        state,
        "captions/anchor",
        &ANCHOR_LABELS,
        global_caption_anchor(&captions),
        |s: &mut S, index| {
            let position = CaptionPosition::ALL9
                .get(index)
                .copied()
                .unwrap_or_default();
            s.set_all_caption_positions(position);
        },
    );

    widgets::section(state, Section::Captions, badge, None, move || {
        let mut body =
            col()
                .w_full()
                .gap(8.0)
                .child(generate_button::<S>())
                .child(widgets::action(
                    state,
                    "Add caption",
                    crate::ui::Variant::Secondary,
                    add_caption::<S>,
                ));
        if !captions.is_empty() {
            body = body
                .child(crate::ui::section_label("POSITION — ALL CAPTIONS"))
                .child(grid)
                .child(widgets::note(
                    "Applies to every caption and clears individual drags. Drag one \
                     caption on the preview to override just that one.",
                ));
        }
        // The general card edits globally: every control below writes all
        // captions plus the project default (see `set_all_caption_style`),
        // so a global pick can never leave a caption behind on an old
        // `style: Some(..)` override. With no captions yet it simply sets
        // the default the next caption will inherit.
        let global_style = pure::global_caption_style(state.project());
        body = body
            .child(crate::ui::hairline())
            .child(crate::ui::section_label("STYLE — ALL CAPTIONS"))
            .child(style_controls(state, &global_style, &StyleTarget::Global));
        if captions.is_empty() {
            body = body.child(widgets::note(
                "No captions yet. Add one at the playhead, or generate word-level captions from \
                 the timeline audio with Hex. The style above becomes the default new captions \
                 inherit.",
            ));
        }
        body
    })
}

/// Builds the contextual card for one caption.
pub fn item<S: Host>(state: &S, active: &Caption) -> El {
    let p = crate::theme::palette();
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

    let remove_id = active.id.clone();
    let remove = move |s: &mut S| {
        let mut next = s.project().captions.clone();
        next.retain(|caption| caption.id != remove_id);
        s.set_captions("Delete caption", next);
        s.ui_mut().selected_caption = None;
        s.ui_mut().caption_edit_id = None;
        s.ui_mut().close_context();
    };

    widgets::section(
        state,
        Section::Captions,
        Some(crate::shell::timecode(
            active.start,
            state.project().canvas.fps,
        )),
        None,
        move || {
            col()
                .gap(8.0)
                .child(crate::ui::section_label("TEXT"))
                .child(text_row)
                .child(widgets::pair(start, end))
                .child(style_controls(
                    state,
                    &pure::resolve_caption_style(active),
                    &StyleTarget::Caption(Box::new(active.clone())),
                ))
                .child(widgets::action(
                    state,
                    "Delete caption",
                    crate::ui::Variant::Danger,
                    remove,
                ))
        },
    )
}
