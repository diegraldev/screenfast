//! The media bin panel: header, filter tabs, asset grid, empty drop zone, selected footer and
//! the relink-missing dialog.
//!
//! The panel is a pure function of [`MediaLibrary`]. It never opens a file dialog or touches
//! disk: the import button and relink chooser set request flags that the app's IO worker drains
//! on its next poll. That keeps the UI thread free of blocking calls and makes every surface
//! testable in Rune's headless runtime.

use rune::tok::TextStyle;
use rune::{El, Phase, SurfaceFit, col, el, icon, row, text};

use ezdit_model::{AssetId, MediaKind};

use crate::icons;
use crate::theme::{metrics, motion, palette};
use crate::ui::{self, Size, Variant};

use super::library::{BinAsset, Filter, LibraryStatus, MediaLibrary};

/// State the media panel renders from.
pub trait MediaHost: 'static {
    /// Borrows the media library.
    fn media(&self) -> &MediaLibrary;

    /// Mutably borrows the media library.
    fn media_mut(&mut self) -> &mut MediaLibrary;

    /// Closes the relink dialog.
    fn close_relink(&mut self);

    /// Opens the YouTube import dialog.
    ///
    /// Default is a no-op for scratch hosts; the app overrides it to mount the dialog.
    fn open_youtube_import(&mut self) {}

    /// Places the selected asset on the timeline (the shell's one-undo insert).
    ///
    /// Default is a no-op for scratch hosts; the app overrides it.
    fn insert_selected_media(&mut self) {}

    /// Places one specific asset on the timeline, with a single undo entry.
    ///
    /// The default selects the card and reuses [`Self::insert_selected_media`], so the shell's
    /// existing insert path (and its "already on the timeline" guard) stays authoritative.
    fn insert_media(&mut self, id: &AssetId) {
        self.media_mut().select(Some(id.clone()));
        self.insert_selected_media();
    }

    /// Deletes one specific asset, with any clips that referenced it.
    ///
    /// The default selects the card and reuses [`Self::delete_selected_media`]. Scratch hosts
    /// only drop the card; the shell overrides this to remove the project asset and its clips
    /// in one undo entry.
    fn delete_media(&mut self, id: &AssetId) {
        self.media_mut().select(Some(id.clone()));
        self.delete_selected_media();
    }

    /// Deletes the selected asset, with any clips that referenced it.
    ///
    /// Scratch hosts only drop the card; the shell overrides this to remove the
    /// project asset and its clips in one undo entry.
    fn delete_selected_media(&mut self) {
        if let Some(id) = self.media().selected.clone() {
            self.media_mut().remove(&id);
        }
    }
}

/// A Rune element key safe for asset ids that may contain path separators.
#[must_use]
pub fn asset_key(id: &str) -> String {
    id.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

fn glyph_for(kind: MediaKind) -> &'static rune::text::Icon {
    match kind {
        MediaKind::Video => &icons::Film,
        MediaKind::Image => &icons::Image,
        MediaKind::Audio => &icons::Music,
    }
}

fn kind_label(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Video => "Video",
        MediaKind::Image => "Image",
        MediaKind::Audio => "Audio",
    }
}

