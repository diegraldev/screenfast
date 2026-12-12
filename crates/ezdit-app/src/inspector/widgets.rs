//! Inspector-only widgets.
//!
//! These build on the design system in [`crate::ui`] but add the two things the inspector needs
//! from its controls: gesture boundaries (so one continuous drag is one undo entry) and compact
//! label/value rows. Visual style still comes from [`crate::theme`], so the panel matches the
//! rest of the shell.

use std::rc::Rc;

use rune::tok::TextStyle;
use rune::{El, Phase, Transition, col, el, icon, row, text};

use crate::theme::{motion, palette};
use crate::ui::{self, Size};

use super::{Host, Section};

/// A header reset action: a label and the edit it performs.
pub type ResetAction<S> = Box<dyn Fn(&mut S)>;

/// One colour choice for [`colors`].
pub struct Swatch {
    /// Hex value written to the document.
    pub hex: &'static str,
    /// Accessible name.
    pub name: &'static str,
}

/// A collapsible card section with a spring-opened body.
pub fn section<S: Host>(
    state: &S,
    section: Section,
    badge: Option<String>,
    reset: Option<(&'static str, ResetAction<S>)>,
    body: impl FnOnce() -> El,
) -> El {
    let p = palette();
    let open = state.ui().is_open(section);
    let title = section.title();
    let key = format!("section/{}", section.key());

    let mut toggle = row()
        .key(key.clone())
        .role("button")
        .label(title)
        .expanded(open)
        .focusable(true)
        .grow(1.0)
        .min_w(0.0)
        .h(30.0)
        .px(8.0)
        .gap(7.0)
        .radius(7.0)
        .items_center()
        .hover_fill(p.hover)
        .motion(motion::CONTROL)
        .on_press(move |s: &mut S| s.ui_mut().toggle(section))
        .child(icon(section.glyph(), 13.0).color(p.ghost))
        .child(
            text(title)
                .font(TextStyle::new(10.0, 600.0).tracking(0.8))
                .color(p.faint)
                .truncate(),
        );
    if let Some(badge) = badge {
        toggle = toggle.child(ui::badge(badge, p.steel));
    }
    toggle = toggle.child(el().grow(1.0)).child(
        if open {
            icon(&crate::icons::ChevronUp, 13.0)
        } else {
            icon(&crate::icons::ChevronDown, 13.0)
        }
        .color(p.faint),
    );

    let mut header = row().w_full().items_center().gap(2.0).child(toggle);
    if let Some((label, action)) = reset {
        header = header.child(ui::icon_button(
            &crate::icons::Undo,
            label,
            Size::Sm,
            move |s: &mut S| action(s),
        ));
    }

    let mut card = col()
        .w_full()
        .radius(8.0)
        .fill(p.panel_raised)
        .border(1.0, p.line)
        .child(header);
    if open {
        card = card.child(
            col()
                .w_full()
                .padding(9.0)
                .gap(9.0)
                .transition(Transition::offset(0.0, -6.0).combined(Transition::opacity()))
                .child(body()),
        );
    }
    card
}

/// A label plus a horizontally scrubbable number. The whole drag is one undo entry.
#[allow(clippy::too_many_arguments)]
pub fn scrub<S: Host>(
    _state: &S,
    id: impl Into<String>,
    label: &'static str,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    suffix: &'static str,
    set: impl Fn(&mut S, f64) + 'static,
) -> El {
    let p = palette();
    let key = id.into();
    let shown = if suffix.is_empty() {
        ui::format_number(value)
    } else {
        format!("{} {suffix}", ui::format_number(value))
    };
    row()
        .w_full()
        .h(26.0)
        .items_center()
        .gap(6.0)
        .child(
            text(label)
                .font(TextStyle::new(10.5, 440.0))
                .color(p.faint)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            el().key(key)
                .role("slider")
                .label(label)
                .range_value(value, min, max)
                .range_step(step)
                .h(24.0)
                .px(7.0)
                .radius(5.0)
                .items_center()
                .justify_center()
                .fill(p.field)
                .border(1.0, p.line)
                .hover_border(p.line_control)
                .motion(motion::CONTROL)
                .cursor(rune::Cursor::ResizeEw)
                .on_drag(move |s: &mut S, d, _| match d.phase {
                    // `dx` is cumulative; anchor to the value at the press.
                    Phase::Down => {
                        d.data = value as f32;
                        s.begin_gesture(label);
                    }
                    Phase::Move => {
                        let whole = (d.dx as f64 / 4.0).round();
                        let next = (d.data as f64 + whole * step).max(min).min(max);
                        set(s, next);
                    }
                    Phase::Up => s.end_gesture(),
                })
                .child(
                    text(shown)
                        .font(TextStyle::new(10.5, 480.0).mono())
                        .color(p.ink),
                ),
        )
}

/// A labelled slider with a value readout. Drags open and close one transaction.
#[allow(clippy::too_many_arguments)]
pub fn slider<S: Host>(
    _state: &S,
    id: impl Into<String>,
    label: &'static str,
    value: f32,
    min: f32,
    max: f32,
    suffix: &'static str,
    disabled: bool,
    set: impl Fn(&mut S, f32) + 'static,
) -> El {
    let p = palette();
    let key = id.into();
    let span = (max - min).max(f32::EPSILON);
    let fraction = ((value - min) / span).clamp(0.0, 1.0);
    let shown = if suffix == "%" {
        format!("{:.0}{suffix}", value)
    } else {
        format!("{}{suffix}", ui::format_number(value as f64))
    };
    col()
        .w_full()
        .gap(3.0)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(text(label).font(TextStyle::new(10.5, 440.0)).color(p.faint))
                .child(
                    text(shown)
                        .font(TextStyle::new(10.0, 460.0).mono())
                        .color(p.muted),
                ),
        )
        .child(
            row()
                .key(key)
                .role("slider")
                .label(label)
                .range_value(value as f64, min as f64, max as f64)
                .range_step(0.01)
                .h(20.0)
                .w_full()
                .items_center()
                .disabled(disabled)
                .opacity(if disabled { 0.4 } else { 1.0 })
                .on_drag(move |s: &mut S, d, _| match d.phase {
                    Phase::Down => {
                        d.data = value;
                        s.begin_gesture(label);
                    }
                    Phase::Move => {
                        let width = d.w.max(1.0);
                        let next = (d.data + d.dx / width * span).clamp(min, max);
                        set(s, next);
                    }
                    Phase::Up => s.end_gesture(),
                })
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .child(el().w_frac(fraction).h(3.0).radius(2.0).fill(p.steel))
                        .child(
                            el().size(11.0, 11.0)
                                .radius(6.0)
                                .fill(p.bone)
                                .border(1.0, p.steel_ink),
                        )
                        .child(el().grow(1.0).h(3.0).radius(2.0).fill(p.raised)),
                ),
        )
}

