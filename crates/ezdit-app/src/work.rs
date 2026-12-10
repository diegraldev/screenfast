//! Background workers: every blocking operation the shell needs, off the UI thread.
//!
//! One [`WorkerEvent`] channel feeds `App::poll`. Each `spawn_*` helper owns
//! a short-lived thread (the import picker, an export, a caption run, the
//! microphone) except the project library, which is a resident thread owning
//! the [`DiskLibrary`] behind a command channel. Workers never touch Rune
//! state; they send plain data back and `poll` applies it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};

use ezdit_audio::PlaybackEngine;
use ezdit_core::{AssetId, ProjectId};
use ezdit_export::{
    CancelToken, CapabilityOptions, ExportCallbacks, ExportFormat, ExportOptions, ExportProgress,
    ExportSettings, ExportTarget, probe_capabilities,
};
use ezdit_media::MediaEngine;
use ezdit_ml::hex::{HexClient, HexError, HexStatus};
use ezdit_model::{AssetMetadata, Project, ProjectAsset};

use crate::dialogs::export::{Capabilities as DialogCapabilities, Codec, Summary as ExportSummary};
use crate::engines::{EngineAudioSource, EngineExportMedia};
use crate::flows::captions::{CaptionOptions, GeneratedCaptions};
use crate::media::library::BinAsset;
use crate::media::picker::pick_media_files;
use crate::projects::ProjectSummary;
use crate::projects::library::{DiskLibrary, ProjectProvider};
use crate::projects::menu::{ProjectAction, ProjectOutcome, execute};

/// One media file after probing: the bin card plus the persisted record.
#[derive(Clone, Debug)]
pub struct ImportedMedia {
    /// The media-bin card.
    pub bin: BinAsset,
    /// The project asset record.
    pub project_asset: ProjectAsset,
}

/// A finished voiceover take, before it joins the timeline.
#[derive(Clone, Debug)]
pub struct VoiceoverTake {
    /// WAV file written by the capture thread.
    pub path: PathBuf,
    /// Recorded seconds.
    pub duration: f64,
    /// File size in bytes.
    pub bytes: u64,
    /// Sample rate of the capture.
    pub sample_rate: u32,
    /// Channel count of the capture.
    pub channels: u16,
}

/// Everything a worker can report back to the UI thread.
pub enum WorkerEvent {
    /// Import finished (picker or dropped files).
    Imported {
        /// Media that probed and registered successfully.
        imported: Vec<ImportedMedia>,
        /// Files skipped as unsupported.
        skipped: usize,
        /// First failure, already user-readable.
        error: Option<String>,
    },
    /// Assets from an opened project were registered with the media engine.
    AssetsRegistered(usize),
    /// The recent-projects list changed.
    ProjectList(Vec<ProjectSummary>),
    /// A project document was loaded (new, opened, duplicated, picked).
    ProjectLoaded {
        /// The loaded document.
        project: Box<Project>,
        /// Its library row, when it has one.
        summary: Option<ProjectSummary>,
    },
    /// A project was renamed.
    ProjectRenamed(ProjectSummary),
    /// A project was deleted from the library.
    ProjectDeleted(ProjectId),
    /// A project-library operation failed, user-readable.
    ProjectError(String),
    /// Encoder probe finished for the export dialog.
    ExportCapabilitiesReady {
        /// Export run the probe belongs to.
        generation: u64,
        /// Mapped dialog capabilities.
        capabilities: DialogCapabilities,
    },
    /// Live export progress.
    ExportProgress {
        /// Export run it belongs to.
        generation: u64,
        /// Completed fraction.
        ratio: f64,
        /// Seconds remaining, when estimable.
        eta: Option<f64>,
        /// Frames encoded so far.
        done: u64,
    },
    /// Export finished.
    ExportDone {
        /// Export run it belongs to.
        generation: u64,
        /// Finished-file summary for the dialog.
        summary: ExportSummary,
    },
    /// Export failed or was cancelled.
    ExportFailed {
        /// Export run it belongs to.
        generation: u64,
        /// User-readable message.
        message: String,
    },
    /// The user picked an export folder.
    ExportDirChosen(Option<PathBuf>),
    /// Hex detection result for the captions dialog.
    CaptionsHexStatus(Result<HexStatus, HexError>),
    /// Transcription progress.
    CaptionsProgress {
        /// Caption run it belongs to.
        generation: u64,
        /// Completed fraction.
        ratio: f64,
        /// Current step label.
        message: String,
    },
    /// Transcription finished; captions are not committed yet.
    CaptionsDone {
        /// Caption run it belongs to.
        generation: u64,
        /// Generated captions (thread-safe snapshot, applied by the UI).
        generated: Box<GeneratedCaptions>,
    },
    /// Hex detection or transcription failed.
    CaptionsFailed {
        /// Caption run it belongs to.
        generation: u64,
        /// User-readable message.
        message: String,
    },
    /// The microphone opened and the take is rolling.
    VoiceoverStarted,
    /// The take stopped and its WAV is on disk.
    VoiceoverStopped(Box<VoiceoverTake>),
    /// Microphone capture failed.
    VoiceoverFailed(String),
    /// An explicit save flush finished.
    SaveFlushed(Result<(), String>),
    /// The playback engine finished starting (or failed to).
    AudioEngineReady {
        /// The engine, when the output device opened.
        engine: Option<Box<PlaybackEngine>>,
        /// User-readable failure otherwise.
        error: Option<String>,
    },
}