/// Renders the whole media panel.
#[must_use]
pub fn view<S: MediaHost>(host: &S) -> El {
    let p = palette();
    let media = host.media();
    let counts = media.counts();

    let mut header = row()
        .key("media/header")
        .h(34.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line)
        .child(ui::section_label("MEDIA"))
        .child(
            text(format!("{}", counts.all))
                .font(TextStyle::new(10.0, 520.0).mono())
                .color(p.ghost),
        );
    if media.status == LibraryStatus::Importing {
        header = header.child(
            text("Importing")
                .font(TextStyle::new(10.5, 440.0))
                .color(p.muted),
        );
    }
    header = header
        .child(el().grow(1.0))
        .child(
            ui::button_with_icon(
                &icons::Youtube,
                "YouTube",
                Variant::Ghost,
                Size::Sm,
                |s: &mut S| s.open_youtube_import(),
            )
            .key("media/youtube"),
        )
        .child(ui::icon_button(
            &icons::Upload,
            "Import media",
            Size::Sm,
            |s: &mut S| s.media_mut().request_import(),
        ));

    let mut body = col().w_full().min_h(0.0).grow(1.0);
    if !media.assets.is_empty() {
        body = body.child(filter_tabs::<S>(media));
    }
    body = body.child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(10.0)
            .gap(10.0)
            .scroll(rune::ScrollSpec::default())
            .child(grid::<S>(media)),
    );

    if let Some(selected) = media.selected_asset() {
        body = body.child(selected_footer(selected));
    }

    let mut panel = col()
        .key("media-panel")
        .role("region")
        .label("Media")
        .w_full()
        .h_full()
        .min_w(0.0)
        .fill(p.panel)
        .border_sides([0.0, 1.0, 0.0, 0.0], p.line)
        .clip_rounded(0.0)
        .focusable(true)
        .on_layout(|s: &mut S, rect| s.media_mut().set_panel_rect(rect))
        .on_key(|s: &mut S, event, _| match &event.key {
            rune::Key::Delete | rune::Key::Backspace if s.media().selected.is_some() => {
                s.delete_selected_media();
                true
            }
            _ => false,
        })
        .child(header)
        .child(body);
    if media.dragging {
        panel = panel.child(drop_overlay());
    }
    if let Some(dialog) = relink_dialog::<S>(media) {
        panel = panel.child(dialog);
    }
    if let Some(ghost) = drag_ghost(host) {
        panel = panel.child(ghost);
    }
    panel
}

fn filter_tabs<S: MediaHost>(media: &MediaLibrary) -> El {
    let p = palette();
    let counts = media.counts();
    let mut tabs = row()
        .key("media/filters")
        .role("tablist")
        .label("Filter media")
        .w_full()
        .h(34.0)
        .px(8.0)
        .gap(2.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], p.line);
    for filter in Filter::ALL {
        let active = filter == media.filter;
        let count = counts.for_filter(filter);
        tabs = tabs.child(
            row()
                .key(format!("media/filter/{}", filter.key()))
                .role("tab")
                .label(filter.label())
                .checked(active)
                .focusable(true)
                .h(24.0)
                .px(7.0)
                .gap(4.0)
                .radius(6.0)
                .items_center()
                .fill(if active {
                    p.raised
                } else {
                    rune::Color::default()
                })
                .hover_fill(if active { p.raised } else { p.hover })
                .motion(motion::CONTROL)
                .on_press(move |s: &mut S| s.media_mut().set_filter(filter))
                .child(
                    text(filter.label())
                        .font(TextStyle::new(11.0, 500.0))
                        .color(if active { p.ink } else { p.faint }),
                )
                .child(
                    text(format!("{count}"))
                        .font(TextStyle::new(9.5, 460.0).mono())
                        .color(p.ghost),
                ),
        );
    }
    tabs
}

fn grid<S: MediaHost>(media: &MediaLibrary) -> El {
    let visible = media.visible();
    if visible.is_empty() {
        return empty_state::<S>(media);
    }
    let mut column = col().w_full().gap(10.0);
    for chunk in visible.chunks(2) {
        let mut line = row().w_full().gap(8.0).items_start();
        for asset in chunk {
            line = line.child(asset_card::<S>(asset, media));
        }
        if chunk.len() == 1 {
            line = line.child(el().grow(1.0));
        }
        column = column.child(line);
    }
    column
}

fn empty_state<S: MediaHost>(media: &MediaLibrary) -> El {
    let p = palette();
    let filtered = !media.assets.is_empty();
    // A truly empty library sits beside the stage's welcome hero, which already
    // offers the big Record/Import actions — keep this bin's hint compact and
    // quiet instead of shouting a second primary button at the same moment.
    // A filtered-empty bin has no such hero, so it keeps the full-size state.
    col()
        .key("media/empty")
        .w_full()
        .min_h(if filtered { 220.0 } else { 150.0 })
        .padding(12.0)
        .gap(7.0)
        .items_center()
        .justify_center()
        .radius(8.0)
        .border(1.0, p.line_strong)
        .border_dash(4.0, 4.0)
        .child(
            el().size(34.0, 34.0)
                .radius(8.0)
                .items_center()
                .justify_center()
                .fill(p.raised)
                .child(icon(&icons::Upload, 16.0).color(p.muted)),
        )
        .child(
            text(if filtered {
                "Nothing in this filter"
            } else {
                "Drop a recording"
            })
            .font(TextStyle::new(12.0, 560.0))
            .color(p.ink),
        )
        .child(
            text(if filtered {
                "Switch filters or import another file."
            } else {
                "Video, image or audio. It stays on this device."
            })
            .font(TextStyle::new(10.5, 420.0))
            .color(p.faint),
        )
        .child(if filtered {
            ui::button("Show all media", Variant::Ghost, Size::Sm, |s: &mut S| {
                s.media_mut().set_filter(Filter::All)
            })
        } else {
            ui::button_with_icon(
                &icons::Upload,
                "Import media",
                Variant::Secondary,
                Size::Sm,
                |s: &mut S| s.media_mut().request_import(),
            )
        })
}