/// Two controls side by side, each taking half the row.
pub fn pair(left: El, right: El) -> El {
    row()
        .w_full()
        .gap(8.0)
        .items_start()
        .child(col().grow(1.0).min_w(0.0).child(left))
        .child(col().grow(1.0).min_w(0.0).child(right))
}

/// A compact segmented control with namespaced keys.
pub fn tabs<S: Host>(
    _state: &S,
    namespace: &'static str,
    items: &'static [(&'static str, &'static str)],
    selected: usize,
    on_select: impl Fn(&mut S, usize) + 'static,
) -> El {
    let p = palette();
    let on_select = Rc::new(on_select);
    let mut group = row()
        .role("radiogroup")
        .gap(2.0)
        .padding(2.0)
        .radius(8.0)
        .fill(p.sunken)
        .border(1.0, p.line);
    for (index, (_, label)) in items.iter().enumerate() {
        let active = index == selected;
        let select = Rc::clone(&on_select);
        group = group.child(
            el().key(format!("{namespace}/{index}"))
                .role("radio")
                .label(*label)
                .checked(active)
                .focusable(true)
                .h(24.0)
                .px(8.0)
                .radius(6.0)
                .items_center()
                .justify_center()
                .fill(if active { p.raised } else { Default::default() })
                .hover_fill(if active { p.raised } else { p.hover })
                .motion(motion::CONTROL)
                .on_press(move |s: &mut S| select(s, index))
                .child(
                    text(*label)
                        .font(TextStyle::new(10.5, 510.0))
                        .color(if active { p.ink } else { p.faint }),
                ),
        );
    }
    group
}

