//! The media bin's data model: assets, filters, counts and the local library state.
//!
//! The module is framework-free so the same rules drive the Rune panel, the headless tests and
//! the import worker. Browser object URLs and `File` objects become plain paths and metadata;
//! decoding and probing stay in `ezdit-media`, behind [`MediaProvider`].

use std::path::{Path, PathBuf};

use ezdit_model::{AssetId, MediaKind, ProjectAsset};
use thiserror::Error;

use super::preview::HoverPreview;
use super::thumbs::{PreviewTarget, ThumbnailCache};

/// Where an asset came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssetSource {
    /// A file imported from disk or dropped on the panel.
    #[default]
    Import,
    /// A voiceover recorded in the app.
    Voiceover,
}

/// One card in the media bin.
#[derive(Clone, Debug, PartialEq)]
pub struct BinAsset {
    /// Stable asset id.
    pub id: AssetId,
    /// Display name, without its extension when the file had one.
    pub name: String,
    /// Video, image or audio.
    pub kind: MediaKind,
    /// Source duration in seconds; `0` when unknown (images and unprobed files).
    pub duration: f64,
    /// Source width in pixels when known.
    pub width: u32,
    /// Source height in pixels when known.
    pub height: u32,
    /// The source carries an audio track.
    pub has_audio: bool,
    /// Size in bytes.
    pub file_size: u64,
    /// Resolved file path, when the provider knows it.
    pub path: Option<PathBuf>,
    /// The file could not be found on disk.
    pub missing: bool,
    /// Import origin.
    pub source: AssetSource,
}

impl BinAsset {
    /// Builds a bin asset from a project's persisted record.
    #[must_use]
    pub fn from_project_asset(asset: &ProjectAsset, path: Option<PathBuf>) -> Self {
        Self {
            id: asset.id.clone(),
            name: display_name(&asset.name),
            kind: asset.metadata.kind,
            duration: asset.metadata.duration,
            width: asset.metadata.width,
            height: asset.metadata.height,
            has_audio: asset.metadata.has_audio,
            file_size: asset.metadata.file_size,
            path,
            missing: false,
            source: AssetSource::Import,
        }
    }

    /// A one-line metadata label for the card and the selected footer.
    #[must_use]
    pub fn subtitle(&self) -> String {
        asset_subtitle(
            self.file_size,
            self.duration,
            self.kind,
            self.width,
            self.height,
        )
    }

    /// The duration label, when the asset has a meaningful one.
    #[must_use]
    pub fn duration_label(&self) -> Option<String> {
        format_duration(self.duration)
    }
}

/// The filter tabs above the grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    /// Every asset.
    #[default]
    All,
    /// Video files.
    Video,
    /// Still images.
    Image,
    /// Audio files.
    Audio,
}

impl Filter {
    /// Every tab, in display order.
    pub const ALL: [Self; 4] = [Self::All, Self::Video, Self::Image, Self::Audio];

    /// Stable element-key suffix.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Video => "video",
            Self::Image => "image",
            Self::Audio => "audio",
        }
    }

    /// Human label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Video => "Video",
            Self::Image => "Image",
            Self::Audio => "Audio",
        }
    }

    /// The matching media kind; `None` for [`Filter::All`].
    #[must_use]
    pub fn kind(self) -> Option<MediaKind> {
        match self {
            Self::All => None,
            Self::Video => Some(MediaKind::Video),
            Self::Image => Some(MediaKind::Image),
            Self::Audio => Some(MediaKind::Audio),
        }
    }

    /// Whether an asset passes this filter.
    #[must_use]
    pub fn matches(self, asset: &BinAsset) -> bool {
        self.kind().is_none_or(|kind| kind == asset.kind)
    }
}

/// Per-filter asset counts, computed in one pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Every asset.
    pub all: usize,
    /// Video assets.
    pub video: usize,
    /// Image assets.
    pub image: usize,
    /// Audio assets.
    pub audio: usize,
}

impl Counts {
    /// Counts the library.
    #[must_use]
    pub fn of(assets: &[BinAsset]) -> Self {
        let mut counts = Self {
            all: assets.len(),
            ..Self::default()
        };
        for asset in assets {
            match asset.kind {
                MediaKind::Video => counts.video += 1,
                MediaKind::Image => counts.image += 1,
                MediaKind::Audio => counts.audio += 1,
            }
        }
        counts
    }

