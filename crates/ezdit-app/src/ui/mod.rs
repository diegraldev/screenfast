//! The ezdit design system in Rune.
//!
//! One module of reusable primitives so every panel in the shell looks and moves the same. All
//! components are plain functions returning [`El`]; callers own their state and pass handlers.
//! Colours, radii and motion come from [`crate::theme`]. Interactions use Rune springs, so
//! hover, press and panel collapse settle natively instead of on CSS timings.
//!
//! Accessibility is part of the contract: interactive primitives set `role`, `label` and
//! `checked`, and icon-only controls always carry a label and a tooltip.
//!
//! The module is a design-system catalog: a few primitives (segmented controls, scrubbers)
//! are used by later cards before the shell needs them.

#![allow(dead_code)]

use std::cell::RefCell;

use rune::tok::TextStyle;
use rune::{Color, El, Phase, Side, Spring, Transition, col, el, icon, row, text};

use crate::icons;
use crate::theme::{metrics, motion, palette};

/// Button emphasis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// The one bone-coloured primary action.
    Primary,
    /// Neutral raised control.
    Secondary,
    /// Borderless control.
    Ghost,
    /// Destructive action.
    Danger,
}

/// Control height and type scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// 24 pt, 11 pt label.
    Sm,
    /// 30 pt, 12 pt label.
    Md,
    /// 36 pt, 13 pt label.
    Lg,
}

impl Size {
    fn metrics(self) -> (f32, f32, TextStyle) {
        match self {
            Size::Sm => (24.0, 9.0, TextStyle::new(11.0, 480.0)),
            Size::Md => (30.0, 12.0, TextStyle::new(12.0, 500.0)),
            Size::Lg => (36.0, 16.0, TextStyle::new(13.0, 520.0)),
        }
    }
}

fn variant_colors(variant: Variant) -> (Color, Color, Color, Color) {
    let p = palette();
    match variant {
        Variant::Primary => (p.bone, p.bone_ink, p.bone_hover, p.bone),
        Variant::Secondary => (p.raised, p.ink, p.hover, p.overlay),
        Variant::Ghost => (Color::default(), p.muted, p.raised, p.hover),
        Variant::Danger => (p.danger_soft, p.danger_ink, p.danger, p.danger),
    }
}

fn base_button<S: 'static>(
    variant: Variant,
    size: Size,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let (bg, _fg, hover, press) = variant_colors(variant);
    let (h, px, _) = size.metrics();
    el().role("button")
        .focusable(true)
        .h(h)
        .px(px)
        .radius(if h >= 34.0 { 9.0 } else { 7.0 })
        .items_center()
        .justify_center()
        .gap(6.0)
        .fill(bg)
        .hover_fill(hover)
        .press_fill(press)
        .press_scale(0.985)
        .motion(motion::CONTROL)
        .on_press(move |s| on_press(s))
}

/// A labelled button.
pub fn button<S: 'static>(
    label: impl Into<String>,
    variant: Variant,
    size: Size,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let label = label.into();
    let (_, fg, _, _) = variant_colors(variant);
    let (_, _, style) = size.metrics();
    base_button(variant, size, on_press)
        .label(label.clone())
        .child(text(label).font(style).color(fg).truncate())
}

/// A button with a leading icon.
pub fn button_with_icon<S: 'static>(
    glyph: &'static rune::text::Icon,
    label: impl Into<String>,
    variant: Variant,
    size: Size,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let label = label.into();
    let (_, fg, _, _) = variant_colors(variant);
    let (_, _, style) = size.metrics();
    let glyph_size = if size == Size::Sm { 13.0 } else { 15.0 };
    base_button(variant, size, on_press)
        .label(label.clone())
        .child(icon(glyph, glyph_size).color(fg))
        .child(text(label).font(style).color(fg).truncate())
}