/// A visual 3×3 (9-point) position grid: TL TC TR / ML C MR / BL BC BR.
///
/// `labels` are the nine accessible names in reading order; `selected` is the active
/// cell index, if any (e.g. when per-item drag overrides mean no single global cell
/// is in effect). Keys are `{namespace}/{index}` with index `0..9` in reading order.
pub fn position_grid<S: Host>(
    _state: &S,
    namespace: &'static str,
    labels: &[&'static str; 9],
    selected: Option<usize>,
    on_select: impl Fn(&mut S, usize) + 'static,
) -> El {
    let p = palette();
    let on_select = Rc::new(on_select);
    let mut grid = col().w_full().gap(2.0);
    for row_index in 0..3 {
        let mut row_el = row().w_full().gap(2.0);
        for col_index in 0..3 {
            let index = row_index * 3 + col_index;
            let active = selected == Some(index);
            let select = Rc::clone(&on_select);
            row_el = row_el.child(
                el().key(format!("{namespace}/{index}"))
                    .role("radio")
                    .label(labels[index])
                    .checked(active)
                    .focusable(true)
                    .grow(1.0)
                    .h(24.0)
                    .radius(6.0)
                    .items_center()
                    .justify_center()
                    .fill(if active { p.steel_soft } else { p.sunken })
                    .border(1.0, if active { p.steel.alpha(0.4) } else { p.line })
                    .hover_fill(if active { p.steel_soft } else { p.hover })
                    .motion(motion::CONTROL)
                    .on_press(move |s: &mut S| select(s, index))
                    .child(el().size(7.0, 7.0).radius(3.5).fill(if active {
                        p.steel_bright
                    } else {
                        p.faint
                    })),
            );
        }
        grid = grid.child(row_el);
    }
    grid
}

/// An anchored select bound to the inspector's single open popup.
pub fn select<S: Host>(
    state: &S,
    id: &'static str,
    value: usize,
    options: &[&'static str],
    on_select: impl Fn(&mut S, usize) + 'static,
) -> El {
    let open = state.ui().open_select == Some(id);
    let current = options.get(value).copied().unwrap_or_default();
    ui::select(
        id,
        current,
        options,
        open,
        |s: &mut S| {
            let open = s.ui().open_select == Some(id);
            s.ui_mut().open_select = if open { None } else { Some(id) };
        },
        on_select,
        close_select::<S>,
    )
}

fn close_select<S: Host>(state: &mut S) {
    state.ui_mut().open_select = None;
}

/// A row of colour swatches. The active swatch gets a bone ring.
pub fn colors<S: Host>(
    _state: &S,
    id: &'static str,
    label: &'static str,
    value: &str,
    options: &'static [Swatch],
    set: impl Fn(&mut S, &'static str) + 'static,
) -> El {
    let p = palette();
    let set = Rc::new(set);
    let mut row_el = row().w_full().gap(4.0).items_center();
    for swatch in options {
        let apply = Rc::clone(&set);
        let active = swatch.hex.eq_ignore_ascii_case(value);
        let fill = rune::color::hex(swatch.hex).unwrap_or_default();
        row_el = row_el.child(
            el().key(format!("{id}/{}", swatch.hex))
                .role("radio")
                .label(swatch.name)
                .checked(active)
                .focusable(true)
                .size(20.0, 20.0)
                .radius(5.0)
                .fill(fill)
                .border(
                    if active { 1.5 } else { 1.0 },
                    if active { p.bone } else { p.line_strong },
                )
                .hover_border(p.bone)
                .on_press(move |s: &mut S| apply(s, swatch.hex)),
        );
    }
    row_el = row_el.child(
        text(value.to_owned())
            .font(TextStyle::new(9.5, 440.0).mono())
            .color(p.ghost)
            .truncate(),
    );
    col()
        .w_full()
        .gap(4.0)
        .child(text(label).font(TextStyle::new(10.5, 440.0)).color(p.faint))
        .child(row_el)
}

/// Parses a `#rrggbb` hex colour into RGB channels (black when malformed).
fn parse_hex_rgb(hex: &str) -> [u8; 3] {
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return [0, 0, 0];
    }
    let mut rgb = [0_u8; 3];
    for (channel, pair) in rgb.iter_mut().zip(hex.as_bytes().chunks(2)) {
        let pair = std::str::from_utf8(pair).unwrap_or_default();
        *channel = u8::from_str_radix(pair, 16).unwrap_or_default();
    }
    rgb
}

/// A colour editor: current swatch + `#rrggbb` readout, then one scrubbable
/// `R`/`G`/`B` slider (0–255) per channel. Each channel drag is one gesture
/// (one undo entry) via [`scrub`]; `set` receives the full RGB triple.
pub fn rgb<S: Host>(
    state: &S,
    id: &'static str,
    label: &'static str,
    value: &str,
    set: impl Fn(&mut S, [u8; 3]) + 'static,
) -> El {
    let p = palette();
    let set = Rc::new(set);
    let [r, g, b] = parse_hex_rgb(value);
    let hex = format!("#{r:02x}{g:02x}{b:02x}");
    let swatch = rune::color::hex(&hex).unwrap_or_default();
    let mut group = col().w_full().gap(4.0).child(
        row()
            .w_full()
            .items_center()
            .gap(6.0)
            .child(
                text(label)
                    .font(TextStyle::new(10.5, 440.0))
                    .color(p.faint)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                el().size(26.0, 14.0)
                    .radius(3.0)
                    .fill(swatch)
                    .border(1.0, p.line_strong),
            )
            .child(
                text(hex)
                    .font(TextStyle::new(9.5, 440.0).mono())
                    .color(p.ghost)
                    .truncate(),
            ),
    );
    for (channel, name) in [(r, "R"), (g, "G"), (b, "B")] {
        let index = match name {
            "R" => 0,
            "G" => 1,
            _ => 2,
        };
        let apply = Rc::clone(&set);
        let base = [r, g, b];
        group = group.child(scrub(
            state,
            format!("{id}/{}", name.to_lowercase()),
            name,
            f64::from(channel),
            0.0,
            255.0,
            1.0,
            "",
            move |s: &mut S, next| {
                let mut rgb = base;
                rgb[index] = next.round().clamp(0.0, 255.0) as u8;
                apply(s, rgb);
            },
        ));
    }
    group
}

/// A small informational note.
pub fn note(message: impl Into<String>) -> El {
    let p = palette();
    el().w_full()
        .padding(7.0)
        .radius(5.0)
        .fill(p.sunken)
        .border(1.0, p.line)
        .child(
            text(message.into())
                .font(TextStyle::new(10.0, 420.0))
                .color(p.faint),
        )
}

/// A label/value readout row.
pub fn value(label: &'static str, value: impl Into<String>) -> El {
    ui::value_row(label, value)
}

/// A stat tile used by the canvas overview.
pub fn stat(label: &'static str, value: impl Into<String>) -> El {
    let p = palette();
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .padding(6.0)
        .radius(5.0)
        .fill(p.sunken)
        .border(1.0, p.line)
        .child(
            text(label)
                .font(TextStyle::new(9.0, 600.0).tracking(0.7))
                .color(p.faint),
        )
        .child(
            text(value.into())
                .font(TextStyle::new(10.5, 480.0).mono())
                .color(p.ink)
                .truncate(),
        )
}

/// A full-width primary/secondary action.
pub fn action<S: Host>(
    _state: &S,
    label: &'static str,
    variant: crate::ui::Variant,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    ui::button(label, variant, Size::Sm, on_press)
        .key(format!("action/{label}"))
        .w_full()
}