    /// The count for one filter.
    #[must_use]
    pub fn for_filter(self, filter: Filter) -> usize {
        match filter {
            Filter::All => self.all,
            Filter::Video => self.video,
            Filter::Image => self.image,
            Filter::Audio => self.audio,
        }
    }
}

/// Coarse states the panel presents differently.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibraryStatus {
    /// No assets yet: the import drop zone fills the panel.
    #[default]
    Empty,
    /// Assets read from the project.
    Ready,
    /// Files are being registered.
    Importing,
    /// The project's assets are being restored.
    Restoring,
}

/// What an import pass did, for the toast/status line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Files registered.
    pub imported: usize,
    /// Files with an unsupported extension.
    pub skipped: usize,
    /// Files the provider refused.
    pub failed: usize,
    /// First provider failure, already user-readable.
    pub error: Option<String>,
}

impl ImportReport {
    /// A short summary when something was skipped or failed.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        if self.skipped > 0 && self.imported == 0 && self.failed == 0 {
            return Some(
                "No supported media in that drop. Import MP4, MOV, WebM, PNG, JPG, WebP, MP3, WAV or M4A files."
                    .to_owned(),
            );
        }
        if self.skipped > 0 {
            return Some(format!(
                "{} file{} skipped: only video, image and audio can be imported.",
                self.skipped,
                if self.skipped == 1 { "" } else { "s" }
            ));
        }
        self.error.clone()
    }
}

/// Errors a media provider can return. Every `Display` is one actionable sentence.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum MediaError {
    /// The extension is not a media format ezdit edits.
    #[error("{name} is not a video, image or audio file ezdit can import.")]
    Unsupported {
        /// The file name shown to the user.
        name: String,
    },
    /// The provider could not register the file.
    #[error("Could not import {name}: {message}")]
    ImportFailed {
        /// The file name shown to the user.
        name: String,
        /// Underlying reason.
        message: String,
    },
}

/// The disk-facing half of the media library.
///
/// The real implementation wraps `ezdit-storage`'s bundle registry; tests use the demo provider.
pub trait MediaProvider {
    /// Registers a file and returns the bin card for it.
    fn register(&mut self, path: &Path) -> Result<BinAsset, MediaError>;

    /// Removes an asset from the library.
    fn remove(&mut self, asset: &AssetId) -> Result<(), MediaError>;

    /// Points an existing asset at a new file.
    fn relink(&mut self, asset: &AssetId, path: &Path) -> Result<(), MediaError>;
}

/// A missing asset awaiting a replacement file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelinkEntry {
    /// Asset id.
    pub id: AssetId,
    /// Display name.
    pub name: String,
    /// Chosen replacement, before confirmation.
    pub chosen: Option<PathBuf>,
}

/// The relink-missing dialog state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Relink {
    /// Missing assets, in project order.
    pub entries: Vec<RelinkEntry>,
    /// The asset whose file picker is open.
    pub picking: Option<AssetId>,
    /// Relinks waiting to be written by the app's IO worker.
    pub pending: Vec<(AssetId, PathBuf)>,
    /// Last error shown in the dialog.
    pub error: Option<String>,
}

impl Relink {
    /// Whether every missing asset has a replacement chosen.
    #[must_use]
    pub fn ready(&self) -> bool {
        !self.entries.is_empty() && self.entries.iter().all(|entry| entry.chosen.is_some())
    }

    /// Records a picked file for one asset.
    pub fn choose(&mut self, asset: &AssetId, path: PathBuf) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| &entry.id == asset) {
            entry.chosen = Some(path);
        }
        self.picking = None;
        self.error = None;
    }
}

/// A media card being dragged out of the bin.
#[derive(Clone, Debug, PartialEq)]
pub struct CardDrag {
    /// The card under the pointer.
    pub id: AssetId,
    /// The live pointer in window points.
    pub point: [f32; 2],
    /// Whether the pointer has left the media panel (so a drop lands on the timeline).
    pub outside: bool,
}

