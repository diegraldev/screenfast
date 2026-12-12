//! Toasts: short, actionable status messages above the status bar.
//!
//! Every toast carries a tone, a one-line title and an optional sentence of guidance. Errors are
//! sticky for longer and never disappear silently; the shell also logs them with `tracing`.

use rune::tok::TextStyle;
use rune::{Color, El, Transition, col, el, icon, row, text};

use crate::icons;
use crate::theme::palette;
use crate::ui::{self, Size};

/// Toast severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Neutral information.
    Info,
    /// Something worked.
    Success,
    /// Something needs attention.
    Warning,
    /// Something failed.
    Error,
}

impl Tone {
    fn color(self) -> Color {
        let p = palette();
        match self {
            Tone::Info => p.info,
            Tone::Success => p.success,
            Tone::Warning => p.warning,
            Tone::Error => p.danger_ink,
        }
    }

    fn glyph(self) -> &'static rune::Icon {
        match self {
            Tone::Info => &icons::Help,
            Tone::Success => &icons::Check,
            Tone::Warning | Tone::Error => &icons::Warning,
        }
    }
}

/// One visible toast.
#[derive(Clone, Debug)]
pub struct Toast {
    /// Stable id for dismissal.
    pub id: u64,
    /// Severity.
    pub tone: Tone,
    /// One-line title.
    pub title: String,
    /// Optional guidance.
    pub body: Option<String>,
    /// Clock time the toast appeared, in seconds.
    pub created: f64,
    /// Seconds it stays on screen.
    pub ttl: f64,
}

/// The toast stack.
#[derive(Default)]
pub struct Toasts {
    items: Vec<Toast>,
    next: u64,
}

impl Toasts {
    fn push(&mut self, tone: Tone, title: impl Into<String>, body: Option<String>, now: f64) {
        self.next += 1;
        let ttl = if tone == Tone::Error { 8.0 } else { 4.5 };
        self.items.push(Toast {
            id: self.next,
            tone,
            title: title.into(),
            body,
            created: now,
            ttl,
        });
        if self.items.len() > 4 {
            self.items.remove(0);
        }
    }

    /// Shows an informational toast.
    pub fn info(&mut self, title: impl Into<String>, body: Option<String>, now: f64) {
        self.push(Tone::Info, title, body, now);
    }

    /// Shows a success toast.
    pub fn success(&mut self, title: impl Into<String>, body: Option<String>, now: f64) {
        self.push(Tone::Success, title, body, now);
    }

    /// Shows a warning toast.
    pub fn warning(&mut self, title: impl Into<String>, body: Option<String>, now: f64) {
        self.push(Tone::Warning, title, body, now);
    }

    /// Shows an error toast.
    pub fn error(&mut self, title: impl Into<String>, body: Option<String>, now: f64) {
        self.push(Tone::Error, title, body, now);
    }

    /// Removes a toast by id.
    pub fn dismiss(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|toast| toast.id != id);
        self.items.len() != before
    }

    /// Drops expired toasts. Returns `true` when the visible set changed.
    pub fn tick(&mut self, now: f64) -> bool {
        let before = self.items.len();
        self.items.retain(|toast| now - toast.created < toast.ttl);
        self.items.len() != before
    }

    /// Number of visible toasts.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no toasts are visible.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Renders the stack pinned above the bottom status area. `None` when
    /// there is nothing to show.
    pub fn view<S: 'static>(&self, on_dismiss: fn(&mut S, u64)) -> Option<El> {
        self.stack(on_dismiss)
            .map(|stack| stack.pin(None, None, Some(12.0), Some(metrics_bottom())))
    }

    /// Renders the unpinned stack, for stacking under other bottom-right
    /// cards (the YouTube floating progress card) in one pinned column.
    /// `None` when there is nothing to show.
    pub fn stack<S: 'static>(&self, on_dismiss: fn(&mut S, u64)) -> Option<El> {
        if self.items.is_empty() {
            return None;
        }
        let p = palette();
        let mut stack = col().key("toasts").w(340.0).gap(8.0).items_end();
        for toast in &self.items {
            let tone = toast.tone;
            let mut card = row()
                .key(format!("toast/{}", toast.id))
                .role("status")
                .label(toast.title.clone())
                .w_full()
                .padding(10.0)
                .gap(9.0)
                .radius(9.0)
                .fill(p.overlay)
                .border(1.0, tone.color().alpha(0.32))
                .shadow(8.0, 20.0, p.scrim)
                .motion(crate::theme::motion::OVERLAY)
                .transition(Transition::scale(0.96))
                .transition_motion(
                    rune::Curve::tween(0.24, rune::Easing::EASE_OUT),
                    rune::Curve::tween(0.14, rune::Easing::EASE_IN),
                )
                .child(
                    el().mt(1.0)
                        .size(18.0, 18.0)
                        .radius(9.0)
                        .items_center()
                        .justify_center()
                        .fill(tone.color().alpha(0.14))
                        .child(icon(tone.glyph(), 12.0).color(tone.color())),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(toast.title.clone())
                                .font(TextStyle::new(11.5, 560.0))
                                .color(p.ink)
                                .wrap(),
                        )
                        .children(toast.body.as_ref().map(|body| {
                            text(body.clone())
                                .font(TextStyle::new(11.0, 420.0))
                                .color(p.muted)
                                .wrap()
                        })),
                );
            let id = toast.id;
            card = card.child(ui::icon_button(
                &icons::Close,
                "Dismiss",
                Size::Sm,
                move |s| on_dismiss(s, id),
            ));
            stack = stack.child(card);
        }
        Some(stack)
    }
}

/// Left over the 24 pt status bar.
fn metrics_bottom() -> f32 {
    crate::theme::metrics::STATUS_H + 10.0
}