/// An icon-only button. Always labelled for assistive technology and hover tooltips.
pub fn icon_button<S: 'static>(
    glyph: &'static rune::text::Icon,
    label: impl Into<String>,
    size: Size,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let label = label.into();
    let p = palette();
    let (h, _, _) = size.metrics();
    base_button(Variant::Ghost, size, on_press)
        .label(label.clone())
        .help(label)
        .w(h)
        .px(0.0)
        .child(icon(glyph, if h >= 34.0 { 17.0 } else { 15.0 }).color(p.muted))
}

/// A pill badge.
pub fn badge(label: impl Into<String>, tone: Color) -> El {
    row()
        .min_w(0.0)
        .h(18.0)
        .px(6.0)
        .radius(4.0)
        .items_center()
        .fill(tone.alpha(0.14))
        .child(
            text(label.into())
                .font(TextStyle::new(10.0, 560.0))
                .color(tone)
                .truncate(),
        )
}

/// A keyboard keycap.
pub fn kbd(label: impl Into<String>) -> El {
    let p = palette();
    el().h(17.0)
        .min_w(17.0)
        .px(4.0)
        .radius(3.0)
        .items_center()
        .justify_center()
        .fill(p.sunken)
        .border(1.0, p.line_strong)
        .child(
            text(label.into())
                .font(TextStyle::new(9.5, 540.0).mono())
                .color(p.faint),
        )
}

/// A 1 pt horizontal rule.
pub fn hairline() -> El {
    el().h(1.0).w_full().fill(palette().line)
}

/// An uppercase section label, as in the media and inspector headers.
pub fn section_label(label: impl Into<String>) -> El {
    text(label.into())
        .font(TextStyle::new(10.0, 600.0).tracking(0.9))
        .color(palette().faint)
        .truncate()
}

/// A switch row: toggle plus label.
pub fn toggle<S: 'static>(
    label: impl Into<String>,
    checked: bool,
    on_change: impl Fn(&mut S, bool) + 'static,
) -> El {
    let p = palette();
    let label = label.into();
    let knob = el()
        .key(format!("toggle-knob/{label}"))
        .size(14.0, 14.0)
        .radius(7.0)
        .fill(if checked { p.bone } else { p.muted })
        .motion(Spring::new(0.24, 0.14));
    // Anchor the knob to the leading edge when off and the trailing edge when on. Anchoring
    // (instead of appending a growing spacer after the knob) keeps the track's 2 pt inset on
    // both sides and makes the ON state visibly sit to the right.
    let track = row()
        .key(format!("toggle/{label}"))
        .role("switch")
        .label(label.clone())
        .checked(checked)
        .focusable(true)
        .w(32.0)
        .h(18.0)
        .padding(2.0)
        .radius(9.0)
        .fill(if checked { p.steel } else { p.raised })
        .hover_border(p.line_control)
        .motion(motion::CONTROL);
    let track = if checked {
        track.justify_end()
    } else {
        track.justify_start()
    };
    let track = track.child(knob).on_press(move |s| on_change(s, !checked));
    row().min_w(0.0).items_center().gap(8.0).child(track).child(
        text(label)
            .font(TextStyle::new(12.0, 450.0))
            .color(p.ink)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    )
}

/// A segmented control. `selected` indexes `items`.
pub fn segmented<S: 'static>(
    items: &[&'static str],
    selected: usize,
    on_select: impl Fn(&mut S, usize) + 'static,
) -> El {
    let p = palette();
    let on_select = std::rc::Rc::new(on_select);
    let mut group = row()
        .role("radiogroup")
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .padding(2.0)
        .radius(8.0)
        .fill(p.sunken)
        .border(1.0, p.line);
    for (index, label) in items.iter().enumerate() {
        let active = index == selected;
        let select = std::rc::Rc::clone(&on_select);
        group = group.child(
            el().key(format!("segment/{index}"))
                .role("radio")
                .label(*label)
                .checked(active)
                .focusable(true)
                .grow(1.0)
                .min_w(0.0)
                .h(24.0)
                .px(9.0)
                .radius(6.0)
                .items_center()
                .justify_center()
                .fill(if active { p.raised } else { Color::default() })
                .hover_fill(if active { p.raised } else { p.hover })
                .motion(motion::CONTROL)
                .on_press(move |s| select(s, index))
                .child(
                    text(*label)
                        .font(TextStyle::new(11.0, 520.0))
                        .color(if active { p.ink } else { p.faint })
                        .truncate(),
                ),
        );
    }
    group
}

