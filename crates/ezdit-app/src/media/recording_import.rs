//! Bridge a finished capture take into media-bin assets and timeline placement.
//!
//! Mirrors `src/app/media/recordingImport.ts`: capture owns the files and their metadata, this
//! module adapts each source to [`BinAsset`], [`ProjectAsset`] and [`PlacementAsset`] without
//! touching disk. The shell resolves paths (and fingerprints) once, then
//! [`crate::flows::recording`] commits the whole take as a single undo entry.

use std::path::PathBuf;

use ezdit_capture::{AssetKind, RecordedAsset, RecordingResult};
use ezdit_core::TelemetryTrack;
use ezdit_editor::placement::PlacementAsset;
use ezdit_model::{AssetId, AssetMetadata, ClipKind, MediaKind, ProjectAsset};

use super::library::{AssetSource, BinAsset, base_name};

/// Where the bytes for one recorded source ended up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeFile {
    /// The file is on disk and already fingerprinted.
    Ready {
        /// Absolute or bundle-relative path to the file.
        path: PathBuf,
        /// Stable content fingerprint from `ezdit-storage`.
        fingerprint: String,
    },
    /// The recorder never wrote the file.
    Missing,
    /// The file exists but could not be read.
    Failed,
}

/// One recorded source whose file could be read.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedRecordingAsset {
    /// Capture's asset record.
    pub recorded: RecordedAsset,
    /// Resolved file path.
    pub path: PathBuf,
    /// Stable content fingerprint.
    pub fingerprint: String,
}

impl ImportedRecordingAsset {
    /// The media-bin kind for a capture source.
    #[must_use]
    pub fn media_kind(&self) -> MediaKind {
        recording_media_kind(self.recorded.kind)
    }

    /// The timeline clip kind for a capture source.
    #[must_use]
    pub fn clip_kind(&self) -> ClipKind {
        recording_clip_kind(self.recorded.kind)
    }

    /// The stable asset id, shared by the bin and the placed clips.
    #[must_use]
    pub fn asset_id(&self) -> AssetId {
        AssetId::from(self.recorded.id.clone())
    }

    /// The display name without its extension.
    #[must_use]
    pub fn name(&self) -> String {
        let file_name = base_name(&self.recorded.file_name);
        if !file_name.is_empty() {
            return file_name;
        }
        let path_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .map(base_name)
            .unwrap_or_default();
        if path_name.is_empty() {
            "Recording".to_owned()
        } else {
            path_name
        }
    }

    /// The media-bin card for this source.
    #[must_use]
    pub fn to_bin_asset(&self) -> BinAsset {
        let kind = self.media_kind();
        BinAsset {
            id: self.asset_id(),
            name: self.name(),
            kind,
            duration: self.recorded.duration,
            width: self.recorded.width.unwrap_or(0),
            height: self.recorded.height.unwrap_or(0),
            // Audio sources are audio; screen/webcam files carry audio only when
            // finalisation muxed the paired WAV in (`RecordedAsset::has_audio`).
            has_audio: kind == MediaKind::Audio || self.recorded.has_audio,
            file_size: self.recorded.bytes,
            path: Some(self.path.clone()),
            missing: false,
            source: AssetSource::Import,
        }
    }

    /// The persisted project record for this source.
    #[must_use]
    pub fn to_project_asset(&self) -> ProjectAsset {
        let kind = self.media_kind();
        ProjectAsset {
            id: self.asset_id(),
            name: self.recorded.file_name.clone(),
            rel_path: None,
            abs_path: Some(self.path.to_string_lossy().into_owned()),
            fingerprint: self.fingerprint.clone(),
            metadata: AssetMetadata {
                kind,
                duration: self.recorded.duration,
                width: self.recorded.width.unwrap_or(0),
                height: self.recorded.height.unwrap_or(0),
                fps: None,
                video_codec: None,
                // Embedded recording audio is muxed as AAC (see `mux_take_audio`); standalone
                // WAV assets keep no codec label (they are float PCM until probed).
                audio_codec: (kind == MediaKind::Video && self.recorded.has_audio)
                    .then(|| "aac".to_owned()),
                has_video: kind == MediaKind::Video,
                has_audio: kind == MediaKind::Audio || self.recorded.has_audio,
                rotation: 0,
                sample_rate: None,
                channels: None,
                bitrate: None,
                file_size: self.recorded.bytes,
                mime_type: self.recorded.mime_type.clone(),
            },
            extra: serde_json::Map::new(),
        }
    }