fn asset_card<S: MediaHost>(asset: &BinAsset, media: &MediaLibrary) -> El {
    let p = palette();
    let playing = media
        .preview
        .playing()
        .filter(|active| active.id == asset.id);
    let duration = asset.duration_label();
    let hovered = media.is_hovered(&asset.id);
    let surface = media.thumbs.surface(&asset.id);
    let id = asset.id.clone();
    let scrub_id = asset.id.clone();
    let insert_id = asset.id.clone();
    let hover_id = asset.id.clone();
    let leave_id = asset.id.clone();
    let delete_id = asset.id.clone();
    let key = asset_key(asset.id.as_str());

    let mut thumb = el()
        .key(format!("media/thumb/{key}"))
        .w_full()
        .h(72.0)
        .radius(6.0)
        .clip_rounded(6.0)
        .items_center()
        .justify_center()
        .fill(if asset.missing {
            p.danger_soft
        } else {
            p.sunken
        })
        .border(1.0, p.line);
    if let Some(surface) = surface {
        thumb = thumb.child(
            el().key(format!("media/still/{key}"))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .native_surface(surface, SurfaceFit::Fill),
        );
    } else {
        thumb = thumb.child(
            icon(
                if asset.missing {
                    &icons::Warning
                } else {
                    glyph_for(asset.kind)
                },
                18.0,
            )
            .color(if asset.missing { p.danger_ink } else { p.faint }),
        );
    }
    if hovered && !asset.missing {
        thumb = thumb.child(
            ui::icon_button(
                &icons::Trash,
                format!("Remove {}", asset.name),
                Size::Sm,
                move |s: &mut S| s.delete_media(&delete_id),
            )
            .key(format!("media/delete/{key}"))
            .pin(Some(4.0), Some(4.0), None, None)
            .fill(p.scrim),
        );
    }
    if let Some(active) = playing {
        let progress = active.progress();
        thumb = thumb.child(
            row()
                .pin(Some(5.0), None, Some(5.0), Some(5.0))
                .h(3.0)
                .radius(2.0)
                .fill(p.raised)
                .child(
                    el().w_frac(progress.clamp(0.02, 1.0))
                        .h(3.0)
                        .radius(2.0)
                        .fill(if active.audible() {
                            p.steel_bright
                        } else {
                            p.steel
                        }),
                ),
        );
    }

    let mut caption = col()
        .w_full()
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(asset.name.clone())
                .font(TextStyle::new(11.0, 500.0))
                .color(p.ink)
                .truncate(),
        )
        .child(
            text(asset.subtitle())
                .font(TextStyle::new(9.5, 420.0))
                .color(p.faint)
                .truncate(),
        );
    if asset.missing {
        caption = caption.child(ui::badge("Missing", p.danger_ink));
    }

    let mut card = col()
        .key(format!("media/asset/{key}"))
        .role("button")
        .label(format!("{}, {}", asset.name, kind_label(asset.kind)))
        .focusable(true)
        .grow(1.0)
        .min_w(0.0)
        .padding(5.0)
        .gap(4.0)
        .radius(7.0)
        .hover_fill(p.raised)
        .motion(motion::CONTROL)
        .on_press(move |s: &mut S| {
            s.media_mut().select(Some(id.clone()));
            s.media_mut().preview.stop();
        })
        .on_hover_change(move |s: &mut S, inside, tx| {
            if inside {
                s.media_mut().set_hovered(Some(hover_id.clone()));
                s.media_mut().hover_enter(&hover_id, tx.clock());
            } else {
                s.media_mut().clear_hovered(&leave_id);
                s.media_mut().hover_leave();
            }
        })
        .on_drag(move |s: &mut S, d, _| match d.phase {
            Phase::Down => {
                d.data = 0.0;
                s.media_mut().end_card_drag();
            }
            Phase::Move => {
                s.media_mut().update_card_drag(&scrub_id, d.window_point());
                if s.media().panel_contains(d.window_point()) {
                    let fraction = (d.data + d.dx / d.w.max(1.0)) as f64;
                    s.media_mut().scrub(&scrub_id, fraction);
                }
            }
            Phase::Up => {
                s.media_mut().end_card_drag();
                // A drag that ends past the panel lands on the stage or timeline: place the
                // media there. A double-click is the keyboard-free fallback on the card itself.
                let moved = d.dx.abs() > 6.0 || d.dy.abs() > 6.0;
                let outside = !s.media().panel_contains(d.window_point());
                if (outside && moved) || d.clicks >= 2 {
                    s.insert_media(&insert_id);
                }
                s.media_mut().preview.stop();
            }
        })
        .child(thumb)
        .child(caption);

    if media.is_dragging_card(&asset.id) {
        card = card.opacity(0.45);
    }

    let mut top = row().w_full().items_center().gap(4.0);
    top = top
        .child(
            text(kind_label(asset.kind).to_uppercase())
                .font(TextStyle::new(8.5, 620.0).tracking(0.8))
                .color(p.muted),
        )
        .child(el().grow(1.0));
    if let Some(duration) = duration {
        top = top.child(
            text(duration)
                .font(TextStyle::new(9.0, 460.0).mono())
                .color(p.faint),
        );
    }
    card = card.child(top);
    card
}

