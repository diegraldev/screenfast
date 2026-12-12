//! The blocking OS file dialog.
//!
//! Called from the app's IO worker, never from `view`. `rfd` picks the platform's native dialog
//! (XDG portal on Linux, `NSOpenPanel` on macOS, `IFileDialog` on Windows).

use std::path::PathBuf;

/// Extensions the media picker offers, matching [`super::library::is_supported_media_path`].
const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "webm", "m4v", "mkv", "png", "jpg", "jpeg", "webp", "gif", "mp3", "wav", "m4a",
    "aac", "ogg", "flac",
];

/// Opens the native media picker and returns the chosen files, or an empty list on cancel.
#[must_use]
pub fn pick_media_files() -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Import media")
        .add_filter("Video, image or audio", MEDIA_EXTENSIONS)
        .pick_files()
        .unwrap_or_default()
}

/// Opens a picker for one custom background file (image or video only).
#[must_use]
pub fn pick_background_file(kind: ezdit_model::BackgroundType) -> Option<PathBuf> {
    let (title, extensions): (&str, &[&str]) = match kind {
        ezdit_model::BackgroundType::Video => (
            "Upload background video",
            &["mp4", "mov", "webm", "m4v", "mkv"],
        ),
        _ => (
            "Upload background image",
            &["png", "jpg", "jpeg", "webp", "gif"],
        ),
    };
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("Background media", extensions)
        .pick_file()
}

/// Opens a picker for one relink target.
#[must_use]
pub fn pick_relink_file(asset_name: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(format!("Relink {asset_name}"))
        .add_filter("Video, image or audio", MEDIA_EXTENSIONS)
        .pick_file()
}
