//! The offline model status card used by captions and, later, the inspector.
//!
//! Presentational: the cache and installer live outside the card, so callers pass a
//! [`ModelStatus`] snapshot plus install progress and receive three intents.

use rune::tok::TextStyle;
use rune::{Color, El, col, el, icon, row, text};

use crate::theme::palette;
use crate::ui::{self, Size, Variant};

use super::common;
use super::common::keyed;

/// Cache state for a downloadable model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelState {
    /// The cache is still being inspected.
    Checking,
    /// No files are cached.
    Missing,
    /// Some files are cached but the install is incomplete.
    Partial,
    /// Every required file is cached and verified.
    Ready,
    /// The platform cannot store the model offline.
    Unsupported,
}

impl ModelState {
    /// Badge text.
    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking",
            Self::Missing => "Not installed",
            Self::Partial => "Incomplete",
            Self::Ready => "Ready",
            Self::Unsupported => "Unsupported",
        }
    }

    /// Badge tone.
    pub fn tone(self) -> Color {
        let p = palette();
        match self {
            Self::Checking => p.faint,
            Self::Missing => p.muted,
            Self::Partial => p.warning,
            Self::Ready => p.success,
            Self::Unsupported => p.danger,
        }
    }
}

/// A snapshot of the model cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelStatus {
    /// Cache state.
    pub state: ModelState,
    /// Bytes already cached.
    pub cached_bytes: u64,
    /// Bytes needed for a full install.
    pub total_bytes: u64,
    /// Files already cached.
    pub files_cached: usize,
    /// Files in a full install.
    pub files_total: usize,
}

impl ModelStatus {
    /// A ready install of `bytes`.
    pub fn ready(bytes: u64) -> Self {
        Self {
            state: ModelState::Ready,
            cached_bytes: bytes,
            total_bytes: bytes,
            files_cached: 5,
            files_total: 5,
        }
    }

    /// A missing install that needs `bytes` downloaded.
    pub fn missing(bytes: u64) -> Self {
        Self {
            state: ModelState::Missing,
            cached_bytes: 0,
            total_bytes: bytes,
            files_cached: 0,
            files_total: 5,
        }
    }

    /// The user-facing detail line.
    pub fn detail(self) -> String {
        match self.state {
            ModelState::Checking => String::from("Checking the offline model cache…"),
            ModelState::Ready => format!(
                "Ready offline · {} cached on this device.",
                common::bytes(self.cached_bytes)
            ),
            ModelState::Partial => format!(
                "{} of {} files cached ({} of {}).",
                self.files_cached,
                self.files_total,
                common::bytes(self.cached_bytes),
                common::bytes(self.total_bytes)
            ),
            ModelState::Unsupported => {
                String::from("This platform cannot store the model offline.")
            }
            ModelState::Missing => format!(
                "{} one-time download, then works offline.",
                common::bytes(self.total_bytes)
            ),
        }
    }
}

/// A download in flight.
#[derive(Clone, Debug, PartialEq)]
pub struct InstallProgress {
    /// Aggregate fraction, `0..=1`.
    pub ratio: f64,
    /// Bytes downloaded.
    pub loaded: u64,
    /// Total bytes; zero when unknown.
    pub total: u64,
    /// Current file or step.
    pub message: String,
}