fn spawn_thread(name: &'static str, body: impl FnOnce() + Send + 'static) {
    if let Err(error) = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
    {
        tracing::error!(%error, "could not start worker thread {name}");
    }
}

// ---------------------------------------------------------------------------
// Media import

/// Opens the native picker on a worker, then probes what was chosen.
pub fn spawn_import_picker(events: Sender<WorkerEvent>, engine: Arc<MediaEngine>) {
    spawn_thread("ezdit-import", move || {
        let paths = pick_media_files();
        probe_paths(paths, &engine, &events);
    });
}

/// Probes dropped paths on a worker.
pub fn spawn_import_paths(
    paths: Vec<PathBuf>,
    events: Sender<WorkerEvent>,
    engine: Arc<MediaEngine>,
) {
    spawn_thread("ezdit-import", move || probe_paths(paths, &engine, &events));
}

fn probe_paths(paths: Vec<PathBuf>, engine: &MediaEngine, events: &Sender<WorkerEvent>) {
    let mut imported = Vec::new();
    let mut skipped = 0_usize;
    let mut error: Option<String> = None;
    for path in paths {
        if crate::media::library::media_kind_for_path(&path).is_none() {
            skipped += 1;
            continue;
        }
        match engine.import(&path) {
            Ok((asset_id, metadata)) => {
                imported.push(imported_media(asset_id, &path, &metadata));
            }
            Err(probe_error) => {
                error.get_or_insert_with(|| {
                    format!("Could not import {}: {probe_error}", path.display())
                });
            }
        }
    }
    let _ = events.send(WorkerEvent::Imported {
        imported,
        skipped,
        error,
    });
}

fn imported_media(asset_id: AssetId, path: &Path, metadata: &AssetMetadata) -> ImportedMedia {
    let fingerprint = ezdit_storage::fingerprint_file(path).unwrap_or_default();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "media".to_owned());
    ImportedMedia {
        bin: BinAsset {
            id: asset_id.clone(),
            name: crate::media::library::display_name(&file_name),
            kind: metadata.kind,
            duration: metadata.duration,
            width: metadata.width,
            height: metadata.height,
            has_audio: metadata.has_audio,
            file_size: metadata.file_size,
            path: Some(path.to_path_buf()),
            missing: false,
            source: crate::media::library::AssetSource::Import,
        },
        project_asset: ProjectAsset {
            id: asset_id,
            name: file_name,
            rel_path: None,
            abs_path: Some(path.to_string_lossy().into_owned()),
            fingerprint,
            metadata: metadata.clone(),
            extra: Default::default(),
        },
    }
}

/// Registers already-known asset files (opened project) with the engine.
pub fn spawn_register_assets(
    events: Sender<WorkerEvent>,
    engine: Arc<MediaEngine>,
    assets: Vec<(AssetId, PathBuf, AssetMetadata)>,
) {
    spawn_thread("ezdit-register-media", move || {
        let mut count = 0_usize;
        for (id, path, metadata) in assets {
            if path.is_file() && engine.register(id, &path, metadata).is_ok() {
                count += 1;
            }
        }
        let _ = events.send(WorkerEvent::AssetsRegistered(count));
    });
}

// ---------------------------------------------------------------------------
// Project library (resident worker)

/// Commands for the project-library thread.
pub enum ProjectCommand {
    /// Run one menu action.
    Action(ProjectAction),
    /// Re-read the recent list.
    List,
    /// File the current document in the library if needed.
    Ensure(Box<Project>),
}