/// The media bin's state: assets, selection, filter, previews and pending IO.
#[derive(Debug, Default)]
pub struct MediaLibrary {
    /// Every asset in the project.
    pub assets: Vec<BinAsset>,
    /// The selected asset.
    pub selected: Option<AssetId>,
    /// The active filter.
    pub filter: Filter,
    /// Coarse presentation state.
    pub status: LibraryStatus,
    /// A file drag is over the panel.
    pub dragging: bool,
    /// The media card leaving the bin, for the drag ghost and source dimming.
    pub card_drag: Option<CardDrag>,
    /// Hover/scrub preview state.
    pub preview: HoverPreview,
    /// The card under the pointer, for its hover controls.
    pub(crate) hovered: Option<AssetId>,
    /// Asynchronous stills and the animated hover preview.
    pub(crate) thumbs: ThumbnailCache,
    /// The panel's laid-out window rect, for telling a scrub from a timeline drop.
    panel_rect: Option<[f32; 4]>,
    /// Clock of the previous preview tick, for advancing the loop.
    preview_clock: f64,
    /// The relink dialog, when open.
    pub relink: Option<Relink>,
    /// Last import or storage message.
    pub notice: Option<String>,
    /// Import button pressed; the app opens `rfd` on its next poll.
    pub import_requested: bool,
    /// Assets removed locally and still to be dropped from the provider.
    pub pending_removals: Vec<AssetId>,
}