    /// The placement input for this source.
    #[must_use]
    pub fn to_placement_asset(&self) -> PlacementAsset {
        PlacementAsset {
            id: self.asset_id(),
            name: self.name(),
            kind: self.media_kind(),
            clip_kind: Some(self.clip_kind()),
            duration: (self.recorded.duration > 0.0).then_some(self.recorded.duration),
            start_offset: self.recorded.start_offset,
            width: self.recorded.width,
            height: self.recorded.height,
            volume: None,
        }
    }
}

/// A take adapted for the editor: readable sources plus what could not be imported.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordingImport {
    /// Sources whose files could be read.
    pub ready: Vec<ImportedRecordingAsset>,
    /// Sources whose file was never written.
    pub missing: Vec<AssetKind>,
    /// Sources whose file could not be read.
    pub failed: Vec<AssetKind>,
    /// Take duration in seconds, from capture.
    pub duration: f64,
    /// Input telemetry recorded alongside the take.
    pub telemetry: TelemetryTrack,
}

impl RecordingImport {
    /// The screen source, which carries auto-zoom, keys and SFX.
    #[must_use]
    pub fn screen(&self) -> Option<&ImportedRecordingAsset> {
        self.ready
            .iter()
            .find(|asset| asset.recorded.kind == AssetKind::Screen)
    }

    /// One readable line naming what could not be imported, or `None` when everything worked.
    #[must_use]
    pub fn warning(&self) -> Option<String> {
        let mut problems = Vec::new();
        for kind in &self.missing {
            problems.push(format!(
                "the {} file was missing",
                recording_asset_label(*kind)
            ));
        }
        for kind in &self.failed {
            problems.push(format!(
                "the {} could not be read",
                recording_asset_label(*kind)
            ));
        }
        if problems.is_empty() {
            return None;
        }
        Some(format!(
            "{}. The rest of the take is on the timeline.",
            problems.join("; ")
        ))
    }
}

/// The media-bin kind for a capture source.
#[must_use]
pub fn recording_media_kind(kind: AssetKind) -> MediaKind {
    match kind {
        AssetKind::Mic | AssetKind::SystemAudio => MediaKind::Audio,
        AssetKind::Screen | AssetKind::Webcam => MediaKind::Video,
    }
}

/// The timeline clip kind for a capture source.
#[must_use]
pub fn recording_clip_kind(kind: AssetKind) -> ClipKind {
    match kind {
        AssetKind::Screen => ClipKind::Screen,
        AssetKind::Webcam => ClipKind::Webcam,
        AssetKind::Mic | AssetKind::SystemAudio => ClipKind::Audio,
    }
}

/// The user-facing label for a capture source.
#[must_use]
pub fn recording_asset_label(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Screen => "screen recording",
        AssetKind::Webcam => "camera recording",
        AssetKind::Mic => "microphone recording",
        AssetKind::SystemAudio => "system audio",
    }
}