fn selected_footer(asset: &BinAsset) -> El {
    let p = palette();
    col()
        .key("media/selected")
        .w_full()
        .padding(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.line)
        .child(
            row()
                .w_full()
                .gap(7.0)
                .items_center()
                .child(
                    el().size(28.0, 28.0)
                        .radius(6.0)
                        .items_center()
                        .justify_center()
                        .fill(p.raised)
                        .child(icon(glyph_for(asset.kind), 14.0).color(p.muted)),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(asset.name.clone())
                                .font(TextStyle::new(11.5, 500.0))
                                .color(p.ink)
                                .truncate(),
                        )
                        .child(
                            text(asset.subtitle())
                                .font(TextStyle::new(9.5, 420.0))
                                .color(p.faint)
                                .truncate(),
                        ),
                ),
        )
}

/// The floating card that follows a media drag, or `None` when no card is leaving the bin.
///
/// It is mounted inside the panel and clamped to its bounds so the ghost stays visible in the
/// narrow bin; the "Drop on timeline" badge tells the user the pointer has left the panel and a
/// release there will insert the media.
#[must_use]
pub fn drag_ghost<S: MediaHost>(host: &S) -> Option<El> {
    let media = host.media();
    let drag = media.card_drag.as_ref()?;
    let asset = media.assets.iter().find(|asset| asset.id == drag.id)?;
    let p = palette();
    let (width, height) = if drag.outside {
        (188.0, 86.0)
    } else {
        (188.0, 60.0)
    };
    let [panel_x, panel_y, panel_w, panel_h] =
        media
            .panel_rect()
            .unwrap_or([0.0, 0.0, metrics::MEDIA_W, f32::MAX]);
    let margin = 8.0;
    let x = (drag.point[0] - panel_x + 16.0).clamp(margin, (panel_w - width - margin).max(margin));
    let y = (drag.point[1] - panel_y + 14.0).clamp(margin, (panel_h - height - margin).max(margin));

    let mut thumb = el()
        .size(48.0, 34.0)
        .radius(5.0)
        .clip_rounded(5.0)
        .items_center()
        .justify_center()
        .fill(if asset.missing {
            p.danger_soft
        } else {
            p.sunken
        })
        .border(1.0, p.line);
    if let Some(surface) = media.thumbs.surface(&asset.id) {
        thumb = thumb.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .native_surface(surface, SurfaceFit::Fill),
        );
    } else {
        thumb = thumb.child(
            icon(
                if asset.missing {
                    &icons::Warning
                } else {
                    glyph_for(asset.kind)
                },
                16.0,
            )
            .color(if asset.missing { p.danger_ink } else { p.faint }),
        );
    }

    let meta = asset
        .duration_label()
        .unwrap_or_else(|| kind_label(asset.kind).to_owned());
    let detail = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(asset.name.clone())
                .font(TextStyle::new(11.5, 540.0))
                .color(p.ink)
                .truncate(),
        )
        .child(
            text(meta)
                .font(TextStyle::new(9.5, 450.0).mono())
                .color(p.muted)
                .truncate(),
        );

    let mut ghost = col()
        .key("media/drag-ghost")
        .pin(Some(x), Some(y), None, None)
        .w(width)
        .padding(7.0)
        .gap(6.0)
        .radius(9.0)
        .fill(p.panel_raised)
        .border(1.0, p.steel)
        .shadow(14.0, 32.0, p.scrim)
        .child(
            row()
                .w_full()
                .gap(7.0)
                .items_center()
                .child(thumb)
                .child(detail),
        );
    if drag.outside {
        ghost = ghost.child(
            row()
                .key("media/drag-ghost/badge")
                .h(20.0)
                .px(7.0)
                .gap(4.0)
                .radius(10.0)
                .items_center()
                .fill(p.steel_soft)
                .border(1.0, p.steel)
                .child(icon(&icons::PanelBottom, 11.0).color(p.steel_bright))
                .child(
                    text("Drop on timeline")
                        .font(TextStyle::new(10.0, 560.0))
                        .color(p.steel_bright),
                ),
        );
    }
    Some(ghost)
}