thread_local! {
    /// Popups registered while a [`with_popup_layer`] build is running.
    static POPUP_LAYER: RefCell<Option<Vec<El>>> = const { RefCell::new(None) };
}

/// Restores the previous popup layer even when the view build panics.
struct PopupLayerGuard {
    previous: Option<Vec<El>>,
}

impl Drop for PopupLayerGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        POPUP_LAYER.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Builds a view and collects the anchored popups it mounts through [`popup`].
///
/// Rune paints in tree order and has no z-index, so a menu built beside its trigger is covered
/// by every later sibling. Build the window inside this helper and append the returned layer
/// after the body: the popups then paint above the whole window.
pub fn with_popup_layer<T>(build: impl FnOnce() -> T) -> (T, Vec<El>) {
    let previous = POPUP_LAYER.with(|slot| slot.borrow_mut().replace(Vec::new()));
    let guard = PopupLayerGuard { previous };
    let built = build();
    let layer = POPUP_LAYER
        .with(|slot| slot.borrow_mut().take())
        .unwrap_or_default();
    drop(guard);
    (built, layer)
}

/// Whether a [`with_popup_layer`] build is running, so a popup should be anchored and collected
/// instead of mounted in flow.
pub fn popup_layer_active() -> bool {
    POPUP_LAYER.with(|slot| slot.borrow().is_some())
}

/// Registers `element` in the active popup layer.
///
/// Returns `None` when it was collected, or the element back when no layer is active so the
/// caller can keep it inline (isolated component tests, for example).
pub fn popup(element: El) -> Option<El> {
    POPUP_LAYER.with(|slot| match slot.borrow_mut().as_mut() {
        Some(layer) => {
            layer.push(element);
            None
        }
        None => Some(element),
    })
}

