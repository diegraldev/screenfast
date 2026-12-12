//! Local media library, import, previews and project files.
//!
//! [`library`] is the framework-free bin model, [`preview`] the hover/scrub rules,
//! [`panel`] the Rune panel, [`picker`] the blocking OS file dialog the app calls from its IO
//! worker, and [`demo`] a deterministic provider for headless tests and the welcome scene.

#![allow(dead_code, unused_imports)] // Consumed by the shell integration card.

pub mod demo;
pub mod library;
pub mod panel;
pub mod picker;
pub mod preview;
pub mod recording_import;
pub(crate) mod thumbs;

pub use demo::{DemoMedia, demo_assets};
pub use library::{
    AssetSource, BinAsset, CardDrag, Counts, Filter, ImportReport, LibraryStatus, MediaError,
    MediaLibrary, MediaProvider, Relink, RelinkEntry, asset_subtitle, base_name, display_name,
    format_bytes, format_duration, is_supported_media_path, media_kind_for_path,
};
pub use panel::MediaHost;
pub use picker::{pick_background_file, pick_media_files, pick_relink_file};
pub use preview::{HoverPreview, PreviewPhase, PreviewWindow};
pub use recording_import::{
    ImportedRecordingAsset, RecordingImport, TakeFile, import_recording, recording_asset_label,
    recording_clip_kind, recording_media_kind,
};

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_model::{AssetId, MediaKind};
    use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, el, row};

    struct Panel {
        media: MediaLibrary,
        inserted: Vec<AssetId>,
    }

    impl MediaHost for Panel {
        fn media(&self) -> &MediaLibrary {
            &self.media
        }

        fn media_mut(&mut self) -> &mut MediaLibrary {
            &mut self.media
        }

        fn close_relink(&mut self) {
            self.media.close_relink();
        }

        fn insert_selected_media(&mut self) {
            if let Some(id) = self.media.selected.clone() {
                self.inserted.push(id);
            }
        }
    }

    fn view(state: &Panel, _cx: &mut Cx<Panel>) -> El {
        // Mirror the shell: the panel is a fixed-width column with the stage beside it, so a
        // drop past its edge leaves the panel even when the runtime is narrower than the app.
        row()
            .w_full()
            .h_full()
            .child(panel::view(state))
            .child(el().grow(1.0))
    }

    fn runtime() -> Runtime<Panel> {
        let mut state = Panel {
            media: MediaLibrary::demo(demo_assets()),
            inserted: Vec::new(),
        };
        state.media.select(Some(AssetId::from("video-1")));
        let mut rt = Runtime::new(state, view, (280.0, 720.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn tap(rt: &mut Runtime<Panel>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is laid out"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }

    #[test]
    fn panel_renders_the_demo_grid_and_filters() {
        let rt = runtime();
        for key in [
            "media-panel",
            "media/header",
            "media/filter/all",
            "media/filter/video",
            "media/asset/video-1",
            "media/asset/image-1",
            "media/asset/audio-1",
            "media/selected",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
    }

    #[test]
    fn tapping_a_filter_narrows_the_grid() {
        let mut rt = runtime();
        tap(&mut rt, "media/filter/audio");
        rt.frame(0.05);
        assert_eq!(rt.state.media.filter, Filter::Audio);
        assert!(rt.find("media/asset/audio-1").is_some());
        assert!(rt.find("media/asset/video-1").is_none());
    }

    #[test]
    fn selecting_a_card_updates_the_footer_and_preview_scrubs() {
        let mut rt = runtime();
        rt.update(|s, _| s.media.select(None));
        rt.frame(0.02);
        tap(&mut rt, "media/asset/audio-1");
        rt.frame(0.05);
        assert_eq!(rt.state.media.selected, Some(AssetId::from("audio-1")));
        assert!(rt.find("media/selected").is_some());

        rt.update(|s, _| {
            s.media.scrub(&AssetId::from("audio-1"), 0.4);
        });
        rt.frame(0.1);
        let active = rt.state.media.preview.playing().cloned().expect("preview");
        assert!((active.progress() - 0.4).abs() < 0.01);
    }

    #[test]
    fn delete_and_backspace_remove_the_selected_asset() {
        for key in [Key::Delete, Key::Backspace] {
            let label = format!("{key:?}");
            let mut rt = runtime();
            tap(&mut rt, "media/asset/audio-1");
            rt.frame(0.05);
            assert_eq!(
                rt.state.media.selected,
                Some(AssetId::from("audio-1")),
                "the card is selected before deleting"
            );

            rt.key(KeyEvent {
                key,
                mods: Mods::default(),
            });
            rt.frame(0.1);
            assert_eq!(rt.state.media.selected, None, "selection clears");
            assert!(
                !rt.state
                    .media
                    .assets
                    .iter()
                    .any(|asset| asset.id == AssetId::from("audio-1")),
                "{label} removes the media item"
            );
            assert!(rt.find("media/asset/audio-1").is_none());
        }
    }

    #[test]
    fn hover_preview_dwells_then_loops() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.media.hover_enter(&AssetId::from("video-1"), 1.0);
        });
        assert!(!rt.state.media.tick(1.1));
        assert!(rt.state.media.tick(1.3));
        rt.frame(1.3);
        assert!(rt.state.media.preview.is_playing(&AssetId::from("video-1")));
    }

    #[test]
    fn the_bottom_insert_and_delete_bar_is_gone() {
        let rt = runtime();
        // The selected strip remains as metadata, but it carries no actions any more.
        assert!(rt.find("media/selected").is_some());
        let a11y = format!("{:?}", rt.accessibility_json());
        assert!(
            !a11y.contains("Insert"),
            "the footer Insert control was removed"
        );
        assert!(
            !a11y.contains("Remove Screen 2026-12-04"),
            "the footer Delete control was removed"
        );
    }

    #[test]
    fn hovering_a_card_reveals_a_delete_icon_that_removes_it() {
        let mut rt = runtime();
        let (x, y) = rt.find("media/asset/audio-1").expect("audio card");
        rt.pointer_move(x, y);
        rt.frame(0.05);
        assert!(rt.state.media.is_hovered(&AssetId::from("audio-1")));
        assert!(
            rt.find("media/delete/audio-1").is_some(),
            "hovering shows the card's delete button"
        );

        tap(&mut rt, "media/delete/audio-1");
        rt.frame(0.1);
        assert!(
            !rt.state
                .media
                .assets
                .iter()
                .any(|asset| asset.id == AssetId::from("audio-1")),
            "the hover delete removes that one asset"
        );
        assert!(rt.find("media/asset/audio-1").is_none());
    }

    #[test]
    fn dragging_a_card_past_the_panel_inserts_it() {
        let mut rt = runtime();
        let (x, y) = rt.find("media/asset/video-1").expect("video card");
        rt.pointer_down(x, y);
        rt.pointer_move(x + 30.0, y + 6.0);
        let drop_x = crate::theme::metrics::MEDIA_W + 20.0;
        let drop_y = y + 24.0;
        rt.pointer_move(drop_x, drop_y);
        rt.pointer_up(drop_x, drop_y);
        rt.frame(0.05);
        assert_eq!(
            rt.state.inserted,
            vec![AssetId::from("video-1")],
            "dropping past the panel inserts the dragged asset"
        );
    }

    #[test]
    fn dragging_a_card_shows_and_clears_the_drag_ghost() {
        let mut rt = runtime();
        let (x, y) = rt.find("media/asset/video-1").expect("video card");
        rt.pointer_down(x, y);
        rt.pointer_move(x + 4.0, y + 2.0);
        rt.pointer_move(x + 28.0, y + 10.0);
        rt.frame(0.02);
        assert_eq!(
            rt.state
                .media
                .card_drag
                .as_ref()
                .map(|drag| drag.id.clone()),
            Some(AssetId::from("video-1")),
            "the dragged card is tracked"
        );
        assert!(
            rt.find("media/drag-ghost").is_some(),
            "a drag ghost follows the card"
        );

        rt.pointer_up(x + 28.0, y + 10.0);
        rt.frame(0.04);
        assert!(rt.state.media.card_drag.is_none(), "the drag state clears");
        assert!(
            rt.find("media/drag-ghost").is_none(),
            "the ghost disappears when the gesture ends"
        );
    }

    #[test]
    fn the_drag_ghost_offers_a_timeline_drop_badge_outside_the_panel() {
        let mut rt = runtime();
        let (x, y) = rt.find("media/asset/video-1").expect("video card");
        rt.pointer_down(x, y);
        let drop_x = crate::theme::metrics::MEDIA_W + 20.0;
        rt.pointer_move(drop_x, y + 24.0);
        rt.frame(0.02);
        let drag = rt.state.media.card_drag.as_ref().expect("card drag");
        assert!(drag.outside, "past the panel edge the drop is ready");
        assert!(
            rt.find("media/drag-ghost/badge").is_some(),
            "the ghost shows where the drop lands"
        );
        rt.pointer_up(drop_x, y + 24.0);
        rt.frame(0.04);
        assert!(rt.find("media/drag-ghost").is_none());
    }

    #[test]
    fn double_clicking_a_card_inserts_it() {
        let mut rt = runtime();
        tap(&mut rt, "media/asset/audio-1");
        rt.frame(0.05);
        tap(&mut rt, "media/asset/audio-1");
        rt.frame(0.1);
        assert_eq!(rt.state.inserted, vec![AssetId::from("audio-1")]);
    }

    #[test]
    fn import_adds_supported_files_and_drops_the_rest() {
        let mut rt = runtime();
        rt.update(|s, _| {
            let mut provider = DemoMedia::default();
            let report = s.media.import_paths(
                [
                    std::path::PathBuf::from("/tmp/drop.mp4"),
                    std::path::PathBuf::from("/tmp/readme.txt"),
                ],
                &mut provider,
            );
            assert_eq!(report.imported, 1);
            assert_eq!(report.skipped, 1);
        });
        rt.frame(0.05);
        let imported = rt.state.media.assets.last().expect("imported asset");
        assert!(
            rt.find(&format!(
                "media/asset/{}",
                panel::asset_key(imported.id.as_str())
            ))
            .is_some()
        );
    }

    #[test]
    fn relink_dialog_lists_missing_media() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.media.assets.push(BinAsset {
                missing: true,
                ..demo_assets().remove(0)
            });
            s.media.open_relink();
        });
        rt.frame(0.05);
        assert!(rt.find("dialog/Relink missing media").is_some());
        assert!(rt.find("relink/video-1").is_some());
    }

    #[test]
    fn empty_library_shows_the_drop_zone() {
        let mut state = Panel {
            media: MediaLibrary::demo(Vec::new()),
            inserted: Vec::new(),
        };
        state.media.status = LibraryStatus::Empty;
        let mut rt = Runtime::new(state, view, (280.0, 720.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.find("media/empty").is_some());
    }

    #[test]
    fn demo_assets_cover_all_kinds() {
        let kinds: Vec<MediaKind> = demo_assets().iter().map(|asset| asset.kind).collect();
        assert!(kinds.contains(&MediaKind::Video));
        assert!(kinds.contains(&MediaKind::Image));
        assert!(kinds.contains(&MediaKind::Audio));
    }
}