impl MediaLibrary {
    /// Builds the library from a project's asset records, resolving paths through `resolve`.
    #[must_use]
    pub fn from_project(
        project: &ezdit_model::Project,
        mut resolve: impl FnMut(&AssetId) -> Option<PathBuf>,
    ) -> Self {
        let assets: Vec<BinAsset> = project
            .assets
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|asset| {
                let path = resolve(&asset.id);
                BinAsset {
                    missing: path.is_none(),
                    ..BinAsset::from_project_asset(asset, path)
                }
            })
            .collect();
        let status = if assets.is_empty() {
            LibraryStatus::Empty
        } else {
            LibraryStatus::Ready
        };
        Self {
            assets,
            status,
            ..Self::default()
        }
    }

    /// Seeds a demo library without touching disk.
    #[must_use]
    pub fn demo(assets: Vec<BinAsset>) -> Self {
        let status = if assets.is_empty() {
            LibraryStatus::Empty
        } else {
            LibraryStatus::Ready
        };
        Self {
            assets,
            status,
            ..Self::default()
        }
    }

    /// Counts for the filter tabs.
    #[must_use]
    pub fn counts(&self) -> Counts {
        Counts::of(&self.assets)
    }

    /// The assets visible under the active filter.
    #[must_use]
    pub fn visible(&self) -> Vec<&BinAsset> {
        self.assets
            .iter()
            .filter(|asset| self.filter.matches(asset))
            .collect()
    }

    /// The selected asset, if it still exists.
    #[must_use]
    pub fn selected_asset(&self) -> Option<&BinAsset> {
        let id = self.selected.as_ref()?;
        self.assets.iter().find(|asset| &asset.id == id)
    }

    /// Selects an asset, or clears the selection.
    pub fn select(&mut self, id: Option<AssetId>) {
        self.selected = id;
    }

    /// Switches the filter and clears a selection hidden by it.
    pub fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
        if let Some(selected) = self.selected_asset()
            && !filter.matches(selected)
        {
            self.selected = None;
        }
    }

    /// Opens the platform file picker on the next app poll.
    pub fn request_import(&mut self) {
        self.import_requested = true;
    }

    /// Takes and clears the pending picker request.
    pub fn take_import_request(&mut self) -> bool {
        std::mem::take(&mut self.import_requested)
    }

    /// Flags the drag-over overlay.
    pub fn set_dragging(&mut self, dragging: bool) {
        self.dragging = dragging;
    }

    /// Moves the drag ghost and updates whether the pointer is over the timeline.
    pub fn update_card_drag(&mut self, id: &AssetId, point: [f32; 2]) {
        let outside = !self.panel_contains(point);
        match self.card_drag.as_mut() {
            Some(drag) if drag.id == *id => {
                drag.point = point;
                drag.outside = outside;
            }
            _ => {
                self.card_drag = Some(CardDrag {
                    id: id.clone(),
                    point,
                    outside,
                });
            }
        }
    }

    /// Clears the drag ghost when the gesture ends or is cancelled.
    pub fn end_card_drag(&mut self) {
        self.card_drag = None;
    }

    /// Whether the card for `id` is the one being dragged.
    #[must_use]
    pub fn is_dragging_card(&self, id: &AssetId) -> bool {
        self.card_drag.as_ref().is_some_and(|drag| drag.id == *id)
    }

    /// The panel's laid-out window rect, once Rune has reported it.
    #[must_use]
    pub fn panel_rect(&self) -> Option<[f32; 4]> {
        self.panel_rect
    }

    /// Imports files through `provider`.
    ///
    /// Unsupported extensions are skipped without touching the provider, so a mixed drop still
    /// imports what it can and reports what it could not.
    pub fn import_paths(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        provider: &mut dyn MediaProvider,
    ) -> ImportReport {
        let mut report = ImportReport::default();
        self.status = LibraryStatus::Importing;
        for path in paths {
            if media_kind_for_path(&path).is_none() {
                report.skipped += 1;
                continue;
            }
            match provider.register(&path) {
                Ok(asset) => {
                    // Re-importing the same file replaces its previous card.
                    self.assets.retain(|existing| existing.id != asset.id);
                    self.assets.push(asset);
                    report.imported += 1;
                }
                Err(error) => {
                    report.failed += 1;
                    report.error.get_or_insert_with(|| error.to_string());
                }
            }
        }
        self.status = if self.assets.is_empty() {
            LibraryStatus::Empty
        } else {
            LibraryStatus::Ready
        };
        self.notice = report.notice();
        report
    }

    /// Removes an asset from the panel and queues the provider delete.
    pub fn remove(&mut self, id: &AssetId) {
        self.assets.retain(|asset| &asset.id != id);
        self.pending_removals.push(id.clone());
        if self.selected.as_ref() == Some(id) {
            self.selected = None;
        }
        if self.hovered.as_ref() == Some(id) {
            self.hovered = None;
        }
        if self.card_drag.as_ref().is_some_and(|drag| &drag.id == id) {
            self.card_drag = None;
        }
        if self.assets.is_empty() {
            self.status = LibraryStatus::Empty;
        }
        if self
            .relink
            .as_ref()
            .is_some_and(|relink| relink.entries.iter().all(|entry| &entry.id == id))
        {
            self.relink = None;
        }
    }

    /// Opens the relink dialog for the assets whose files are missing.
    pub fn open_relink(&mut self) {
        let entries: Vec<RelinkEntry> = self
            .assets
            .iter()
            .filter(|asset| asset.missing)
            .map(|asset| RelinkEntry {
                id: asset.id.clone(),
                name: asset.name.clone(),
                chosen: None,
            })
            .collect();
        if entries.is_empty() {
            self.notice = Some("Every media file is present.".to_owned());
            return;
        }
        self.relink = Some(Relink {
            entries,
            ..Relink::default()
        });
    }

    /// Closes the relink dialog.
    pub fn close_relink(&mut self) {
        self.relink = None;
    }

    /// Queues a relink for the app's IO worker.
    pub fn confirm_relink(&mut self) {
        let Some(relink) = self.relink.as_mut() else {
            return;
        };
        if !relink.ready() {
            relink.error = Some("Choose a file for every missing asset first.".to_owned());
            return;
        }
        let pending: Vec<(AssetId, PathBuf)> = relink
            .entries
            .iter()
            .filter_map(|entry| entry.chosen.clone().map(|path| (entry.id.clone(), path)))
            .collect();
        for (id, path) in &pending {
            if let Some(asset) = self.assets.iter_mut().find(|asset| &asset.id == id) {
                asset.missing = false;
                asset.path = Some(path.clone());
            }
        }
        relink.pending = pending;
        relink.error = None;
    }

    /// Marks an asset relinked after the provider confirms the write.
    pub fn relinked(&mut self, id: &AssetId, path: PathBuf) {
        if let Some(asset) = self.assets.iter_mut().find(|asset| &asset.id == id) {
            asset.missing = false;
            asset.path = Some(path);
        }
        if let Some(relink) = self.relink.as_mut() {
            relink.entries.retain(|entry| &entry.id != id);
            if relink.entries.is_empty() {
                self.relink = None;
            }
        }
    }

    /// Removes a queued provider deletion once the worker has run it.
    pub fn clear_removal(&mut self, id: &AssetId) {
        self.pending_removals.retain(|pending| pending != id);
    }

    /// Starts a hover preview for an asset. The preview engine owns the rest.
    pub fn hover_enter(&mut self, id: &AssetId, clock: f64) {
        let (kind, duration) = match self.assets.iter().find(|asset| &asset.id == id) {
            Some(asset) => (asset.kind, asset.duration),
            None => return,
        };
        self.preview.enter(id, kind, duration, clock);
    }

    /// Ends the hover preview and silences any snippet right away.
    pub fn hover_leave(&mut self) {
        self.preview.leave();
        self.thumbs.stop();
    }

    /// Shares the editor's media engine with the thumbnail worker, so the
    /// bin does not spin up a second engine (cache + decoder threads).
    pub fn set_media_engine(&mut self, engine: std::sync::Arc<ezdit_media::MediaEngine>) {
        self.thumbs.set_engine(engine);
    }

    /// Tracks which card the pointer is over, for its hover controls.
    pub fn set_hovered(&mut self, id: Option<AssetId>) {
        self.hovered = id;
    }

    /// Records the panel's laid-out window rect `[x, y, w, h]` from a Rune layout report.
    pub fn set_panel_rect(&mut self, rect: [f32; 4]) {
        if self.panel_rect != Some(rect) {
            self.panel_rect = Some(rect);
        }
    }

    /// Whether a window point is still over the media panel.
    ///
    /// Falls back to the panel's metric width until the first layout report arrives, so a very
    /// early gesture behaves like the shell's default column.
    #[must_use]
    pub fn panel_contains(&self, point: [f32; 2]) -> bool {
        let [x, y, width, height] =
            self.panel_rect
                .unwrap_or([0.0, 0.0, crate::theme::metrics::MEDIA_W, f32::MAX]);
        point[0] >= x && point[0] <= x + width && point[1] >= y && point[1] <= y + height
    }

    /// Clears the hover state only when `id` is still the hovered card.
    pub fn clear_hovered(&mut self, id: &AssetId) {
        if self.hovered.as_ref() == Some(id) {
            self.hovered = None;
        }
    }

    /// Whether `id` is the card under the pointer.
    #[must_use]
    pub fn is_hovered(&self, id: &AssetId) -> bool {
        self.hovered.as_ref() == Some(id)
    }

    /// Advances the hover preview and thumbnail work; returns `true` when visible state changed.
    pub fn tick(&mut self, clock: f64) -> bool {
        let mut changed = self.preview.tick(clock);
        let dt = (clock - self.preview_clock).max(0.0);
        self.preview_clock = clock;
        if self.preview.playing().is_some() {
            self.preview.advance(dt);
            changed = true;
        }
        let filter = self.filter;
        self.thumbs
            .sync(self.assets.iter().filter(|asset| filter.matches(asset)));
        let target = self.preview.playing().and_then(|active| {
            let asset = self.assets.iter().find(|asset| asset.id == active.id)?;
            Some(PreviewTarget {
                id: asset.id.clone(),
                kind: asset.kind,
                path: asset.path.clone(),
            })
        });
        changed |= self.thumbs.tick(clock, target);
        changed
    }

    /// Scrub preview for `id` at `fraction` of the source.
    pub fn scrub(&mut self, id: &AssetId, fraction: f64) {
        let (kind, duration) = match self.assets.iter().find(|asset| &asset.id == id) {
            Some(asset) => (asset.kind, asset.duration),
            None => return,
        };
        self.preview.scrub(id, kind, duration, fraction);
    }
}

