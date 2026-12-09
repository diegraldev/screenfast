//! Reading and writing the telemetry track stored next to a screen recording.
//!
//! A screen clip points at its media file through `mediaId`; the canonical
//! [`TelemetryTrack`] lives at `telemetry/<assetId>.json`. Malformed tracks are rejected here so
//! planners never see a half-valid event stream.

use crate::atomic::{ensure_dir, read_file, write_atomic};
use crate::{BundlePaths, StorageError};
use ezdit_core::{AssetId, TelemetryTrack};
use ezdit_model::{ClipId, ClipKind, Project};
use std::path::{Path, PathBuf};

/// Returns `telemetry/<assetId>.json` inside a bundle.
pub(crate) fn telemetry_path(paths: &BundlePaths, asset: &AssetId) -> PathBuf {
    paths.telemetry_path(asset)
}

/// Validates a stored track and sorts its events by time.
///
/// The top-level contract version, source, dimensions and event list must all be present; an
/// incompatible payload is an error rather than silently empty input data.
pub fn parse_telemetry(bytes: &[u8]) -> Result<TelemetryTrack, StorageError> {
    let mut track: TelemetryTrack =
        serde_json::from_slice(bytes).map_err(|error| StorageError::InvalidTelemetry {
            message: error.to_string(),
        })?;
    if track.version != 1 {
        return Err(StorageError::InvalidTelemetry {
            message: format!("it uses unsupported track version {}", track.version),
        });
    }
    if track.width == 0 || track.height == 0 {
        return Err(StorageError::InvalidTelemetry {
            message: "the captured surface has no size".to_owned(),
        });
    }
    if track.events.iter().any(|event| !event.time().is_finite()) {
        return Err(StorageError::InvalidTelemetry {
            message: "an event has an invalid time".to_owned(),
        });
    }
    track.events.sort_by(|a, b| a.time().total_cmp(&b.time()));
    Ok(track)
}

/// The take-level sidecar the recorder writes next to the media:
/// `media/<session>-telemetry.json` for the screen asset `<session>-screen`.
///
/// Recordings made before the canonical `telemetry/<assetId>.json` copy existed only have this
/// file; loaders accept it so those takes keep their cursor, clicks and keystrokes.
fn media_telemetry_path(paths: &BundlePaths, asset: &AssetId) -> PathBuf {
    let id = asset.as_str();
    let base = id.strip_suffix("-screen").unwrap_or(id);
    paths.media_dir().join(format!("{base}-telemetry.json"))
}

/// Loads the telemetry track for an asset.
pub fn load_telemetry(
    paths: &BundlePaths,
    asset: &AssetId,
) -> Result<TelemetryTrack, StorageError> {
    let path = telemetry_path(paths, asset);
    if !path.is_file() {
        let fallback = media_telemetry_path(paths, asset);
        if fallback.is_file() {
            let bytes = read_file(&fallback)?;
            return parse_telemetry(&bytes);
        }
    }
    let bytes = read_file(&path)?;
    parse_telemetry(&bytes)
}

/// Writes the telemetry track for an asset atomically.
pub fn save_telemetry(
    paths: &BundlePaths,
    asset: &AssetId,
    track: &TelemetryTrack,
) -> Result<PathBuf, StorageError> {
    ensure_dir(&paths.telemetry_dir())?;
    let bytes = serde_json::to_vec(track).map_err(|error| StorageError::InvalidTelemetry {
        message: error.to_string(),
    })?;
    let path = telemetry_path(paths, asset);
    write_atomic(&path, &bytes)?;
    Ok(path)
}

/// Returns the telemetry track for a screen clip, or `None` when the clip is not a screen clip,
/// has no media id, or its track is missing or damaged.
///
/// This mirrors the reference behaviour: telemetry is an enhancement, so a bad sidecar must never
/// stop preview, export or the inspector from opening the project.
#[must_use]
pub fn telemetry_for_clip(
    project: &Project,
    clip_id: &ClipId,
    paths: &BundlePaths,
) -> Option<TelemetryTrack> {
    let clip = project.find_clip(clip_id)?;
    if clip.kind != ClipKind::Screen {
        return None;
    }
    let asset = clip.media_id.as_ref()?;
    load_telemetry(paths, asset).ok()
}