/// A select field. `open` is owned by the caller (one open select per app is enough).
///
/// The popup is an anchored modal listbox: click-outside and Escape dismiss it, and each option
/// is a labelled radio.
pub fn select<S: 'static>(
    id: &'static str,
    value: &str,
    options: &[&'static str],
    open: bool,
    on_toggle: impl Fn(&mut S) + 'static,
    on_select: impl Fn(&mut S, usize) + 'static,
    on_close: fn(&mut S),
) -> El {
    let p = palette();
    let trigger = row()
        .key(id)
        .role("button")
        .label(format!("{value}, change"))
        .has_popup(rune::HasPopup::Listbox)
        .expanded(open)
        .focusable(true)
        .h(28.0)
        .px(8.0)
        .radius(6.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .fill(p.field)
        .border(1.0, if open { p.line_control } else { p.line })
        .hover_border(p.line_control)
        .motion(motion::CONTROL)
        .on_press(move |s| on_toggle(s))
        .child(
            text(value.to_string())
                .font(TextStyle::new(11.5, 460.0))
                .color(p.ink)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(icon(&icons::ChevronDown, 13.0).color(p.faint));

    let mut field = col().w_full().gap(4.0).child(trigger);
    if open {
        let on_select = std::rc::Rc::new(on_select);
        let mut menu = col()
            .key(format!("{id}/menu"))
            .role("listbox")
            .label(format!("{id} options"))
            .max_h(240.0)
            .padding(4.0)
            .gap(1.0)
            .radius(8.0)
            .fill(p.overlay)
            .border(1.0, p.line_strong)
            .shadow(8.0, 24.0, p.scrim)
            .scroll(rune::ScrollSpec::default())
            .modal(true, on_close);
        for (index, option) in options.iter().enumerate() {
            let select = std::rc::Rc::clone(&on_select);
            let active = *option == value;
            menu = menu.child(
                row()
                    .key(format!("{id}/option/{index}"))
                    .role("option")
                    .label(*option)
                    .checked(active)
                    .focusable(true)
                    .h(26.0)
                    .px(7.0)
                    .radius(5.0)
                    .items_center()
                    .gap(6.0)
                    .hover_fill(p.hover)
                    .on_press(move |s| {
                        select(s, index);
                        on_close(s);
                    })
                    .child(if active {
                        icon(&icons::Check, 12.0).color(p.steel)
                    } else {
                        el().w(12.0)
                    })
                    .child(
                        text(*option)
                            .font(TextStyle::new(11.5, 460.0))
                            .color(if active { p.ink } else { p.muted })
                            .truncate(),
                    ),
            );
        }
        if popup_layer_active() {
            // Out of flow and mounted above the window: the menu escapes the field's scroll
            // viewport and paints over every later sibling control.
            popup(
                menu.anchored_fit(id, Side::Bottom, rune::Align::Start, 4.0)
                    .min_w(180.0)
                    .max_w(280.0),
            );
        } else {
            // Isolated component (tests): keep the list in flow under its field.
            field = field.child(menu.w_full().min_w(0.0));
        }
    }
    field
}

/// A horizontal slider. Drag anywhere on the track to set the value.
pub fn slider<S: 'static>(
    id: &'static str,
    value: f32,
    min: f32,
    max: f32,
    on_change: impl Fn(&mut S, f32) + 'static,
) -> El {
    let p = palette();
    let span = (max - min).max(f32::EPSILON);
    let fraction = ((value - min) / span).clamp(0.0, 1.0);
    row()
        .key(id)
        .role("slider")
        .label(id)
        .range_value(value as f64, min as f64, max as f64)
        .range_step(0.01)
        .h(22.0)
        .w_full()
        .items_center()
        .on_drag(move |s, d, _| match d.phase {
            // `dx` is the travel since the press, so anchor it to the value at the press rather
            // than the value of the last frame.
            Phase::Down => d.data = value,
            Phase::Move => {
                let width = d.w.max(1.0);
                let next = (d.data + d.dx / width * span).clamp(min, max);
                on_change(s, next);
            }
            Phase::Up => {}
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
        )
}

/// A numeric value that scrubs when dragged horizontally. `value` is clamped to `min..=max`.
pub fn scrub_number<S: 'static>(
    id: &'static str,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    suffix: &'static str,
    on_change: impl Fn(&mut S, f64) + 'static,
) -> El {
    let p = palette();
    let shown = format!("{} {suffix}", format_number(value));
    el().key(id)
        .role("slider")
        .label(id)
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
        .on_drag(move |s, d, _| match d.phase {
            // The scratch anchors the scrub to the value at the press, since `dx` is cumulative.
            Phase::Down => d.data = value as f32,
            Phase::Move => {
                let whole = (d.dx as f64 / 4.0).round();
                let next = (d.data as f64 + whole * step).clamp(min, max);
                on_change(s, next);
            }
            Phase::Up => {}
        })
        .child(
            text(shown)
                .font(TextStyle::new(11.0, 480.0).mono())
                .color(p.ink),
        )
}

/// Trims trailing zeros so scrub values stay compact.
pub fn format_number(value: f64) -> String {
    if (value - value.round()).abs() < 0.005 {
        format!("{:.0}", value.round())
    } else {
        format!("{value:.2}")
    }
}

/// A collapsible section header with a chevron.
pub fn section_header<S: 'static>(
    id: &'static str,
    label: impl Into<String>,
    expanded: bool,
    on_toggle: impl Fn(&mut S) + 'static,
) -> El {
    let p = palette();
    let label = label.into();
    row()
        .key(id)
        .role("button")
        .label(label.clone())
        .expanded(expanded)
        .focusable(true)
        .h(30.0)
        .w_full()
        .px(8.0)
        .items_center()
        .justify_between()
        .border(1.0, p.line)
        .radius(6.0)
        .hover_fill(p.hover)
        .motion(motion::CONTROL)
        .on_press(move |s| on_toggle(s))
        .child(
            text(label)
                .font(TextStyle::new(11.0, 560.0))
                .color(p.muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(if expanded {
            icon(&icons::ChevronUp, 13.0).color(p.faint)
        } else {
            icon(&icons::ChevronDown, 13.0).color(p.faint)
        })
}

/// A label/value row for the inspector.
pub fn value_row(label: impl Into<String>, value: impl Into<String>) -> El {
    let p = palette();
    row()
        .w_full()
        .h(20.0)
        .items_center()
        .justify_between()
        .child(
            text(label.into())
                .font(TextStyle::new(11.0, 440.0))
                .color(p.faint)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(value.into())
                .font(TextStyle::new(11.0, 480.0).mono())
                .color(p.muted)
                .truncate(),
        )
}

/// A panel splitter. `vertical` is a vertical divider (drag horizontally).
///
/// `on_drag` receives the gesture phase and the travel in points since the press.
pub fn splitter<S: 'static>(
    id: &'static str,
    vertical: bool,
    on_drag: impl Fn(&mut S, Phase, f32) + 'static,
) -> El {
    let p = palette();
    let (w, h) = if vertical {
        (metrics::SPLITTER, 0.0)
    } else {
        (0.0, metrics::SPLITTER)
    };
    let mut e = el()
        .key(id)
        .role("separator")
        .label("Resize panel")
        .cursor(if vertical {
            rune::Cursor::ResizeEw
        } else {
            rune::Cursor::ResizeNs
        })
        .w(w)
        .h(h)
        .hit()
        .fill(p.line)
        .hover_fill(p.line_accent)
        .press_fill(p.steel_soft)
        .on_drag(move |s, d, _| {
            let travel = if vertical { d.dx } else { d.dy };
            on_drag(s, d.phase, travel);
        });
    if !vertical {
        e = e.w_full();
    } else {
        e = e.h_full();
    }
    e
}

/// A modal dialog. Returns `None` when closed.
///
/// The card fades and scales in with a spring; the scrim click and Escape both dismiss.
pub fn dialog<S: 'static>(
    open: bool,
    title: impl Into<String>,
    width: f32,
    body: El,
    footer: Option<El>,
    on_close: fn(&mut S),
) -> Option<El> {
    if !open {
        return None;
    }
    let p = palette();
    let title = title.into();
    let mut card = col()
        .key(format!("dialog/{title}"))
        .role("dialog")
        .label(title.clone())
        .w(width)
        .max_w(width)
        .radius(12.0)
        .fill(p.overlay)
        .border(1.0, p.line_strong)
        .shadow(18.0, 48.0, p.scrim)
        .transition(Transition::scale(0.97))
        .transition_motion(
            rune::Curve::tween(0.22, rune::Easing::EASE_OUT),
            rune::Curve::tween(0.14, rune::Easing::EASE_IN),
        )
        // Presses inside the card must not reach the scrim's dismiss handler. Rune bubbles an
        // unhandled press to the parent, so an inert handler on the card keeps clicks on padding,
        // labels and gaps from closing the dialog.
        .on_press(|_s: &mut S| ())
        .child(
            row()
                .w_full()
                .h(40.0)
                .px(14.0)
                .items_center()
                .justify_between()
                .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
                .child(
                    text(title)
                        .font(TextStyle::new(12.5, 580.0))
                        .color(p.ink)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(icon_button(&icons::Close, "Close", Size::Sm, move |s| {
                    on_close(s)
                })),
        )
        .child(
            col()
                .w_full()
                .padding(14.0)
                .gap(10.0)
                .max_h(560.0)
                .scroll(rune::ScrollSpec::default())
                .child(body),
        );
    if let Some(footer) = footer {
        card = card.child(
            row()
                .w_full()
                .h(48.0)
                .px(14.0)
                .items_center()
                .justify_end()
                .gap(8.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], p.line)
                .child(footer),
        );
    }
    Some(
        el().key("dialog-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .items_center()
            .justify_center()
            .fill(p.scrim)
            .on_press(on_close)
            .modal(true, on_close)
            .child(card),
    )
}

/// An anchored popover. Returns `None` when closed.
pub fn popover<S: 'static>(
    anchor: &'static str,
    open: bool,
    on_close: fn(&mut S),
    content: El,
) -> Option<El> {
    if !open {
        return None;
    }
    let p = palette();
    let surface = col()
        .key(format!("popover/{anchor}"))
        .anchored_fit(anchor, Side::Bottom, rune::Align::Start, 6.0)
        .min_w(220.0)
        // Wide enough for the project menu's 320 pt card (its footer buttons
        // must stay inside the surface hit area); short menus size to content.
        .max_w(340.0)
        // Bounded + scrollable so menus never run off the bottom (anchored_fit
        // flips them upward first); tall anchored cards (the project menu,
        // ~310 pt with its footer) still fit without scrolling.
        .max_h(420.0)
        .scroll(rune::ScrollSpec::default())
        .padding(6.0)
        .gap(2.0)
        .radius(9.0)
        .fill(p.overlay)
        .border(1.0, p.line_strong)
        .shadow(10.0, 28.0, p.scrim)
        .transition(Transition::scale(0.97))
        .transition_motion(
            rune::Curve::tween(0.18, rune::Easing::EASE_OUT),
            rune::Curve::tween(0.12, rune::Easing::EASE_IN),
        )
        .instant_changes()
        .modal(true, on_close)
        .child(content);
    popup(surface)
}