/// Strips the extension for a cleaner card label.
#[must_use]
pub fn display_name(name: &str) -> String {
    let path = Path::new(name);
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .map_or_else(|| name.to_owned(), ToOwned::to_owned)
}

/// Version of [`display_name`] that keeps audio-take names intact.
#[must_use]
pub fn base_name(name: &str) -> String {
    display_name(name)
}

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mov", "m4v", "mkv", "ogv", "avi"];
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "avif", "svg", "bmp"];
const AUDIO_EXTENSIONS: &[&str] = &["mp3", "wav", "m4a", "aac", "ogg", "flac", "opus", "oga"];

/// The media kind inferred from a file's extension.
#[must_use]
pub fn media_kind_for_path(path: &Path) -> Option<MediaKind> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)?;
    let extension = extension.as_str();
    if VIDEO_EXTENSIONS.contains(&extension) {
        Some(MediaKind::Video)
    } else if IMAGE_EXTENSIONS.contains(&extension) {
        Some(MediaKind::Image)
    } else if AUDIO_EXTENSIONS.contains(&extension) {
        Some(MediaKind::Audio)
    } else {
        None
    }
}

/// Whether ezdit can import a file, by extension.
#[must_use]
pub fn is_supported_media_path(path: &Path) -> bool {
    media_kind_for_path(path).is_some()
}