/// Starts the library thread and returns its command sender.
pub fn spawn_project_worker(
    app_data: PathBuf,
    root: PathBuf,
    events: Sender<WorkerEvent>,
) -> Sender<ProjectCommand> {
    let (commands, receiver) = channel::<ProjectCommand>();
    spawn_thread("ezdit-projects", move || {
        run_project_worker(receiver, &app_data, &root, &events);
    });
    commands
}

fn run_project_worker(
    commands: Receiver<ProjectCommand>,
    app_data: &Path,
    root: &Path,
    events: &Sender<WorkerEvent>,
) {
    let mut library = match DiskLibrary::open(app_data, root) {
        Ok(library) => library,
        Err(error) => {
            let _ = events.send(WorkerEvent::ProjectError(error.to_string()));
            return;
        }
    };
    let send_list = |library: &DiskLibrary, events: &Sender<WorkerEvent>| match library.list() {
        Ok(list) => {
            let _ = events.send(WorkerEvent::ProjectList(list));
        }
        Err(error) => {
            let _ = events.send(WorkerEvent::ProjectError(error.to_string()));
        }
    };
    send_list(&library, events);

    for command in commands {
        match command {
            ProjectCommand::List => send_list(&library, events),
            ProjectCommand::Ensure(project) => match library.ensure_project(&project) {
                Ok(_) => send_list(&library, events),
                Err(error) => {
                    let _ = events.send(WorkerEvent::ProjectError(error.to_string()));
                }
            },
            ProjectCommand::Action(ProjectAction::OpenFolder) => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Open project folder")
                    .pick_folder()
                {
                    match ezdit_storage::Bundle::open(&path) {
                        Ok(bundle) => match ezdit_storage::ProjectBundle::load(&bundle) {
                            Ok(project) => {
                                let summary = crate::projects::ProjectSummary {
                                    id: project.id.clone(),
                                    name: project.name.clone(),
                                    path: path.clone(),
                                    updated_at: project.updated_at.clone(),
                                };
                                let _ = events.send(WorkerEvent::ProjectLoaded {
                                    project: Box::new(project),
                                    summary: Some(summary),
                                });
                            }
                            Err(error) => {
                                let _ = events.send(WorkerEvent::ProjectError(error.to_string()));
                            }
                        },
                        Err(error) => {
                            let _ = events.send(WorkerEvent::ProjectError(error.to_string()));
                        }
                    }
                }
            }
            ProjectCommand::Action(action) => match execute(&mut library, &action) {
                Ok(ProjectOutcome::Opened(summary)) => {
                    match library.open(&summary.id) {
                        Ok(project) => {
                            let _ = events.send(WorkerEvent::ProjectLoaded {
                                project: Box::new(project),
                                summary: Some(summary),
                            });
                        }
                        Err(error) => {
                            let _ = events.send(WorkerEvent::ProjectError(error.to_string()));
                        }
                    }
                    send_list(&library, events);
                }
                Ok(ProjectOutcome::Loaded(project)) => {
                    let summary = library
                        .list()
                        .ok()
                        .and_then(|list| list.into_iter().find(|entry| entry.id == project.id));
                    let _ = events.send(WorkerEvent::ProjectLoaded { project, summary });
                }
                Ok(ProjectOutcome::Renamed(summary)) => {
                    let _ = events.send(WorkerEvent::ProjectRenamed(summary));
                    send_list(&library, events);
                }
                Ok(ProjectOutcome::Deleted(id)) => {
                    let _ = events.send(WorkerEvent::ProjectDeleted(id));
                    send_list(&library, events);
                }
                Ok(ProjectOutcome::Revealed(_)) => {}
                Ok(ProjectOutcome::PickFolder) => {}
                Err(error) => {
                    let _ = events.send(WorkerEvent::ProjectError(error.to_string()));
                }
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Export

/// Probes encoders for the export dialog on a worker.
pub fn spawn_export_probe(
    events: Sender<WorkerEvent>,
    generation: u64,
    options: CapabilityOptions,
) {
    spawn_thread("ezdit-export-probe", move || {
        // The dialog needs every codec tile lit up, so it opts into the full scan;
        // the export path itself probes lazily and stops at the first verified encoder.
        let mut options = options;
        options.full_probe = Some(true);
        let probed = probe_capabilities(&options);
        let mut capabilities = DialogCapabilities {
            h264: false,
            hevc: false,
            av1: false,
            gif: false,
            encoder_badge: "Software",
        };
        for candidate in &probed.candidates {
            if !candidate.video_supported {
                continue;
            }
            match candidate.video_codec.as_str() {
                "h264" => capabilities.h264 = true,
                "hevc" => capabilities.hevc = true,
                "av1" => capabilities.av1 = true,
                "gif" => capabilities.gif = true,
                _ => {}
            }
        }
        if let Some(chosen) = &probed.chosen {
            capabilities.encoder_badge =
                hardware_badge(&chosen.encoder, &chosen.hardware_acceleration);
        }
        let _ = events.send(WorkerEvent::ExportCapabilitiesReady {
            generation,
            capabilities,
        });
    });
}

/// Runs one export on a worker, reporting live progress.
#[allow(clippy::too_many_arguments)]
pub fn spawn_export(
    events: Sender<WorkerEvent>,
    generation: u64,
    engine: Arc<MediaEngine>,
    project: Project,
    settings: ExportSettings,
    cancel: CancelToken,
) {
    spawn_thread("ezdit-export", move || {
        let mut settings = settings;
        // The GIF preset renames the output to `.gif`; honour that here so a GIF
        // export stays a GIF even though the shell defaults the format to MP4.
        let target_is_gif = settings
            .filename
            .as_deref()
            .is_some_and(|name| name.to_ascii_lowercase().ends_with(".gif"))
            || matches!(
                settings.target.as_ref(),
                Some(ExportTarget::File { path }) if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
            );
        if target_is_gif {
            settings.format = Some(ExportFormat::Gif);
        }
        // Captions on by default when the project has any and no explicit choice
        // was made (the dialog toggle writes an explicit Some(false) to opt out).
        if settings.export_captions.is_none()
            && !project.captions.is_empty()
            && settings.format != Some(ExportFormat::Gif)
        {
            settings.export_captions = Some(true);
        }
        if let Some(ExportTarget::File { path }) = settings.target.as_ref()
            && let Some(parent) = path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            let _ = events.send(WorkerEvent::ExportFailed {
                generation,
                message: format!(
                    "Could not create the export folder {}: {error}",
                    parent.display()
                ),
            });
            return;
        }
        let media = EngineExportMedia::new(engine);
        let progress_events = events.clone();
        let on_progress = move |progress: &ExportProgress| {
            let _ = progress_events.send(WorkerEvent::ExportProgress {
                generation,
                ratio: progress.percent,
                eta: progress.eta_seconds,
                done: progress.frame,
            });
        };
        let callbacks = ExportCallbacks {
            on_progress: Some(&on_progress),
            on_phase: None,
            on_warning: None,
        };
        let options = ExportOptions {
            settings,
            media: &media,
            matte_source: None,
            cursor: None,
            cancel: Some(&cancel),
            scratch_dir: None,
        };
        match ezdit_export::export_project(&project, &options, &callbacks) {
            Ok(result) => {
                tracing::info!(
                    probe_ms = result.timings.probe_ms,
                    gpu_init_ms = result.timings.gpu_init_ms,
                    "export finished"
                );
                let _ = events.send(WorkerEvent::ExportDone {
                    generation,
                    summary: ExportSummary {
                        filename: result.filename,
                        bytes: result.bytes,
                        frames: result.frames,
                        codec: codec_from_name(&result.codec),
                        millis: result.milliseconds,
                        warnings: result.warnings,
                    },
                });
            }
            Err(error) => {
                let _ = events.send(WorkerEvent::ExportFailed {
                    generation,
                    message: error.to_string(),
                });
            }
        }
    });
}

fn codec_from_name(name: &str) -> Codec {
    let lower = name.to_ascii_lowercase();
    if lower.contains("gif") {
        Codec::Gif
    } else if lower.contains("hevc") || lower.contains("265") {
        Codec::Hevc
    } else if lower.contains("av1") {
        Codec::Av1
    } else {
        Codec::H264
    }
}

/// Human-readable hardware badge for the export dialog, e.g. `"Hardware · NVENC"`.
fn hardware_badge(encoder: &str, hardware_acceleration: &str) -> &'static str {
    if hardware_acceleration != "prefer-hardware" {
        return "Software";
    }
    let lower = encoder.to_ascii_lowercase();
    if lower.contains("nvenc") {
        "Hardware · NVENC"
    } else if lower.contains("qsv") {
        "Hardware · Quick Sync"
    } else if lower.contains("vaapi") {
        "Hardware · VAAPI"
    } else if lower.contains("amf") {
        "Hardware · AMD AMF"
    } else if lower.contains("videotoolbox") {
        "Hardware · VideoToolbox"
    } else if lower.contains("vulkan") {
        "Hardware · Vulkan"
    } else {
        "Hardware"
    }
}

/// Opens the folder picker for the export output on a worker.
pub fn spawn_export_dir_picker(events: Sender<WorkerEvent>) {
    spawn_thread("ezdit-export-picker", move || {
        let chosen = rfd::FileDialog::new()
            .set_title("Choose export folder")
            .pick_folder();
        let _ = events.send(WorkerEvent::ExportDirChosen(chosen));
    });
}

/// Reveals a file or folder in the OS file manager (fire-and-forget thread).
pub fn spawn_reveal(path: PathBuf) {
    spawn_thread("ezdit-reveal", move || {
        if let Err(error) = crate::projects::reveal::reveal(&path) {
            tracing::warn!(%error, "could not reveal export");
        }
    });
}

// ---------------------------------------------------------------------------
// Captions (Hex)

/// Detects Hex and reads its model/backend status on a worker.
pub fn spawn_captions_hex_status(events: Sender<WorkerEvent>) {
    spawn_thread("ezdit-captions-hex-status", move || {
        let _ = events.send(WorkerEvent::CaptionsHexStatus(
            ezdit_ml::hex_status_with_pipeline(),
        ));
    });
}

/// Starts Hex (`hex start`) on a worker, then re-probes it so the card refreshes.
pub fn spawn_captions_hex_start(events: Sender<WorkerEvent>) {
    spawn_thread("ezdit-captions-hex-start", move || {
        let result = ezdit_ml::start_hex().and_then(|()| ezdit_ml::hex_status_with_pipeline());
        let _ = events.send(WorkerEvent::CaptionsHexStatus(result));
    });
}

/// The program and arguments that open `url` in the default browser.
#[must_use]
pub fn open_url_command(url: &str) -> (&'static str, Vec<String>) {
    if cfg!(target_os = "macos") {
        ("open", vec![url.to_owned()])
    } else if cfg!(windows) {
        (
            "rundll32",
            vec!["url.dll,FileProtocolHandler".to_owned(), url.to_owned()],
        )
    } else {
        ("xdg-open", vec![url.to_owned()])
    }
}

/// Opens `url` in the default browser from a worker thread.
pub fn spawn_open_url(url: &'static str) {
    spawn_thread("ezdit-open-url", move || {
        let (program, args) = open_url_command(url);
        if let Err(error) = Command::new(program).args(&args).spawn() {
            tracing::warn!(%error, url, "could not open url");
        }
    });
}

/// Mixes, transcribes with Hex and lays out captions on a worker. The UI commits
/// the returned captions as one undo entry when the done event lands.
pub fn spawn_captions_generate(
    events: Sender<WorkerEvent>,
    generation: u64,
    engine: Arc<MediaEngine>,
    project: Project,
    language: Option<String>,
    cancel: Arc<AtomicBool>,
) {
    spawn_thread("ezdit-captions-generate", move || {
        let client = match HexClient::detect() {
            Ok(client) => client,
            Err(error) => {
                let _ = events.send(WorkerEvent::CaptionsFailed {
                    generation,
                    message: error.to_string(),
                });
                return;
            }
        };
        let audio = EngineAudioSource::new(engine);
        let options = CaptionOptions {
            language,
            layout: Default::default(),
        };
        let progress_events = events.clone();
        let result = crate::flows::captions::generate(
            &project,
            &audio,
            &client,
            &options,
            &cancel,
            move |progress| {
                let _ = progress_events.send(WorkerEvent::CaptionsProgress {
                    generation,
                    ratio: progress.progress,
                    message: progress.phase.message().to_owned(),
                });
            },
        );
        match result {
            Ok(generated) => {
                let _ = events.send(WorkerEvent::CaptionsDone {
                    generation,
                    generated: Box::new(generated),
                });
            }
            Err(error) => {
                let _ = events.send(WorkerEvent::CaptionsFailed {
                    generation,
                    message: error.to_string(),
                });
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Voiceover

/// Starts microphone capture on a worker; stops when `stop` fires or closes.
pub fn spawn_voiceover(
    events: Sender<WorkerEvent>,
    stop: Receiver<()>,
    media_dir: PathBuf,
    take_name: String,
) {
    spawn_thread("ezdit-voiceover", move || {
        use ezdit_capture::AudioCapture;
        #[derive(Default)]
        struct Collector {
            samples: Vec<f32>,
            sample_rate: u32,
            channels: u16,
        }
        let collected = Arc::new(std::sync::Mutex::new(Collector::default()));
        let sink_collected = Arc::clone(&collected);
        let sink: ezdit_capture::AudioSink = Box::new(move |chunk| {
            if let Ok(mut guard) = sink_collected.lock() {
                if guard.sample_rate == 0 {
                    guard.sample_rate = chunk.sample_rate;
                    guard.channels = chunk.channels;
                }
                guard.samples.extend_from_slice(&chunk.samples);
            }
        });
        let mut capture = ezdit_capture::CpalMicCapture::new(None);
        if let Err(error) = capture.start(sink) {
            let _ = events.send(WorkerEvent::VoiceoverFailed(format!(
                "The microphone could not start: {error}"
            )));
            return;
        }
        let _ = events.send(WorkerEvent::VoiceoverStarted);
        let _ = stop.recv();
        let _ = capture.stop();

        let (samples, sample_rate, channels) = match collected.lock() {
            Ok(guard) => (guard.samples.clone(), guard.sample_rate, guard.channels),
            Err(_) => (Vec::new(), 0, 0),
        };
        if samples.is_empty() || sample_rate == 0 || channels == 0 {
            let _ = events.send(WorkerEvent::VoiceoverFailed(
                "No audio was captured. Check the microphone and try again.".to_owned(),
            ));
            return;
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let safe: String = take_name
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_') {
                    ch
                } else {
                    '-'
                }
            })
            .collect();
        let stem = safe.trim();
        let file_name = format!(
            "voiceover-{}-{stamp}.wav",
            if stem.is_empty() { "take" } else { stem }
        );
        let writer =
            ezdit_capture::WavAssetWriter::create(&media_dir, &file_name, sample_rate, channels);
        let written = writer.and_then(|mut writer| {
            writer.write(&samples)?;
            writer.finish()
        });
        match written {
            Ok(written) => {
                let frames = u64::try_from(samples.len()).unwrap_or(0) / u64::from(channels.max(1));
                let _ = events.send(WorkerEvent::VoiceoverStopped(Box::new(VoiceoverTake {
                    path: media_dir.join(&written.file_name),
                    duration: frames as f64 / f64::from(sample_rate),
                    bytes: written.bytes,
                    sample_rate,
                    channels,
                })));
            }
            Err(error) => {
                let _ = events.send(WorkerEvent::VoiceoverFailed(format!(
                    "The voiceover could not be saved: {error}"
                )));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Playback engine

/// Opens the audio output device and starts the playback worker off-thread.
pub fn spawn_audio_engine(events: Sender<WorkerEvent>, engine: Arc<MediaEngine>) {
    spawn_thread("ezdit-audio-start", move || {
        let source: Arc<dyn ezdit_audio::AudioSource> = Arc::new(EngineAudioSource::new(engine));
        match PlaybackEngine::new(source, ezdit_audio::PlaybackOptions::default()) {
            Ok(engine) => {
                let _ = events.send(WorkerEvent::AudioEngineReady {
                    engine: Some(Box::new(engine)),
                    error: None,
                });
            }
            Err(error) => {
                let _ = events.send(WorkerEvent::AudioEngineReady {
                    engine: None,
                    error: Some(error.to_string()),
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_badge_is_human_readable() {
        assert_eq!(
            hardware_badge("h264_nvenc", "prefer-hardware"),
            "Hardware · NVENC"
        );
        assert_eq!(
            hardware_badge("h264_qsv", "prefer-hardware"),
            "Hardware · Quick Sync"
        );
        assert_eq!(hardware_badge("libx264", "prefer-software"), "Software");
        assert_eq!(hardware_badge("gif", "prefer-software"), "Software");
    }

    #[test]
    fn gif_results_map_to_the_gif_codec() {
        assert_eq!(codec_from_name("gif"), Codec::Gif);
        assert_eq!(codec_from_name("h264"), Codec::H264);
    }

    #[test]
    fn open_url_command_targets_the_platform() {
        let (program, args) = open_url_command("https://anoma.ly/hex");
        if cfg!(target_os = "macos") {
            assert_eq!(program, "open");
            assert_eq!(args, vec![String::from("https://anoma.ly/hex")]);
        } else if cfg!(windows) {
            assert_eq!(program, "rundll32");
            assert_eq!(args[1], "https://anoma.ly/hex");
        } else {
            assert_eq!(program, "xdg-open");
            assert_eq!(args, vec![String::from("https://anoma.ly/hex")]);
        }
    }
}