/// A menu row for popovers and the command palette.
pub fn menu_row<S: 'static>(
    id: String,
    glyph: &'static rune::text::Icon,
    title: impl Into<String>,
    hint: impl Into<String>,
    keys: impl Into<String>,
    active: bool,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let p = palette();
    let title = title.into();
    let hint = hint.into();
    let keys = keys.into();
    let mut row_el = row()
        .key(id)
        .role("option")
        .label(title.clone())
        .focusable(true)
        .w_full()
        .h(34.0)
        .px(8.0)
        .gap(9.0)
        .items_center()
        .radius(6.0)
        .fill(if active { p.raised } else { Color::default() })
        .hover_fill(p.hover)
        .on_press(move |s| on_press(s))
        .child(icon(glyph, 15.0).color(if active { p.steel } else { p.muted }))
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(7.0)
                .child(
                    text(title)
                        .font(TextStyle::new(12.0, 470.0))
                        .color(p.ink)
                        .truncate(),
                )
                .child(
                    text(hint)
                        .font(TextStyle::new(10.5, 420.0))
                        .color(p.faint)
                        .truncate(),
                ),
        );
    if !keys.is_empty() {
        row_el = row_el.child(kbd(keys));
    }
    row_el
}

/// A compact icon + text chip used in the timeline header.
pub fn chip<S: 'static>(
    glyph: &'static rune::text::Icon,
    label: impl Into<String>,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let p = palette();
    let label = label.into();
    row()
        .role("button")
        .label(label.clone())
        .focusable(true)
        .h(24.0)
        .px(7.0)
        .gap(5.0)
        .radius(6.0)
        .items_center()
        .fill(Color::default())
        .hover_fill(p.raised)
        .motion(motion::CONTROL)
        .on_press(move |s| on_press(s))
        .child(icon(glyph, 13.0).color(p.faint))
        .child(
            text(label)
                .font(TextStyle::new(10.5, 500.0))
                .color(p.faint)
                .truncate(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Cx, Env, Runtime};

    struct Harness;

    fn view(_: &Harness, _: &mut Cx<Harness>) -> El {
        col()
            .padding(10.0)
            .gap(8.0)
            .child(toggle("On", true, |_: &mut Harness, _| {}))
            .child(toggle("Off", false, |_: &mut Harness, _| {}))
    }

    fn centre(rt: &Runtime<Harness>, key: &str) -> (f32, f32) {
        rt.find(key).unwrap_or_else(|| panic!("{key} is laid out"))
    }

    #[derive(Default)]
    struct SelectHarness {
        open: bool,
        chosen: usize,
    }

    fn select_view(state: &SelectHarness, _: &mut Cx<SelectHarness>) -> El {
        col()
            .w_full()
            .h(160.0)
            .scroll(rune::ScrollSpec::default())
            .child(select(
                "ui/select",
                "One",
                &["One", "Two"],
                state.open,
                |s: &mut SelectHarness| s.open = !s.open,
                |s: &mut SelectHarness, index| s.chosen = index,
                |s: &mut SelectHarness| s.open = false,
            ))
    }

    #[test]
    fn select_menu_stays_visible_inside_a_scroll_viewport() {
        let mut rt = Runtime::new(
            SelectHarness {
                open: true,
                chosen: 0,
            },
            select_view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find("ui/select/menu").is_some(), "the listbox mounts");
        let (x, y) = rt
            .find("ui/select/option/1")
            .expect("the second option is laid out");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.05);
        assert_eq!(rt.state.chosen, 1, "the option is clickable");
        assert!(!rt.state.open, "picking closes the list");
    }

    fn layered_select_view(state: &SelectHarness, _: &mut Cx<SelectHarness>) -> El {
        let (mut root, popups) = with_popup_layer(|| {
            col().w_full().h(160.0).child(select(
                "ui/select",
                "One",
                &["One", "Two"],
                state.open,
                |s: &mut SelectHarness| s.open = !s.open,
                |s: &mut SelectHarness, index| s.chosen = index,
                |s: &mut SelectHarness| s.open = false,
            ))
        });
        for popup in popups {
            root = root.child(popup);
        }
        root
    }

    #[test]
    fn select_menu_is_clickable_when_mounted_in_the_popup_layer() {
        let mut rt = Runtime::new(
            SelectHarness {
                open: true,
                chosen: 0,
            },
            layered_select_view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find("ui/select/menu").is_some(), "the listbox mounts");
        let (x, y) = rt
            .find("ui/select/option/1")
            .expect("the second option is laid out");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.05);
        assert_eq!(rt.state.chosen, 1, "the option is clickable");
        assert!(!rt.state.open, "picking closes the list");
    }

    #[test]
    fn popup_layer_collects_while_active_and_falls_back_inline() {
        assert!(!popup_layer_active());
        assert!(
            popup(el().key("inline")).is_some(),
            "without a layer the popup stays inline"
        );
        let ((), layer) = with_popup_layer(|| {
            assert!(popup_layer_active());
            assert!(
                popup(el().key("layered")).is_none(),
                "with a layer the popup is collected"
            );
        });
        assert_eq!(layer.len(), 1);
        assert!(!popup_layer_active(), "the layer is scoped to the build");
    }

    #[test]
    fn toggle_knob_sits_right_when_on_and_left_when_off() {
        let mut rt = Runtime::new(Harness, view, (160.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (on_track, _) = centre(&rt, "toggle/On");
        let (on_knob, _) = centre(&rt, "toggle-knob/On");
        let (off_track, _) = centre(&rt, "toggle/Off");
        let (off_knob, _) = centre(&rt, "toggle-knob/Off");
        // Track centre is 16 pt from either edge; the 14 pt knob sits 7 pt inside the 2 pt
        // inset, so ~+7/-7 around the centre.
        assert!(
            on_knob > on_track + 4.0,
            "checked knob must sit on the trailing half (knob {on_knob}, track {on_track})"
        );
        assert!(
            off_knob < off_track - 4.0,
            "unchecked knob must sit on the leading half (knob {off_knob}, track {off_track})"
        );
        assert!(
            on_knob - off_knob > 10.0,
            "the knob visibly travels between states"
        );
    }
}