/// Returns `true` when a telemetry sidecar exists on disk for an asset.
#[must_use]
pub fn has_telemetry(paths: &BundlePaths, asset: &AssetId) -> bool {
    Path::new(&telemetry_path(paths, asset)).is_file()
        || media_telemetry_path(paths, asset).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BundlePaths;
    use ezdit_core::{MouseButton, ProjectId, TelemetryEvent, TelemetrySource};
    use ezdit_model::Clip;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, BundlePaths) {
        let dir = tempfile::tempdir().expect("temp dir");
        let paths = BundlePaths::new(dir.path().join("Demo.ezdit"));
        paths.ensure_layout().expect("layout");
        (dir, paths)
    }

    fn track() -> TelemetryTrack {
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events.push(TelemetryEvent::Move {
            t: 2.0,
            x: 0.5,
            y: 0.5,
        });
        track.events.push(TelemetryEvent::Down {
            t: 1.0,
            x: 0.25,
            y: 0.75,
            button: MouseButton::Left,
        });
        track
    }

    #[test]
    fn save_and_load_round_trips_and_sorts_events() {
        let (_dir, paths) = fixture();
        let asset = AssetId::from("a1");
        let path = save_telemetry(&paths, &asset, &track()).expect("save");
        assert_eq!(path, paths.telemetry_dir().join("a1.json"));

        let loaded = load_telemetry(&paths, &asset).expect("load");
        assert_eq!(loaded.width, 1920);
        assert_eq!(loaded.events.len(), 2);
        assert!(loaded.events[0].time() <= loaded.events[1].time());
        assert!(has_telemetry(&paths, &asset));
    }

    #[test]
    fn media_folder_sidecar_is_found_for_screen_assets() {
        // Takes recorded before the canonical sidecar existed only wrote
        // `media/<session>-telemetry.json`; the loader must still find the cursor track.
        let (_dir, paths) = fixture();
        let asset = AssetId::from("rec-42-screen");
        let bytes = serde_json::to_vec(&track()).expect("json");
        std::fs::write(paths.media_dir().join("rec-42-telemetry.json"), bytes)
            .expect("write media sidecar");

        let loaded = load_telemetry(&paths, &asset).expect("media sidecar loads");
        assert_eq!(loaded.events.len(), 2);
        assert!(has_telemetry(&paths, &asset));
    }

    #[test]
    fn invalid_json_is_a_readable_error() {
        let (_dir, paths) = fixture();
        let path = paths.telemetry_path(&AssetId::from("a1"));
        fs::write(&path, b"{ nope").expect("write");
        let error = load_telemetry(&paths, &AssetId::from("a1")).expect_err("must fail");
        assert!(matches!(error, StorageError::InvalidTelemetry { .. }));
        assert!(
            error
                .to_string()
                .starts_with("This recording's input data is damaged")
        );
    }

    #[test]
    fn an_unknown_version_is_rejected() {
        let mut track = track();
        track.version = 99;
        let bytes = serde_json::to_vec(&track).expect("json");
        let error = parse_telemetry(&bytes).expect_err("must fail");
        assert!(error.to_string().contains("unsupported track version"));
    }

    #[test]
    fn clip_lookup_only_returns_screen_telemetry() {
        let (_dir, paths) = fixture();
        let asset = AssetId::from("a1");
        save_telemetry(&paths, &asset, &track()).expect("save");

        let mut project = Project::blank(ProjectId::from("p1"), "Demo");
        let clip = Clip {
            id: ClipId::from("c1"),
            name: "Screen".to_owned(),
            kind: ClipKind::Screen,
            start: 0.0,
            duration: 5.0,
            source_in: 0.0,
            media_id: Some(asset.clone()),
            transform: Default::default(),
            keyframes: Default::default(),
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: Default::default(),
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: serde_json::Map::new(),
        };
        let track_id = ezdit_core::TrackId::from("t1");
        project.tracks.push(ezdit_model::Track {
            id: track_id,
            kind: Default::default(),
            name: String::new(),
            muted: false,
            locked: false,
            clips: vec![clip],
            extra: serde_json::Map::new(),
        });

        let found = telemetry_for_clip(&project, &ClipId::from("c1"), &paths).expect("track");
        assert_eq!(found.events.len(), 2);

        let missing = telemetry_for_clip(&project, &ClipId::from("nope"), &paths);
        assert!(missing.is_none());
    }
}