fn drop_overlay() -> El {
    let p = palette();
    el().key("media/drop-target")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .items_center()
        .justify_center()
        .padding(14.0)
        .fill(p.scrim)
        .child(
            col()
                .w_full()
                .padding(18.0)
                .gap(6.0)
                .radius(9.0)
                .border(1.0, p.steel)
                .border_dash(5.0, 5.0)
                .fill(p.steel_soft)
                .items_center()
                .child(icon(&icons::Upload, 20.0).color(p.steel_bright))
                .child(
                    text("Drop to import")
                        .font(TextStyle::new(12.0, 560.0))
                        .color(p.ink),
                )
                .child(
                    text("Video, image or audio")
                        .font(TextStyle::new(10.0, 420.0))
                        .color(p.muted),
                ),
        )
}

fn relink_dialog<S: MediaHost>(media: &MediaLibrary) -> Option<El> {
    let relink = media.relink.as_ref()?;
    let p = palette();
    let mut list = col().w_full().gap(4.0);
    for entry in &relink.entries {
        let id = entry.id.clone();
        let chosen = entry
            .chosen
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "No file chosen".to_owned());
        list = list.child(
            row()
                .key(format!("relink/{}", asset_key(entry.id.as_str())))
                .w_full()
                .gap(8.0)
                .items_center()
                .padding(6.0)
                .radius(6.0)
                .fill(p.field)
                .border(1.0, p.line)
                .child(icon(&icons::Warning, 14.0).color(p.danger_ink))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(entry.name.clone())
                                .font(TextStyle::new(11.0, 500.0))
                                .color(p.ink)
                                .truncate(),
                        )
                        .child(
                            text(chosen)
                                .font(TextStyle::new(9.5, 420.0))
                                .color(p.faint)
                                .truncate(),
                        ),
                )
                .child(ui::button(
                    "Choose…",
                    Variant::Ghost,
                    Size::Sm,
                    move |s: &mut S| {
                        if let Some(relink) = s.media_mut().relink.as_mut() {
                            relink.picking = Some(id.clone());
                        }
                    },
                )),
        );
    }
    let body = col()
        .gap(8.0)
        .child(
            text("These files moved or were deleted. Point each one at its new location.")
                .font(TextStyle::new(11.0, 430.0))
                .color(p.muted),
        )
        .child(list)
        .child(if let Some(error) = &relink.error {
            text(error.clone())
                .font(TextStyle::new(10.5, 460.0))
                .color(p.danger_ink)
        } else {
            text("")
        });

    let footer = row()
        .gap(8.0)
        .child(ui::button(
            "Cancel",
            Variant::Ghost,
            Size::Sm,
            |s: &mut S| {
                S::close_relink(s);
            },
        ))
        .child(ui::button(
            "Relink",
            Variant::Primary,
            Size::Sm,
            |s: &mut S| {
                s.media_mut().confirm_relink();
            },
        ));
    ui::dialog(
        true,
        "Relink missing media",
        440.0,
        body,
        Some(footer),
        S::close_relink,
    )
}