/// `1:05`, `1:02:03`; `None` for unknown or negative durations.
#[must_use]
pub fn format_duration(seconds: f64) -> Option<String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let total = seconds.round() as u64;
    let minutes = total / 60;
    let secs = total % 60;
    if minutes >= 60 {
        let hours = minutes / 60;
        Some(format!("{hours}:{:02}:{secs:02}", minutes % 60))
    } else {
        Some(format!("{minutes}:{secs:02}"))
    }
}

/// `1.2 MB`, `640 KB`; `0 B` for missing sizes.
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes == 0 {
        return "0 B".to_owned();
    }
    let mut exponent = 0_usize;
    let mut value = bytes as f64;
    while value >= 1024.0 && exponent < UNITS.len() - 1 {
        value /= 1024.0;
        exponent += 1;
    }
    let label = UNITS.get(exponent).copied().unwrap_or("B");
    if value >= 10.0 || exponent == 0 {
        format!("{value:.0} {label}")
    } else {
        format!("{value:.1} {label}")
    }
}

/// One-line metadata: duration (when known), dimensions (video/image) and size.
#[must_use]
pub fn asset_subtitle(
    file_size: u64,
    duration: f64,
    kind: MediaKind,
    width: u32,
    height: u32,
) -> String {
    let mut parts = Vec::new();
    if duration > 0.0
        && let Some(label) = format_duration(duration)
    {
        parts.push(label);
    }
    if kind != MediaKind::Audio && width > 0 && height > 0 {
        parts.push(format!("{width}×{height}"));
    }
    parts.push(format_bytes(file_size));
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(id: &str, kind: MediaKind) -> BinAsset {
        BinAsset {
            id: AssetId::from(id),
            name: id.to_owned(),
            kind,
            duration: 65.0,
            width: 1920,
            height: 1080,
            has_audio: true,
            file_size: 1_500_000,
            path: None,
            missing: false,
            source: AssetSource::Import,
        }
    }

    #[test]
    fn filters_and_counts_match_the_ts_rules() {
        let assets = vec![
            asset("a", MediaKind::Video),
            asset("b", MediaKind::Image),
            asset("c", MediaKind::Audio),
            asset("d", MediaKind::Video),
        ];
        let counts = Counts::of(&assets);
        assert_eq!(
            counts,
            Counts {
                all: 4,
                video: 2,
                image: 1,
                audio: 1
            }
        );
        let visible: Vec<_> = assets
            .iter()
            .filter(|asset| Filter::Video.matches(asset))
            .map(|asset| asset.id.as_str())
            .collect();
        assert_eq!(visible, ["a", "d"]);
    }

    #[test]
    fn supported_extensions_cover_the_reference_list() {
        for name in [
            "take.mp4",
            "take.MOV",
            "still.PNG",
            "voice.wav",
            "voice.m4a",
        ] {
            assert!(
                is_supported_media_path(Path::new(name)),
                "{name} is supported"
            );
        }
        for name in ["notes.txt", "archive.zip", "no-ext"] {
            assert!(
                !is_supported_media_path(Path::new(name)),
                "{name} is rejected"
            );
        }
    }

    #[test]
    fn duration_and_size_labels_are_compact() {
        assert_eq!(format_duration(65.0).as_deref(), Some("1:05"));
        assert_eq!(format_duration(3723.0).as_deref(), Some("1:02:03"));
        assert_eq!(format_duration(f64::NAN), None);
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(950), "950 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1_500_000), "1.4 MB");
    }

    #[test]
    fn subtitles_omit_audio_dimensions() {
        let video = asset_subtitle(1_500_000, 65.0, MediaKind::Video, 1920, 1080);
        assert_eq!(video, "1:05 · 1920×1080 · 1.4 MB");
        let audio = asset_subtitle(1_500_000, 65.0, MediaKind::Audio, 0, 0);
        assert_eq!(audio, "1:05 · 1.4 MB");
    }

    #[test]
    fn filter_clears_a_hidden_selection() {
        let mut library = MediaLibrary::demo(vec![
            asset("a", MediaKind::Video),
            asset("b", MediaKind::Audio),
        ]);
        library.select(Some(AssetId::from("b")));
        library.set_filter(Filter::Video);
        assert!(library.selected.is_none(), "hidden selection is cleared");
        assert_eq!(library.visible().len(), 1);
    }

    struct Demo;

    impl MediaProvider for Demo {
        fn register(&mut self, path: &Path) -> Result<BinAsset, MediaError> {
            let kind = media_kind_for_path(path).ok_or_else(|| MediaError::Unsupported {
                name: path.display().to_string(),
            })?;
            Ok(BinAsset {
                id: AssetId::from(path.to_string_lossy().as_ref()),
                name: display_name(&path.to_string_lossy()),
                kind,
                duration: 10.0,
                width: 640,
                height: 360,
                has_audio: kind != MediaKind::Image,
                file_size: 42,
                path: Some(path.to_path_buf()),
                missing: false,
                source: AssetSource::Import,
            })
        }

        fn remove(&mut self, _asset: &AssetId) -> Result<(), MediaError> {
            Ok(())
        }

        fn relink(&mut self, _asset: &AssetId, _path: &Path) -> Result<(), MediaError> {
            Ok(())
        }
    }

    #[test]
    fn mixed_drop_imports_supported_files_and_reports_skips() {
        let mut library = MediaLibrary::demo(Vec::new());
        let report = library.import_paths(
            vec![
                PathBuf::from("/tmp/take.mp4"),
                PathBuf::from("/tmp/notes.txt"),
                PathBuf::from("/tmp/voice.wav"),
            ],
            &mut Demo,
        );
        assert_eq!(report.imported, 2, "video and audio import");
        assert_eq!(report.skipped, 1, "text is skipped");
        assert_eq!(library.assets.len(), 2);
        assert_eq!(library.status, LibraryStatus::Ready);
        assert!(
            report
                .notice()
                .is_some_and(|notice| notice.contains("skipped"))
        );
    }

    #[test]
    fn removals_are_queued_and_selection_clears() {
        let mut library = MediaLibrary::demo(vec![asset("a", MediaKind::Video)]);
        library.select(Some(AssetId::from("a")));
        library.remove(&AssetId::from("a"));
        assert!(library.assets.is_empty());
        assert_eq!(library.status, LibraryStatus::Empty);
        assert_eq!(library.pending_removals, vec![AssetId::from("a")]);
    }

    #[test]
    fn panel_bounds_distinguish_a_scrub_from_a_timeline_drop() {
        let mut library = MediaLibrary::demo(Vec::new());
        assert!(library.panel_contains([200.0, 400.0]), "metric fallback");
        assert!(!library.panel_contains([470.0, 400.0]));
        library.set_panel_rect([0.0, 48.0, 320.0, 400.0]);
        assert!(library.panel_contains([300.0, 300.0]));
        assert!(
            !library.panel_contains([300.0, 500.0]),
            "below the panel is the timeline"
        );
    }

    #[test]
    fn relink_requires_every_missing_file() {
        let mut library = MediaLibrary::demo(vec![BinAsset {
            missing: true,
            ..asset("a", MediaKind::Video)
        }]);
        library.open_relink();
        library.confirm_relink();
        let relink = library.relink.as_ref().expect("dialog stays open");
        assert_eq!(
            relink.error.as_deref(),
            Some("Choose a file for every missing asset first.")
        );
        library
            .relink
            .as_mut()
            .expect("dialog")
            .choose(&AssetId::from("a"), PathBuf::from("/tmp/a.mp4"));
        library.confirm_relink();
        assert!(!library.assets[0].missing);
    }
}