/// Resolves every source of a finished take through `resolve`.
///
/// Sources the recording did not include are skipped, not warned about. The screen source is
/// always attempted because every take has one.
#[must_use]
pub fn import_recording(
    result: &RecordingResult,
    mut resolve: impl FnMut(&RecordedAsset) -> TakeFile,
) -> RecordingImport {
    let mut ready = Vec::new();
    let mut missing = Vec::new();
    let mut failed = Vec::new();
    let sources = [
        Some(&result.screen),
        result.webcam.as_ref(),
        result.mic.as_ref(),
        result.system_audio.as_ref(),
    ];
    for source in sources.into_iter().flatten() {
        match resolve(source) {
            TakeFile::Ready { path, fingerprint } => ready.push(ImportedRecordingAsset {
                recorded: source.clone(),
                path,
                fingerprint,
            }),
            TakeFile::Missing => missing.push(source.kind),
            TakeFile::Failed => failed.push(source.kind),
        }
    }
    RecordingImport {
        ready,
        missing,
        failed,
        duration: result.duration,
        telemetry: result.telemetry.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::TelemetryTrack;

    fn asset(kind: AssetKind, id: &str, file_name: &str) -> RecordedAsset {
        RecordedAsset {
            start_offset: 0.0,
            id: id.to_owned(),
            kind,
            mime_type: "video/mp4".to_owned(),
            file_name: file_name.to_owned(),
            bytes: 512,
            duration: 4.5,
            width: (kind == AssetKind::Screen).then_some(1920),
            height: (kind == AssetKind::Screen).then_some(1080),
            has_audio: false,
        }
    }

    fn imported(kind: AssetKind) -> ImportedRecordingAsset {
        ImportedRecordingAsset {
            recorded: asset(kind, &format!("{kind:?}"), "Clip 1.mp4"),
            path: PathBuf::from("/tmp/clip.mp4"),
            fingerprint: "fp".to_owned(),
        }
    }

    #[test]
    fn capture_sources_map_to_bin_and_clip_kinds() {
        assert_eq!(recording_media_kind(AssetKind::Screen), MediaKind::Video);
        assert_eq!(recording_media_kind(AssetKind::Webcam), MediaKind::Video);
        assert_eq!(recording_media_kind(AssetKind::Mic), MediaKind::Audio);
        assert_eq!(
            recording_media_kind(AssetKind::SystemAudio),
            MediaKind::Audio
        );
        assert_eq!(recording_clip_kind(AssetKind::Screen), ClipKind::Screen);
        assert_eq!(recording_clip_kind(AssetKind::Webcam), ClipKind::Webcam);
        assert_eq!(recording_clip_kind(AssetKind::Mic), ClipKind::Audio);
        assert_eq!(recording_asset_label(AssetKind::Screen), "screen recording");
        assert_eq!(
            recording_asset_label(AssetKind::Mic),
            "microphone recording"
        );
    }

    #[test]
    fn a_recorded_source_becomes_a_bin_card_and_a_project_asset() {
        let source = imported(AssetKind::Screen);
        let bin = source.to_bin_asset();
        assert_eq!(bin.id, AssetId::from("Screen"));
        assert_eq!(bin.name, "Clip 1");
        assert_eq!(bin.kind, MediaKind::Video);
        assert_eq!(bin.duration, 4.5);
        assert_eq!((bin.width, bin.height), (1920, 1080));
        assert_eq!(bin.file_size, 512);
        assert!(!bin.missing);

        let project = source.to_project_asset();
        assert_eq!(project.id, AssetId::from("Screen"));
        assert_eq!(project.name, "Clip 1.mp4");
        assert_eq!(project.fingerprint, "fp");
        assert_eq!(project.metadata.kind, MediaKind::Video);
        assert!(project.metadata.has_video);
        assert_eq!(project.metadata.duration, 4.5);

        let placement = source.to_placement_asset();
        assert_eq!(placement.clip_kind, Some(ClipKind::Screen));
        assert_eq!(placement.duration, Some(4.5));
    }

    #[test]
    fn a_video_with_embedded_audio_reports_has_audio_everywhere() {
        // After finalisation muxes system audio into screen.mp4, the screen asset must say
        // so on the bin card and in project metadata — that flag is what the inspector's
        // compact audio card and the audio engine's decode gate read.
        let mut source = imported(AssetKind::Screen);
        source.recorded.has_audio = true;
        assert!(source.to_bin_asset().has_audio);
        let project = source.to_project_asset();
        assert!(project.metadata.has_audio);
        assert!(project.metadata.has_video);
        assert_eq!(project.metadata.audio_codec.as_deref(), Some("aac"));

        let silent = imported(AssetKind::Screen);
        assert!(!silent.to_bin_asset().has_audio);
        assert!(!silent.to_project_asset().metadata.has_audio);
    }

    #[test]
    fn a_late_starting_source_carries_its_offset_into_placement() {
        // A webcam that warmed up for a second after the take started must be placed a second
        // into the timeline (its first-frame delay), not shifted early against the mic.
        let mut source = imported(AssetKind::Webcam);
        source.recorded.start_offset = 1.05;
        let placement = source.to_placement_asset();
        assert_eq!(placement.clip_kind, Some(ClipKind::Webcam));
        assert!((placement.start_offset - 1.05).abs() < 1e-9);
    }

    #[test]
    fn a_take_names_every_source_it_could_not_import() {
        let clean = RecordingImport {
            ready: vec![imported(AssetKind::Screen)],
            missing: Vec::new(),
            failed: Vec::new(),
            duration: 4.5,
            telemetry: TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1920, 1080),
        };
        assert!(clean.warning().is_none());

        let partial = RecordingImport {
            ready: vec![imported(AssetKind::Screen)],
            missing: vec![AssetKind::SystemAudio],
            failed: vec![AssetKind::Webcam],
            duration: 4.5,
            telemetry: TelemetryTrack::new(ezdit_core::TelemetrySource::Companion, 1920, 1080),
        };
        let warning = partial.warning().expect("warning");
        assert!(warning.contains("the system audio file was missing"));
        assert!(warning.contains("the camera recording could not be read"));
        assert!(warning.ends_with("The rest of the take is on the timeline."));
    }
}