/// Renders the model card.
#[allow(clippy::too_many_arguments)]
///
/// `on_install` downloads or verifies, `on_cancel` aborts a download, `on_clear` deletes the
/// cache. All three are ignored while `busy`.
pub fn model_status_card<S: 'static>(
    label: &str,
    variant: &str,
    status: Option<ModelStatus>,
    progress: Option<&InstallProgress>,
    error: Option<&str>,
    busy: bool,
    on_install: impl Fn(&mut S) + Clone + 'static,
    on_cancel: impl Fn(&mut S) + Clone + 'static,
    on_clear: impl Fn(&mut S) + Clone + 'static,
) -> El {
    let p = palette();
    let downloading = progress.is_some();
    let state = status.map_or(ModelState::Checking, |status| status.state);
    let badge = if downloading {
        "Downloading"
    } else {
        state.label()
    };
    let tone = if downloading { p.info } else { state.tone() };
    let percent = progress.map_or(0, |progress| (progress.ratio * 100.0).round() as u32);

    let mut header = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(
            el().size(38.0, 38.0)
                .radius(6.0)
                .fill(p.panel)
                .border(1.0, p.line_strong)
                .items_center()
                .justify_center()
                .child(icon(&crate::icons::Layers, 16.0).color(p.muted)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(
                            text(label.to_string())
                                .font(TextStyle::new(11.5, 520.0))
                                .color(p.ink)
                                .truncate(),
                        )
                        .child(ui::badge(badge, tone)),
                )
                .child(
                    text(status.map_or_else(
                        || String::from("Checking the offline model cache…"),
                        ModelStatus::detail,
                    ))
                    .font(TextStyle::new(10.0, 430.0))
                    .color(p.faint)
                    .wrap(),
                ),
        );

    if state == ModelState::Ready && !downloading && !busy {
        let install = on_install.clone();
        header = header.child(keyed(
            "model/install",
            ui::button("Verify", Variant::Ghost, Size::Sm, move |s| {
                install(s);
            }),
        ));
    }

    let mut card = col()
        .key("model/status")
        .role("group")
        .label(label.to_string())
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(6.0)
        .fill(p.surface)
        .border(1.0, p.line)
        .child(header)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(icon(&crate::icons::Gauge, 12.0).color(p.faint))
                .child(
                    text(variant.to_string())
                        .font(TextStyle::new(10.0, 430.0))
                        .color(p.faint)
                        .truncate(),
                ),
        );

    if let Some(progress) = progress {
        let cancel = on_cancel.clone();
        card = card.child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            text(progress.message.clone())
                                .font(TextStyle::new(10.0, 430.0))
                                .color(p.muted)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(if progress.total > 0 {
                                format!(
                                    "{} / {}",
                                    common::bytes(progress.loaded),
                                    common::bytes(progress.total)
                                )
                            } else {
                                common::bytes(progress.loaded)
                            })
                            .font(TextStyle::new(10.0, 450.0).mono())
                            .color(p.ink),
                        ),
                )
                .child(common::progress_bar(
                    "model/progress",
                    "Model download progress",
                    progress.ratio,
                ))
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            text(format!("{percent}%"))
                                .font(TextStyle::new(10.0, 450.0).mono())
                                .color(p.faint),
                        )
                        .child(keyed(
                            "model/cancel",
                            ui::button("Cancel download", Variant::Ghost, Size::Sm, move |s| {
                                cancel(s);
                            }),
                        )),
                ),
        );
    } else if let Some(status) = status
        && status.state != ModelState::Checking
        && !busy
    {
        let clear = on_clear.clone();
        card = card.child(row().w_full().justify_end().child(keyed(
            "model/clear",
            ui::button("Clear cache", Variant::Ghost, Size::Sm, move |s| {
                clear(s);
            }),
        )));
    }

    if let Some(error) = error
        && !downloading
    {
        card = card.child(common::alert(error.to_string(), p.danger));
    }

    card
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_lines_describe_each_state() {
        assert!(
            ModelStatus::ready(1_000_000)
                .detail()
                .contains("Ready offline")
        );
        assert!(
            ModelStatus::missing(2_000_000)
                .detail()
                .contains("one-time download")
        );
        let partial = ModelStatus {
            state: ModelState::Partial,
            cached_bytes: 500,
            total_bytes: 1000,
            files_cached: 2,
            files_total: 5,
        };
        let detail = partial.detail();
        assert!(detail.contains("2 of 5 files"), "{detail}");
    }
}
