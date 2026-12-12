//! The application: state, view, transport wiring and shell overlays.
//!
//! State is plain data. [`view`] is a pure function of it; handlers mutate state and Rune
//! recommits, retargeting springs. The transport lives in `ezdit-core` and the document in
//! `ezdit-model`'s [`Store`], exactly as the rest of the workspace expects.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use ezdit_core::{TelemetryTrack, Transport};
use ezdit_export::CancelToken;
use ezdit_media::MediaEngine;
use ezdit_ml::ProjectMattes;
use ezdit_model::{
    AssetId, AssetMetadata, BackgroundType, Clip, ClipId, ClipKind, MediaKind, Project,
    ProjectAsset, Store,
};
#[cfg(test)]
use ezdit_model::{ProjectId, Track, TrackId, TrackKind, Transform};
use ezdit_storage::{Autosave, Bundle, ProjectBundle, SaveStatus, StorageError};
use rune::edit::TextEdit;
use rune::native_surface::{ByteFrame, ColorInfo, Format};
use rune::{AppSpec, Cx, El, KeyEvent, NativeSurface, Phase, Tx, Waker, col, el};
#[cfg(test)]
use std::time::Instant;

use crate::command_palette::{self, Command, Palette};
use crate::dialogs;
use crate::engines;
use crate::flows::matte::{MatteClipStatus, MatteController, MatteEvent, MatteFrameSource};
use crate::icons;
use crate::inspector;
use crate::media::{self, MediaLibrary};
use crate::projects::{self, ProjectMenu, ProjectSummary};
use crate::recorder::{self, Recorder};
use crate::shortcuts::{self, Action};
use crate::theme::{metrics, palette};
use crate::toasts::Toasts;
use crate::work::{self, ProjectCommand, WorkerEvent};
use crate::{fonts, shell, ui};

/// Which panels are collapsed to rails.
#[derive(Clone, Copy, Debug, Default)]
pub struct Collapse {
    /// Left media panel.
    pub media: bool,
    /// Right inspector.
    pub inspector: bool,
    /// Bottom timeline.
    pub timeline: bool,
}

/// Inspector and export settings owned by the shell.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The inspector's Advanced group is open.
    pub advanced: bool,
    /// Safe-margin guides over the preview.
    pub safe_margins: bool,
    /// Motion blur on export.
    pub motion_blur: bool,
    /// Selected export container, indexing [`EXPORT_FORMATS`].
    pub export_format: usize,
    /// Export quality, 0–100.
    pub quality: f32,
    /// Burn captions into the export.
    pub burn_captions: bool,
    /// Preview fit: 0 = fit, 1 = fill.
    pub fit: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            advanced: false,
            safe_margins: false,
            motion_blur: false,
            export_format: 0,
            quality: 80.0,
            burn_captions: true,
            fit: 0,
        }
    }
}

/// Export containers offered in the dialog.
pub const EXPORT_FORMATS: &[&str] = &["MP4 · H.264", "MP4 · HEVC", "WebM · VP9"];

/// Frame timing for the F12 overlay.
#[derive(Clone, Copy, Debug, Default)]
pub struct Perf {
    /// Smoothed frames per second.
    pub fps: f32,
    /// Last frame duration in milliseconds.
    pub frame_ms: f32,
    /// Whether the overlay is mounted.
    pub open: bool,
    /// Clock of the last overlay refresh; the overlay redraws at ~4 Hz, not per poll.
    pub last_refresh: f64,
}

/// Refresh interval for the perf overlay (~4 Hz).
pub const PERF_REFRESH_SECS: f64 = 0.25;

/// Paused idle time after which the decoded-frame cache is trimmed down to
/// the frame on screen (see `MediaEngine::trim_idle_cache`).
pub const IDLE_TRIM_SECS: f64 = 20.0;

/// Whether the perf overlay is due a redraw at `clock` given its last refresh.
#[must_use]
pub fn perf_due(open: bool, last_refresh: f64, clock: f64) -> bool {
    open && clock - last_refresh >= PERF_REFRESH_SECS
}

/// Decodes one asset's waveform on a worker thread and reduces the
/// interleaved min/max peaks to normalized amplitudes. Failures (assets the
/// engine has not registered, files without an audio stream) yield no peaks
/// so the timeline simply paints no graph for that clip.
fn waveform_peaks_for_asset(engine: &MediaEngine, asset: &AssetId) -> Vec<f64> {
    use ezdit_media::MediaProvider as _;
    match engine.waveform(asset, &ezdit_media::WaveformOptions::default()) {
        Ok(waveform) => {
            let interleaved: Vec<f64> =
                waveform.peaks.iter().map(|peak| f64::from(*peak)).collect();
            ezdit_editor::media::from_engine_waveform(&interleaved).peaks
        }
        Err(error) => {
            tracing::debug!(asset = %asset, %error, "timeline waveform unavailable");
            Vec::new()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Resize {
    None,
    Media,
    Inspector,
    Timeline,
}

/// The application state.
pub struct App {
    /// The document store.
    pub store: Store,
    /// Shared playback transport.
    pub transport: Transport,
    /// The preview texture Rune presents. T3.3 feeds it compositor frames.
    pub surface: NativeSurface,
    /// Preview viewport, selection overlay and compositor feed.
    pub preview: crate::preview::Preview,
    /// Collapsed panels.
    pub collapse: Collapse,
    /// Media panel width in points.
    pub media_w: f32,
    /// Whether the panel width still follows the window (until the user drags the splitter).
    media_w_auto: bool,
    /// Inspector width in points.
    pub inspector_w: f32,
    /// Timeline height in points.
    pub timeline_h: f32,
    /// Whether the timeline height still auto-fits the window and lane stack (until the
    /// user manually drags the timeline splitter).
    pub timeline_h_auto: bool,
    /// Last window height reported by the root layout, used to re-fit the timeline when the
    /// document (and therefore the lane stack) changes between resizes.
    window_height: f32,
    /// Inspector and export settings.
    pub settings: Settings,
    /// Frame timing.
    pub perf: Perf,
    /// Timeline viewport and gesture state.
    pub timeline: crate::timeline::TimelineState,
    /// The project dropdown is open.
    pub project_menu_open: bool,
    /// The export dialog is open.
    pub export_open: bool,
    /// The shortcut cheatsheet is open.
    pub cheatsheet_open: bool,
    /// The open select popup, if any.
    pub open_select: Option<&'static str>,
    /// Command palette state.
    pub palette: Palette,
    /// Toast stack.
    pub toasts: Toasts,
    /// Palette commands.
    pub commands: Vec<Command<App>>,
    /// The header REC control reads this.
    pub recording: bool,
    /// Media bin backed by the media engine.
    pub media_library: MediaLibrary,
    /// Shared FFmpeg media engine (preview, audio, export, captions).
    pub media_engine: Arc<MediaEngine>,
    /// Inspector-owned UI state.
    pub inspector_ui: inspector::InspectorUi,
    /// Project menu state (recent list, rename draft, pending action).
    pub project_menu_state: ProjectMenu,
    /// Export dialog state.
    pub export_state: dialogs::export::ExportState,
    /// Captions dialog state.
    pub captions_state: dialogs::captions::CaptionsState,
    /// Voiceover dialog state.
    pub voiceover_state: dialogs::voiceover::VoiceoverState,
    /// YouTube import dialog state.
    pub youtube_state: dialogs::youtube::YoutubeState,
    /// Settings dialog state.
    pub settings_state: dialogs::settings::SettingsState,
    /// Recorder setup/countdown state.
    pub recorder: Recorder,
    /// Shared with the real floating HUD window, when the desktop app runs one.
    pub hud_bridge: Option<Arc<Mutex<recorder::hud::HudBridge>>>,
    /// HUD button presses waiting for `poll` to apply.
    hud_messages: Option<Receiver<recorder::HudMsg>>,
    /// Shared with the floating centered countdown overlay window.
    pub countdown_bridge: Option<Arc<Mutex<recorder::hud::CountdownBridge>>>,
    /// Countdown overlay messages waiting for `poll` to apply.
    countdown_messages: Option<Receiver<recorder::hud::CountdownMsg>>,
    /// Wakes this window when a recorder worker event or HUD press arrives.
    app_wake: Option<Waker>,
    /// Permission onboarding cards for the recorder setup.
    pub onboarding: recorder::Onboarding,
    /// The recorder setup modal is open.
    pub recorder_setup_open: bool,
    /// App-data folder (library, models, exports, settings).
    pub app_data: PathBuf,

    events_tx: Sender<WorkerEvent>,
    events_rx: Receiver<WorkerEvent>,
    project_commands: Option<Sender<ProjectCommand>>,
    recorder_commands: Option<Sender<recorder::session_worker::RecorderCommand>>,
    recorder_events_rx: Option<Receiver<recorder::session_worker::RecorderEvent>>,
    recorder_events_tx: Sender<recorder::session_worker::RecorderEvent>,
    audio_engine: Option<Box<ezdit_audio::PlaybackEngine>>,
    audio_starting: bool,
    audio_warned: bool,
    autosave: Option<Arc<Autosave>>,
    save_enabled: bool,
    /// Status-bar save indicator text.
    pub save_label: String,
    last_project_arc: Arc<Project>,
    last_transport_time: f64,
    bundle_path: Arc<Mutex<PathBuf>>,
    export_generation: u64,
    export_cancel: CancelToken,
    /// Export probe/worker threads, joined on teardown. A detached export worker
    /// would still be inside wgpu/FFmpeg initialisation while libc runs static
    /// destructors at process exit, corrupting the heap (SIGSEGV/SIGABRT).
    export_workers: Vec<std::thread::JoinHandle<()>>,
    captions_generation: u64,
    captions_cancel: Arc<AtomicBool>,
    youtube_generation: u64,
    /// Sends the cancel message that kills a running `yt-dlp`; dropping it lets the
    /// worker's watcher thread exit once the terminal event has been applied.
    youtube_cancel: Option<Sender<()>>,
    voiceover_stop: Option<Sender<()>>,
    voiceover_started_at: f64,
    pending_voiceover_take: Option<Box<work::VoiceoverTake>>,
    telemetry_by_clip: HashMap<String, TelemetryTrack>,
    pending_import_paths: Vec<PathBuf>,
    import_in_flight: bool,
    /// Background kind awaiting the file picker, when an Upload was pressed.
    pending_background_upload: Option<BackgroundType>,
    recorder_media_dir: PathBuf,
    recorder_warnings_seen: usize,
    /// Live phone pairing server, present only while "Phone (Wi-Fi / QR)" is picked (created
    /// on demand at selection, stopped the instant the pick changes, the dialog closes without
    /// recording, or a take ends — zero startup cost otherwise).
    phone_camera: Option<Arc<ezdit_capture::PhoneCameraServer>>,
    /// Status events pushed by the phone server (event-driven UI updates, drained in `poll`).
    phone_status_rx: Option<std::sync::mpsc::Receiver<ezdit_capture::PhoneCameraStatus>>,
    /// Webcam matte reconciliation for Background blur (preview caches).
    pub matte: MatteController,
    /// Matte frame source over the shared media engine (worker threads only).
    matte_frames: Arc<engines::EngineMatteFrames>,
    /// Immutable matte snapshot handed to the preview compositor each frame.
    pub matte_snapshot: ProjectMattes,
    /// Bumped whenever the snapshot changes; part of the preview signature.
    pub matte_revision: u64,
    /// Project arc identity the mattes were last reconciled against.
    matte_project_epoch: usize,
    /// Set by download completion / retry: reconcile on the next poll even
    /// when the document did not change.
    matte_dirty: bool,
    /// Last matte error already toasted (dedupe across polls).
    matte_error_shown: Option<String>,
    /// Matte model download runbook.
    matte_download_generation: u64,
    matte_download_cancel: Option<Arc<AtomicBool>>,
    matte_download_progress: Option<f64>,
    /// Last preparing percent shown in the panel (rebuild gating).
    matte_progress_percent_shown: i32,
    /// Timeline waveform peaks per asset (normalized amplitudes, one per
    /// bucket), filled by the waveform worker in `poll`. An empty vec means
    /// the asset has no decodable audio and is never retried.
    waveforms: HashMap<AssetId, Arc<Vec<f64>>>,
    /// Assets with a waveform request currently on a worker thread.
    waveform_pending: std::collections::HashSet<AssetId>,
    /// Worker results waiting for `poll` to apply.
    waveform_rx: Receiver<(AssetId, Vec<f64>)>,
    /// Sends waveform requests to worker threads.
    waveform_tx: Sender<(AssetId, Vec<f64>)>,

    resize: Resize,
    resize_origin: f32,
    last_clock: f64,
    /// UI clock of the last play/scrub/edit activity (idle cache trim input).
    last_activity_clock: f64,
    /// Whether the idle cache trim already ran for this idle stretch.
    idle_trimmed: bool,
}

impl App {
    /// Builds the shell with a clean, empty project and a first preview frame.
    ///
    /// The real desktop binary starts with no media, clips, camera or effects:
    /// a new document gets one video and one audio lane so the timeline has a
    /// drop target. Tests keep their deterministic fixture through this
    /// constructor's `cfg(test)` branch (see [`App::demo`]).
    ///
    /// Workers (project library, recorder, audio device, pickers, export,
    /// Hex) start lazily on first use; construction only wires cheap,
    /// in-memory state and the debounced autosave thread.
    #[must_use]
    pub fn new() -> Self {
        #[cfg(test)]
        let project = demo_project();
        #[cfg(not(test))]
        let project = ezdit_model::factory::create_empty_project("Untitled project");
        Self::with_project(project)
    }

    /// Builds the shell around an existing document.
    fn with_project(project: Project) -> Self {
        let transport = Transport::new(project.duration());
        let surface = NativeSurface::new();
        let app_data = engines::app_data_dir();
        let media_engine = Arc::new(MediaEngine::new(ezdit_media::MediaEngineOptions::default()));
        let mut preview = crate::preview::Preview::new(
            f64::from(project.canvas.width),
            f64::from(project.canvas.height),
        );
        preview.set_media_engine(Arc::clone(&media_engine));
        // Materialise the embedded click/typing beds and Canvas backgrounds
        // and register them with the engine — on a background thread, so cold
        // start never blocks on writing ~1.2 MB of bundled files or probing
        // registrations before the first frame. SFX playback/export decode
        // the embedded bytes directly, and export materialises a background
        // preset on demand, so nothing audible or visual waits on this.
        engines::spawn_bundled_assets_materialisation(Arc::clone(&media_engine), app_data.clone());
        let settings = load_settings(&app_data);
        let save_enabled = settings.0;
        let shell_settings = settings.1;
        let bundle_path = Arc::new(Mutex::new(engines::default_bundle_path(
            &app_data, &project,
        )));
        let autosave = make_autosave(Arc::clone(&bundle_path));
        let (events_tx, events_rx) = channel::<WorkerEvent>();
        let (waveform_tx, waveform_rx) = channel::<(AssetId, Vec<f64>)>();
        let (recorder_events_tx, recorder_events_rx) = channel();
        let recorder = Recorder::default();
        let onboarding = recorder::Onboarding::for_platform(recorder.platform);
        let project_arc = Arc::new(project);
        let mut export_state = dialogs::export::ExportState::new(
            &project_arc.name,
            project_arc.duration(),
            dialogs::export::Capabilities::default(),
        );
        export_state.output_dir = app_data.join("exports").display().to_string();
        let matte_frames = Arc::new(engines::EngineMatteFrames::new(Arc::clone(&media_engine)));
        let matte = MatteController::new(crate::flows::matte::resolve_matte_settings(
            &app_data.join("models"),
        ));
        let mut app = Self {
            store: Store::new((*project_arc).clone()),
            transport,
            surface,
            preview,
            collapse: Collapse::default(),
            media_w: metrics::MEDIA_W,
            media_w_auto: true,
            inspector_w: metrics::INSPECTOR_W,
            timeline_h: metrics::TIMELINE_H,
            timeline_h_auto: true,
            window_height: 0.0,
            settings: shell_settings,
            perf: Perf::default(),
            timeline: crate::timeline::TimelineState::new(),
            project_menu_open: false,
            export_open: false,
            cheatsheet_open: false,
            open_select: None,
            palette: Palette::new(),
            toasts: Toasts::default(),
            commands: Vec::new(),
            recording: false,
            media_library: {
                // The bin's thumbnail worker shares the one media engine
                // instead of creating a second cached engine of its own.
                let mut library = build_media_library(&project_arc, None);
                library.set_media_engine(Arc::clone(&media_engine));
                library
            },
            media_engine,
            inspector_ui: inspector::InspectorUi::new(),
            project_menu_state: ProjectMenu::default(),
            export_state,
            captions_state: dialogs::captions::CaptionsState::new(None, 0, None),
            voiceover_state: dialogs::voiceover::VoiceoverState::new(),
            youtube_state: dialogs::youtube::YoutubeState::new(),
            settings_state: dialogs::settings::SettingsState::default(),
            recorder,
            hud_bridge: None,
            hud_messages: None,
            countdown_bridge: None,
            countdown_messages: None,
            app_wake: None,
            onboarding,
            recorder_setup_open: false,
            app_data: app_data.clone(),
            events_tx,
            events_rx,
            project_commands: None,
            recorder_commands: None,
            recorder_events_rx: Some(recorder_events_rx),
            recorder_events_tx,
            audio_engine: None,
            audio_starting: false,
            audio_warned: false,
            autosave,
            save_enabled,
            save_label: "Saved locally".to_string(),
            last_project_arc: Arc::clone(&project_arc),
            last_transport_time: 0.0,
            bundle_path,
            export_generation: 0,
            export_cancel: CancelToken::new(),
            export_workers: Vec::new(),
            captions_generation: 0,
            captions_cancel: Arc::new(AtomicBool::new(false)),
            youtube_generation: 0,
            youtube_cancel: None,
            voiceover_stop: None,
            voiceover_started_at: 0.0,
            pending_voiceover_take: None,
            telemetry_by_clip: HashMap::new(),
            pending_import_paths: Vec::new(),
            import_in_flight: false,
            pending_background_upload: None,
            recorder_media_dir: app_data.join("recordings"),
            recorder_warnings_seen: 0,
            phone_camera: None,
            phone_status_rx: None,
            matte,
            matte_frames,
            matte_snapshot: ProjectMattes::default(),
            matte_revision: 0,
            matte_project_epoch: 0,
            matte_dirty: true,
            matte_error_shown: None,
            matte_download_generation: 0,
            matte_download_cancel: None,
            matte_download_progress: None,
            matte_progress_percent_shown: -1,
            waveforms: HashMap::new(),
            waveform_pending: std::collections::HashSet::new(),
            waveform_rx,
            waveform_tx,
            resize: Resize::None,
            resize_origin: 0.0,
            last_clock: 0.0,
            last_activity_clock: 0.0,
            idle_trimmed: false,
        };
        app.last_project_arc = app.store.project_arc();
        // Auto-fit starts from the needed height for this document, so the very first
        // frame already lays out at the right height (no one-frame settle); the window
        // cap applies on the first root layout once the window size is known.
        app.timeline_h = crate::timeline::auto_timeline_height(&app, 0.0);
        app.commands = commands();
        app.refresh_captions_summary();
        app.sync_settings_state_from_app();
        if let Err(error) = push_demo_frame(&app.surface) {
            tracing::error!(%error, "could not upload the preview placeholder");
            app.toasts.error("Preview unavailable", Some(error), 0.0);
        }
        app
    }

    /// Builds the shell around the deterministic demo document.
    ///
    /// Test-only: the shipped binary never opens fake screen, webcam or audio
    /// media. Unit tests that exercise clip selection, timeline drags and the
    /// inspector use this fixture.
    #[cfg(test)]
    #[must_use]
    pub fn demo() -> Self {
        Self::with_project(demo_project())
    }

    fn project_duration(&self) -> f64 {
        self.store.project().duration()
    }

    /// Toggles the media panel.
    pub fn toggle_media(&mut self) {
        self.collapse.media = !self.collapse.media;
    }

    /// Toggles the inspector.
    pub fn toggle_inspector(&mut self) {
        self.collapse.inspector = !self.collapse.inspector;
    }

    /// Selects an icon-rail category; pressing the active one collapses the panel.
    ///
    /// Any rail press leaves the contextual element panel and returns to the general tab.
    pub fn activate_left_tab(&mut self, tab: inspector::LeftTab) {
        self.inspector_ui.close_context();
        if self.inspector_ui.left_tab == tab {
            self.collapse.media = !self.collapse.media;
        } else {
            self.inspector_ui.left_tab = tab;
            self.collapse.media = false;
        }
    }

    /// Points the options panel at the contextual element matching the current selection.
    ///
    /// Called after timeline and preview selections so picking a clip, zoom block, caption,
    /// blur, or keystroke opens its own inspector; the user can still switch tabs by hand.
    pub fn focus_left_tab(&mut self) {
        use inspector::{ContextPanel, LeftTab};
        let context = self
            .inspector_ui
            .selected_blur
            .clone()
            .map(ContextPanel::Blur)
            .or_else(|| {
                self.inspector_ui
                    .selected_camera_focus
                    .clone()
                    .map(ContextPanel::CameraFocus)
            })
            .or_else(|| {
                self.inspector_ui
                    .selected_zoom
                    .clone()
                    .map(ContextPanel::Zoom)
            })
            .or_else(|| {
                self.inspector_ui
                    .selected_caption
                    .clone()
                    .map(ContextPanel::Caption)
            })
            .or_else(|| {
                self.inspector_ui
                    .selected_keystroke
                    .clone()
                    .map(ContextPanel::Keystroke)
            })
            .or_else(|| self.store.selected_clip().cloned().map(ContextPanel::Clip));
        let Some(context) = context else {
            self.inspector_ui.close_context();
            return;
        };
        self.inspector_ui.left_tab = match &context {
            ContextPanel::Clip(id) => {
                match self.store.project().find_clip(id).map(|clip| clip.kind) {
                    Some(ClipKind::Audio) => LeftTab::Audio,
                    Some(_) => LeftTab::Canvas,
                    None => self.inspector_ui.left_tab,
                }
            }
            ContextPanel::Zoom(_) | ContextPanel::Blur(_) | ContextPanel::CameraFocus(_) => {
                LeftTab::Effects
            }
            ContextPanel::Caption(_) | ContextPanel::Keystroke(_) => LeftTab::Text,
        };
        self.inspector_ui.open_context(context);
        self.collapse.media = false;
    }

    /// Shrinks or grows the timeline to fit every lane in the current window (toolbar +
    /// ruler + lane stack + breathing room, capped at 48% of the window height) until the
    /// user manually drags the timeline splitter; a manual height is then preserved,
    /// clamped to the panel bounds by the splitter itself.
    pub fn responsive_window(&mut self, window_width: f32, window_height: f32) {
        self.window_height = window_height;
        self.responsive_panel_width(window_width);
        self.refit_timeline_height();
    }

    /// Re-fits the timeline to the current lane stack and last known window height.
    ///
    /// Called on window resize and whenever the document changes (a finished recording adds
    /// several tracks, effects and text lanes), so new lanes are never left behind the
    /// vertical scrollbar while auto-fit is on.
    pub fn refit_timeline_height(&mut self) {
        if !self.timeline_h_auto || self.collapse.timeline {
            return;
        }
        let target = crate::timeline::auto_timeline_height(self, self.window_height);
        if (target - self.timeline_h).abs() > 0.5 {
            self.timeline_h = target;
        }
    }

    /// Keeps the options panel generous on first layout, then respects the splitter.
    ///
    /// The automatic width never exceeds the default 360 pt, however wide the
    /// window gets, so the preview stage keeps its breathing room on large
    /// displays. Manual splitter drags may still widen the panel to
    /// [`metrics::MEDIA_MAX`] (see [`Self::resize_panel`]).
    pub fn responsive_panel_width(&mut self, window_width: f32) {
        if !self.media_w_auto {
            return;
        }
        let target = (window_width * 0.25).clamp(metrics::MEDIA_MIN, metrics::MEDIA_W);
        if (target - self.media_w).abs() > 0.5 {
            self.media_w = target;
        }
    }

    /// Switches the project canvas to an aspect preset, keeping the preview in sync.
    ///
    /// The edit also auto-reframes every Screen/Video/Webcam clip into the
    /// new canvas (see [`inspector::apply_canvas_size`]), so the resize and
    /// the reframing commit as the same single undo entry.
    pub fn set_canvas_aspect(&mut self, width: u32, height: u32) {
        let width = width.max(16);
        let height = height.max(16);
        let changed = self.store.execute(
            "Canvas aspect",
            Box::new(move |project| inspector::apply_canvas_size(project, width, height)),
        );
        if changed {
            self.preview
                .view
                .set_canvas(f64::from(width), f64::from(height));
            self.preview.request_render();
        }
    }

    /// Cached timeline waveform peaks for an asset, when the worker produced them.
    ///
    /// Peaks are normalized amplitudes (`0..=1`), one per bucket across the
    /// whole asset; an empty vec means the asset carries no decodable audio.
    #[must_use]
    pub fn waveform_peaks(&self, asset: &AssetId) -> Option<Arc<Vec<f64>>> {
        self.waveforms.get(asset).cloned()
    }

    /// Test seam: seeds the waveform cache as if the worker had finished.
    #[cfg(test)]
    pub(crate) fn insert_waveform_peaks_for_test(&mut self, asset: AssetId, peaks: Vec<f64>) {
        self.waveforms.insert(asset, Arc::new(peaks));
    }

    /// Requests waveform peaks for every clip whose asset carries audio
    /// (embedded audio in Screen/Webcam/Video clips and plain Audio clips
    /// share this one worker). Runs from `poll`: decoding happens on a
    /// background thread, never on the UI thread, and an asset is requested
    /// once (pending and cached assets are skipped).
    fn request_waveforms(&mut self) {
        let project = self.store.project();
        let mut needed: Vec<AssetId> = Vec::new();
        for clip in project.clips() {
            if matches!(clip.kind, ClipKind::Image) {
                continue;
            }
            let Some(media_id) = clip.media_id.as_ref() else {
                continue;
            };
            let has_audio = project
                .assets
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|asset| &asset.id == media_id)
                .is_some_and(|asset| asset.metadata.has_audio);
            if has_audio
                && !self.waveforms.contains_key(media_id)
                && !self.waveform_pending.contains(media_id)
                && !needed.contains(media_id)
            {
                needed.push(media_id.clone());
            }
        }
        for asset in needed {
            self.waveform_pending.insert(asset.clone());
            let engine = Arc::clone(&self.media_engine);
            let tx = self.waveform_tx.clone();
            let worker_asset = asset.clone();
            let requested = std::thread::Builder::new()
                .name("ezdit-waveform".to_owned())
                .spawn(move || {
                    let peaks = waveform_peaks_for_asset(&engine, &worker_asset);
                    let _ = tx.send((worker_asset, peaks));
                });
            if let Err(error) = requested {
                tracing::warn!(asset = %asset, %error, "waveform worker could not start");
                self.waveform_pending.remove(&asset);
                self.waveforms.insert(asset, Arc::new(Vec::new()));
            }
        }
    }

    /// Applies finished waveform results; returns whether the cache changed.
    fn drain_waveforms(&mut self) -> bool {
        let mut changed = false;
        while let Ok((asset, peaks)) = self.waveform_rx.try_recv() {
            self.waveform_pending.remove(&asset);
            self.waveforms.insert(asset, Arc::new(peaks));
            changed = true;
        }
        changed
    }

    /// `Fill`: scales the largest/primary video element to fill the canvas cleanly.
    ///
    /// One undo entry; the preview viewport itself stays locked to the project canvas.
    pub fn preview_fill(&mut self) {
        let time = self.transport.time();
        crate::preview::actions::fill_canvas(&mut self.store, time);
        self.preview.request_render();
    }

    /// `Center`: centres the largest/primary video element in the canvas without
    /// changing its size or scale. One undo entry.
    pub fn preview_center(&mut self) {
        let time = self.transport.time();
        crate::preview::actions::center_canvas(&mut self.store, time);
        self.preview.request_render();
    }

    /// Toggles the timeline.
    pub fn toggle_timeline(&mut self) {
        self.collapse.timeline = !self.collapse.timeline;
    }

    /// Opens the export dialog and probes this machine's encoders.
    ///
    /// An empty project has nothing to render, so the dialog never opens for one
    /// (the header button is disabled too; this guards the shortcut and palette).
    pub fn open_export(&mut self) {
        if self.store.project().clips().next().is_none() {
            self.toast_info(
                "Nothing to export",
                "Import or record a clip first, then export.",
            );
            return;
        }
        self.export_open = true;
        self.export_state.duration = self.store.project().duration();
        self.export_state
            .set_has_captions(!self.store.project().captions.is_empty());
        self.export_state.open();
        self.export_generation = self.export_generation.wrapping_add(1);
        let generation = self.export_generation;
        let (width, height) = self.export_state.size();
        let options = ezdit_export::CapabilityOptions {
            width: Some(width),
            height: Some(height),
            fps: Some(f64::from(self.export_state.preset.fps())),
            format: Some(ezdit_export::ExportFormat::Mp4),
            quality: Some(export_quality(self.export_state.quality)),
            ..Default::default()
        };
        let worker = work::spawn_export_probe(self.events_tx.clone(), generation, options);
        self.track_export_worker(worker);
    }

    /// Opens the shortcut cheatsheet.
    pub fn open_cheatsheet(&mut self) {
        self.cheatsheet_open = true;
    }

    /// Opens the captions dialog with a fresh audio summary and Hex probe.
    pub fn open_captions_dialog(&mut self) {
        self.refresh_captions_summary();
        self.captions_state.open();
        work::spawn_captions_hex_status(self.events_tx.clone());
    }

    /// Opens the voiceover dialog.
    pub fn open_voiceover(&mut self) {
        self.voiceover_state.open();
    }

    /// Opens the YouTube import dialog. Pure state change: no thread and no
    /// subprocess start until the user clicks Import in the dialog.
    ///
    /// While a download is running in the background (floating card) this is
    /// a no-op with a toast — one download at a time, and resetting would
    /// orphan the worker. After a failure it reopens on the error state so
    /// the kept URL/mode can be retried from the dialog too.
    pub fn open_youtube_dialog(&mut self) {
        self.collapse.media = false;
        match self.youtube_state.phase {
            dialogs::youtube::Phase::Downloading => {
                self.toast_info(
                    "Download already in progress",
                    "Cancel the download in the corner card before starting another.",
                );
            }
            dialogs::youtube::Phase::Error => {
                self.youtube_state.open = true;
            }
            _ => self.youtube_state.open(),
        }
    }

    /// Cancels a running YouTube download: the message kills `yt-dlp` on its
    /// worker at once, and the generation bump makes late events no-ops.
    fn cancel_youtube_download(&mut self) {
        if let Some(cancel) = self.youtube_cancel.take() {
            let _ = cancel.send(());
        }
        self.youtube_generation = self.youtube_generation.wrapping_add(1);
    }

    /// Opens the settings dialog synced from the live shell settings.
    pub fn open_settings_dialog(&mut self) {
        self.sync_settings_state_from_app();
        self.settings_state.open();
    }

    fn refresh_captions_summary(&mut self) {
        let project = self.store.project();
        let summary = crate::flows::captions::audible_span(project).map(|(start, end)| {
            dialogs::captions::AudioSummary {
                clips: ezdit_audio::plan_mixdown(project).segments.len(),
                duration: (end - start).max(0.0),
            }
        });
        self.captions_state.summary = summary;
        self.captions_state.existing = project.captions.len();
    }

    fn sync_settings_state_from_app(&mut self) {
        let preferences = &mut self.settings_state.preferences;
        preferences.autosave = self.save_enabled;
        preferences.safe_margins = self.settings.safe_margins;
        preferences.motion_blur = self.settings.motion_blur;
        preferences.burn_captions = self.settings.burn_captions;
        preferences.quality = self.settings.quality;
    }

    fn apply_settings_preferences(&mut self) {
        let preferences = self.settings_state.preferences;
        self.save_enabled = preferences.autosave;
        self.settings.safe_margins = preferences.safe_margins;
        self.settings.motion_blur = preferences.motion_blur;
        self.settings.burn_captions = preferences.burn_captions;
        self.settings.quality = preferences.quality;
        persist_settings(&self.app_data, &preferences);
    }

    /// Toggles the project dropdown, starting the library worker on first use.
    pub fn toggle_project_menu(&mut self) {
        if self.project_menu_state.open {
            self.project_menu_state.close();
            self.project_menu_open = false;
            return;
        }
        self.ensure_project_worker();
        let current_id = self.store.project().id.clone();
        let mut recent = self.project_menu_state.recent.clone();
        if !recent.iter().any(|entry| entry.id == current_id) {
            recent.insert(
                0,
                ProjectSummary {
                    id: current_id.clone(),
                    name: self.store.project().name.clone(),
                    path: self.bundle_path(),
                    updated_at: self.store.project().updated_at.clone(),
                },
            );
        }
        self.project_menu_state.open_with(recent, Some(current_id));
        self.project_menu_open = true;
    }

    fn bundle_path(&self) -> PathBuf {
        self.bundle_path
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn set_bundle_path(&self, path: PathBuf) {
        if let Ok(mut guard) = self.bundle_path.lock() {
            *guard = path;
        }
    }

    fn ensure_project_worker(&mut self) {
        if self.project_commands.is_some() {
            return;
        }
        let sender = work::spawn_project_worker(
            self.app_data.clone(),
            engines::projects_root(&self.app_data),
            self.events_tx.clone(),
        );
        let _ = sender.send(ProjectCommand::Ensure(Box::new(
            self.store.project().clone(),
        )));
        self.project_commands = Some(sender);
    }

    fn send_project_command(&mut self, command: ProjectCommand) {
        self.ensure_project_worker();
        if let Some(sender) = &self.project_commands {
            let _ = sender.send(command);
        }
    }

    /// Opens the recorder setup (or stops the active take).
    pub fn toggle_recording(&mut self) {
        if self.recorder.is_active() {
            self.handle_recorder_msg(recorder::Msg::Stop);
        } else {
            self.open_recorder_setup();
        }
    }

    /// Opens the recorder setup modal and refreshes capture sources.
    pub fn open_recorder_setup(&mut self) {
        self.recorder_setup_open = true;
        self.onboarding = recorder::Onboarding::for_platform(self.recorder.platform);
        // On-demand only: a persisted phone pick counts as the user's explicit selection, but
        // a normal camera (or no camera) starts nothing — no cert, socket, or thread.
        if self.recorder.phone_camera_selected() {
            self.ensure_phone_camera();
        }
        self.ensure_recorder_worker();
        self.send_recorder(recorder::session_worker::RecorderCommand::RefreshSources);
    }

    fn ensure_recorder_worker(&mut self) {
        if self.recorder_commands.is_some() {
            return;
        }
        let Some(events_rx) = self.recorder_events_rx.take() else {
            return;
        };
        let (commands_tx, commands_rx) = channel();
        let events_tx = self.recorder_events_tx.clone();
        let wake = self.app_wake.clone();
        if std::thread::Builder::new()
            .name("ezdit-recorder".to_owned())
            .spawn(move || recorder::session_worker::run(commands_rx, events_tx, wake))
            .is_err()
        {
            self.toasts.error(
                "Recorder unavailable",
                Some("The recording thread could not start.".to_string()),
                self.last_clock,
            );
            self.recorder_events_rx = Some(events_rx);
            return;
        }
        self.recorder_commands = Some(commands_tx);
        // Keep the receiver reachable for poll drains.
        self.recorder_events_rx = Some(events_rx);
    }

    fn send_recorder(&mut self, command: recorder::session_worker::RecorderCommand) {
        self.ensure_recorder_worker();
        if let Some(sender) = &self.recorder_commands {
            let _ = sender.send(command);
        }
    }

    /// Starts the phone pairing server on demand (only when the phone camera is explicitly
    /// picked — never at app start or dialog open) and mirrors its status into the recorder.
    fn ensure_phone_camera(&mut self) {
        if self.phone_camera.is_none() {
            let cert_dir = self.app_data.join("phone-camera");
            match ezdit_capture::PhoneCameraServer::start(cert_dir) {
                Ok(server) => {
                    self.phone_status_rx = Some(server.subscribe());
                    if let Some(wake) = self.app_wake.clone() {
                        server.set_wake_callback(move || {
                            wake();
                        });
                    }
                    self.phone_camera = Some(server);
                }
                Err(error) => {
                    self.recorder.apply(recorder::Msg::Error(error.to_string()));
                    self.toasts.error(
                        "Phone camera unavailable",
                        Some(error.to_string()),
                        self.last_clock,
                    );
                    return;
                }
            }
        }
        self.drain_phone_status();
    }

    /// Stops the phone pairing server immediately (listener, sockets, threads) and clears the
    /// pairing panel. Called when switching away from the phone camera, closing the dialog
    /// without recording, or when a take ends.
    fn stop_phone_camera(&mut self) {
        self.phone_status_rx = None;
        if let Some(server) = self.phone_camera.take() {
            server.stop();
        }
        if self.recorder.phone_camera.is_some() {
            self.recorder.apply(recorder::Msg::SetPhoneCamera(None));
        }
    }

    /// Drains pushed phone status events (never polls the server): applies the latest snapshot
    /// to the recorder panel. Returns whether anything changed.
    fn drain_phone_status(&mut self) -> bool {
        let Some(rx) = self.phone_status_rx.take() else {
            return false;
        };
        let mut latest: Option<ezdit_capture::PhoneCameraStatus> = None;
        while let Ok(status) = rx.try_recv() {
            latest = Some(status);
        }
        self.phone_status_rx = Some(rx);
        let Some(status) = latest else {
            return false;
        };
        let url = status.url.clone().unwrap_or_default();
        let unchanged = self.recorder.phone_camera.as_ref().is_some_and(|ui| {
            ui.url == url
                && ui.status.connected == status.connected
                && ui.status.width == status.width
                && ui.status.height == status.height
                && (ui.status.fps.round() - status.fps.round()).abs() < f64::EPSILON
                && ui.status.running == status.running
        });
        if unchanged {
            return false;
        }
        self.recorder.apply(recorder::Msg::SetPhoneCamera(Some(
            recorder::PhoneCameraUi::new(url, status),
        )));
        true
    }

    /// Routes one recorder UI message: local state first, session second.
    pub fn handle_recorder_msg(&mut self, msg: recorder::Msg) {
        use recorder::session_worker::RecorderCommand;
        match &msg {
            recorder::Msg::SetCamera(choice) => {
                let phone = ezdit_capture::is_phone_camera_id(choice.device_id());
                self.recorder.apply(msg);
                if phone {
                    self.ensure_phone_camera();
                } else {
                    self.stop_phone_camera();
                }
            }
            recorder::Msg::Start => {
                self.recorder.apply(msg);
                self.recorder_setup_open = false;
                let options = self.recorder.recording_options();
                let media_dir = self.bundle_media_dir();
                self.recorder_media_dir = media_dir.clone();
                // A fresh on-demand start when the phone is picked (e.g. after a prior take
                // stopped the server); a no-op while it is already running.
                let phone_camera = if self.recorder.phone_camera_selected() {
                    self.ensure_phone_camera();
                    self.phone_camera.clone()
                } else {
                    None
                };
                self.send_recorder(RecorderCommand::Start {
                    options: Box::new(options),
                    media_dir,
                    phone_camera,
                });
                self.recording = true;
            }
            recorder::Msg::TogglePause => {
                self.recorder.apply(msg);
                self.send_recorder(RecorderCommand::TogglePause);
            }
            recorder::Msg::Stop => {
                self.recorder.apply(msg);
                self.send_recorder(RecorderCommand::Stop);
            }
            recorder::Msg::Cancel => {
                self.recorder.apply(msg);
                self.recorder_setup_open = false;
                self.recording = false;
                self.stop_phone_camera();
                self.send_recorder(RecorderCommand::Cancel);
            }
            recorder::Msg::RefreshSources => {
                self.recorder.apply(msg);
                self.send_recorder(RecorderCommand::RefreshSources);
            }
            _ => self.recorder.apply(msg),
        }
    }

    fn bundle_media_dir(&self) -> PathBuf {
        let bundle = self.bundle_path();
        if bundle.as_os_str().is_empty() {
            self.app_data.join("recordings")
        } else {
            bundle.join("media")
        }
    }

    /// Switches the preview between Fit (letterbox) and Fill (cover) and redraws it.
    pub fn set_fit(&mut self, index: usize) {
        self.settings.fit = index.min(1);
        self.preview.set_fit(self.settings.fit);
    }

    /// Returns the continuous presentation time for the next preview frame.
    ///
    /// While the audio clock runs this reads the clock (interpolated between audio callbacks,
    /// monotonic, clamped to the duration); otherwise it is the transport time. The preview
    /// samples this instead of the transport so playback glides at display rate rather than
    /// freezing between coarse drift corrections.
    #[must_use]
    pub fn presentation_time(&self) -> f64 {
        match &self.audio_engine {
            Some(engine) if self.transport.is_playing() && engine.clock().is_running() => {
                ezdit_audio::presentation_time(
                    engine.clock(),
                    &self.transport,
                    self.last_transport_time,
                )
            }
            _ => self.transport.time(),
        }
    }

    /// Plays or pauses, starting the audio engine on first play.
    pub fn toggle_play(&mut self) {
        self.transport.toggle();
        if self.transport.is_playing() {
            // (Re)starting playback re-engages playhead paging after a manual scroll.
            self.timeline.auto_follow_playhead = true;
            if let Some(engine) = &self.audio_engine {
                engine.set_project(self.store.project_arc());
                engine.seek(self.transport.time());
                engine.play();
            } else if !self.audio_starting {
                self.audio_starting = true;
                work::spawn_audio_engine(self.events_tx.clone(), Arc::clone(&self.media_engine));
            }
        } else if let Some(engine) = &self.audio_engine {
            engine.pause();
        }
    }

    /// Flushes autosave now (background thread; the result toasts in poll).
    pub fn save_now(&mut self) {
        let Some(autosave) = self.autosave.clone() else {
            self.toast_info("Saved locally", "Autosave is on.");
            return;
        };
        let events = self.events_tx.clone();
        if std::thread::Builder::new()
            .name("ezdit-save-flush".to_owned())
            .spawn(move || {
                let result = autosave.flush().map_err(|error| error.to_string());
                let _ = events.send(WorkerEvent::SaveFlushed(result));
            })
            .is_err()
        {
            self.toasts.error(
                "Save failed",
                Some("The save thread could not start.".to_string()),
                self.last_clock,
            );
        }
    }

    /// Undoes the last edit, with feedback when there is nothing to undo.
    pub fn undo(&mut self) {
        if !self.store.undo() {
            self.toast_info("Nothing to undo", "");
        }
    }

    /// Redoes the next edit, with feedback when there is nothing to redo.
    pub fn redo(&mut self) {
        if !self.store.redo() {
            self.toast_info("Nothing to redo", "");
        }
    }

    /// Requests the native media picker; `poll` runs it on a worker thread.
    pub fn import_media(&mut self) {
        self.collapse.media = false;
        self.media_library.request_import();
    }

    /// Queues OS-dropped files for background probe + import.
    pub fn queue_import_paths(&mut self, paths: Vec<PathBuf>) {
        self.collapse.media = false;
        self.media_library.set_dragging(false);
        self.pending_import_paths.extend(paths);
    }

    /// Shows an informational toast at the current clock. An empty body shows the title only.
    pub fn toast_info(&mut self, title: impl Into<String>, body: impl Into<String>) {
        let now = self.last_clock;
        let body = body.into();
        self.toasts
            .info(title, (!body.is_empty()).then_some(body), now);
    }

    pub(crate) fn toast_error(&mut self, title: impl Into<String>, body: impl Into<String>) {
        let now = self.last_clock;
        self.toasts.error(title, Some(body.into()), now);
    }

    /// Toasts a matte failure once per distinct message. Returns `true` when
    /// a toast was shown (the caller then rebuilds the view).
    fn toast_matte_error(&mut self, message: String) -> bool {
        if self.matte_error_shown.as_deref() == Some(message.as_str()) {
            return false;
        }
        tracing::warn!(%message, "background blur unavailable");
        self.matte_error_shown = Some(message.clone());
        self.toasts
            .error("Background blur", Some(message), self.last_clock);
        true
    }

    /// Publishes the controller's current caches to the preview and bumps the
    /// revision the compositor signature keys on.
    fn refresh_matte_snapshot(&mut self) {
        self.matte_snapshot = self.matte.source();
        self.matte_revision = self.matte_revision.wrapping_add(1);
        self.preview
            .set_matte_source(Some(self.matte_snapshot.clone()));
        self.preview.request_render();
    }

    /// Drives webcam matte reconciliation from `poll`: reconcile on document
    /// change (plus best-effort prewarm), drain worker events, surface
    /// failures as toasts, and publish fresh snapshots. Returns `true` when
    /// the view must rebuild. Segmentation itself runs on the controller's
    /// worker thread; this only diffs and polls.
    fn sync_mattes(&mut self) -> bool {
        let mut changed = false;
        let project = self.store.project_arc();
        let epoch = Arc::as_ptr(&project) as usize;
        if self.matte_dirty || epoch != self.matte_project_epoch {
            self.matte_dirty = false;
            self.matte_project_epoch = epoch;
            let frames: Arc<dyn MatteFrameSource> = self.matte_frames.clone();
            let plan = self.matte.reconcile(&project, frames.clone());
            if !plan.dropped.is_empty() {
                self.refresh_matte_snapshot();
                changed = true;
            }
            if let Some(error) = self.matte.last_error().map(str::to_owned) {
                changed |= self.toast_matte_error(error);
            }
            // Prewarm blur-off webcam clips so toggling blur on is instant.
            // No-op without a model; never preempts the reconcile worker.
            self.matte.prewarm(&project, frames);
        }
        for event in self.matte.poll() {
            match event {
                MatteEvent::Ready(_) => {
                    self.matte_error_shown = None;
                    self.refresh_matte_snapshot();
                    changed = true;
                }
                MatteEvent::Failed { message, .. } => {
                    changed |= self.toast_matte_error(message);
                }
                MatteEvent::Progress(progress) => {
                    let percent = (progress.progress * 100.0).round() as i32;
                    if percent != self.matte_progress_percent_shown {
                        self.matte_progress_percent_shown = percent;
                        changed = true;
                    }
                }
            }
        }
        if let Some(error) = self.matte.last_error().map(str::to_owned) {
            changed |= self.toast_matte_error(error);
        }
        changed
    }

    /// Places media-batch assets on the timeline as one undo entry.
    ///
    /// Upserts the project asset records, inserts clips at the playhead
    /// (creating tracks when the playhead lane is busy) and selects the
    /// first placed clip. Returns how many clips landed.
    fn place_media(
        &mut self,
        items: Vec<(ProjectAsset, ezdit_editor::placement::PlacementAsset)>,
        label: &'static str,
    ) -> usize {
        if items.is_empty() {
            return 0;
        }
        let mut next = (*self.store.project_arc()).clone();
        let assets = next.assets.get_or_insert_with(Vec::new);
        for (project_asset, _) in &items {
            if let Some(existing) = assets.iter_mut().find(|entry| entry.id == project_asset.id) {
                *existing = project_asset.clone();
            } else {
                assets.push(project_asset.clone());
            }
        }
        let placements: Vec<ezdit_editor::placement::PlacementAsset> =
            items.into_iter().map(|(_, placement)| placement).collect();
        let at = self.transport.time();
        let placed = ezdit_editor::placement::insert_media_assets(
            &next,
            &placements,
            &ezdit_editor::placement::PlacementOptions {
                at,
                canvas: next.canvas,
                track_id: None,
            },
        );
        let count = placed.clips.len();
        if placed.project != *self.store.project() {
            let project = placed.project;
            self.store.execute(
                label,
                Box::new(move |current| {
                    if *current == project {
                        return false;
                    }
                    *current = project;
                    true
                }),
            );
        }
        if let Some(first) = placed.clips.first() {
            self.store.select_clip(Some(first.clip_id.clone()));
        }
        // Kick off first-frame decode for the placed clips now, without blocking this
        // thread: `preview_frame` only hands the playhead to the engine's pump threads.
        // A paused preview at the playhead (t=0 right after import) then paints as soon
        // as the first frame lands, instead of staying blank until Play moves the
        // playhead and happens to re-trigger the decode. Failures are ignored here —
        // the preview loop surfaces them on its status line.
        let first_frames: Vec<(AssetId, f64)> = placed
            .clips
            .iter()
            .filter_map(|placed_clip| {
                let clip = self.store.project().find_clip(&placed_clip.clip_id)?;
                if !matches!(
                    clip.kind,
                    ClipKind::Screen | ClipKind::Video | ClipKind::Webcam
                ) {
                    return None;
                }
                clip.media_id
                    .as_ref()
                    .map(|media_id| (media_id.clone(), clip.source_in))
            })
            .collect();
        for (media_id, source_in) in &first_frames {
            let _ = self.media_engine.preview_frame(media_id, *source_in);
        }
        count
    }

    /// Inserts the media bin's selected asset at the playhead (one undo entry).
    pub fn insert_selected_media_asset(&mut self) {
        let Some(selected) = self.media_library.selected_asset().cloned() else {
            self.toast_info("Nothing selected", "Pick a media file first.");
            return;
        };
        let project = self.store.project();
        if let Some(clip_id) =
            ezdit_editor::placement::find_clip_id_for_media(project, &selected.id)
        {
            self.store.select_clip(Some(clip_id));
            self.toast_info("Already on the timeline", "That media is already placed.");
            return;
        }
        let Some(project_asset) = project
            .assets
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|asset| asset.id == selected.id)
            .cloned()
        else {
            self.toast_error(
                "Could not insert",
                "That media is not part of this project anymore.",
            );
            return;
        };
        let placement = placement_for_asset(&selected, &project_asset);
        let name = selected.name.clone();
        let placed = self.place_media(vec![(project_asset, placement)], "Insert media");
        if placed > 0 {
            self.toast_info("Inserted", format!("{name} is on the timeline."));
        } else {
            self.toast_error("Could not insert", "There was no room for that clip.");
        }
    }

    /// Loads a project document from the library worker.
    fn apply_loaded_project(&mut self, project: Project, summary: Option<ProjectSummary>) {
        let bundle_root = summary
            .as_ref()
            .map(|entry| entry.path.clone())
            .unwrap_or_else(|| self.bundle_path());
        if let Some(entry) = &summary {
            self.set_bundle_path(entry.path.clone());
        }
        let name = project.name.clone();
        self.media_library = build_media_library(&project, Some(&bundle_root));
        self.media_library
            .set_media_engine(Arc::clone(&self.media_engine));
        self.telemetry_by_clip.clear();
        self.store.load_project(project);
        self.transport.set_duration(self.store.project().duration());
        self.transport.seek(0.0);
        self.last_transport_time = 0.0;
        self.preview
            .set_media_engine(Arc::clone(&self.media_engine));
        self.refresh_captions_summary();
        // Release the previous project's assets (decoders, pumps, cached
        // frames) before registering this project's, so nothing leaks
        // across a project switch. Bundled SFX/backgrounds are kept.
        let removed =
            engines::release_stale_project_assets(&self.media_engine, self.store.project());
        if !removed.is_empty() {
            tracing::info!(
                removed = removed.len(),
                "released stale media assets on project switch"
            );
        }
        self.register_project_assets();
        self.toast_info("Opened project", name);
    }

    /// Registers the opened project's media files with the engine (worker).
    fn register_project_assets(&mut self) {
        let bundle = self.bundle_path();
        let mut to_register = Vec::new();
        for asset in self
            .store
            .project()
            .assets
            .as_deref()
            .unwrap_or_default()
            .iter()
        {
            let path = asset
                .abs_path
                .as_deref()
                .map(PathBuf::from)
                .or_else(|| asset.rel_path.as_deref().map(|rel| bundle.join(rel)));
            if let Some(path) = path
                && path.is_file()
            {
                to_register.push((asset.id.clone(), path, asset.metadata.clone()));
            }
        }
        if !to_register.is_empty() {
            work::spawn_register_assets(
                self.events_tx.clone(),
                Arc::clone(&self.media_engine),
                to_register,
            );
        }
    }

    /// Keeps an export probe/worker handle so teardown can join it, dropping the
    /// handles of workers that already finished so the list stays tiny.
    fn track_export_worker(&mut self, worker: Option<std::thread::JoinHandle<()>>) {
        self.export_workers.retain(|worker| !worker.is_finished());
        if let Some(worker) = worker {
            self.export_workers.push(worker);
        }
    }

    /// Starts the export worker from the dialog's current settings.
    fn start_export(&mut self) {
        self.export_generation = self.export_generation.wrapping_add(1);
        let generation = self.export_generation;
        let (width, height) = self.export_state.size();
        let filename = self.export_state.filename.text.trim().to_owned();
        let filename = if filename.is_empty() {
            dialogs::export::default_filename(&self.store.project().name)
        } else {
            filename
        };
        let format = if self.export_state.is_gif() {
            ezdit_export::ExportFormat::Gif
        } else {
            ezdit_export::ExportFormat::Mp4
        };
        let settings = ezdit_export::ExportSettings {
            width: Some(width),
            height: Some(height),
            fps: Some(f64::from(self.export_state.preset.fps())),
            format: Some(format),
            quality: Some(export_quality(self.export_state.quality)),
            hardware_acceleration: Some(ezdit_export::ExportHardwarePreference::Auto),
            filename: Some(filename.clone()),
            target: Some(ezdit_export::ExportTarget::File {
                path: PathBuf::from(self.export_state.output_path()),
            }),
            export_captions: Some(self.export_state.wants_subtitles()),
            ..Default::default()
        };
        let worker = work::spawn_export(
            self.events_tx.clone(),
            generation,
            Arc::clone(&self.media_engine),
            self.store.project().clone(),
            settings,
            self.export_cancel.clone(),
            self.app_data.join("models"),
        );
        self.track_export_worker(worker);
    }

    /// Inserts the reviewed voiceover take as one undo entry.
    fn confirm_voiceover(&mut self) {
        let Some(take) = self.pending_voiceover_take.take() else {
            self.toast_error(
                "No take yet",
                "Record a take first, then choose Use voiceover.",
            );
            return;
        };
        let name = self.voiceover_state.take_name();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let asset_id = AssetId::from(format!("voiceover-{stamp}"));
        let metadata = AssetMetadata {
            kind: MediaKind::Audio,
            duration: take.duration,
            width: 0,
            height: 0,
            fps: None,
            video_codec: None,
            audio_codec: Some("pcm_f32le".to_owned()),
            has_video: false,
            has_audio: true,
            rotation: 0,
            sample_rate: Some(take.sample_rate),
            channels: Some(u32::from(take.channels)),
            bitrate: None,
            file_size: take.bytes,
            mime_type: "audio/wav".to_owned(),
        };
        let project_asset = ProjectAsset {
            id: asset_id.clone(),
            name: format!("{name}.wav"),
            rel_path: None,
            abs_path: Some(take.path.to_string_lossy().into_owned()),
            fingerprint: ezdit_storage::fingerprint_file(&take.path).unwrap_or_default(),
            metadata: metadata.clone(),
            extra: Default::default(),
        };
        let bin = media::BinAsset {
            id: asset_id.clone(),
            name: name.clone(),
            kind: MediaKind::Audio,
            duration: take.duration,
            width: 0,
            height: 0,
            has_audio: true,
            file_size: take.bytes,
            path: Some(take.path.clone()),
            missing: false,
            source: media::AssetSource::Voiceover,
        };
        let placement = ezdit_editor::placement::PlacementAsset {
            start_offset: 0.0,
            id: asset_id.clone(),
            name: name.clone(),
            kind: MediaKind::Audio,
            clip_kind: Some(ClipKind::Audio),
            duration: (take.duration > 0.0).then_some(take.duration),
            width: None,
            height: None,
            // Tier 1 (voice): a voiceover take starts at full volume
            // instead of the imported-audio default for plain audio clips.
            volume: Some(ezdit_editor::placement::VOICE_VOLUME),
        };
        self.media_library.assets.retain(|asset| asset.id != bin.id);
        self.media_library.assets.push(bin);
        self.media_library.status = media::LibraryStatus::Ready;
        work::spawn_register_assets(
            self.events_tx.clone(),
            Arc::clone(&self.media_engine),
            vec![(asset_id, take.path.clone(), metadata)],
        );
        let placed = self.place_media(vec![(project_asset, placement)], "Add voiceover");
        self.voiceover_state.open = false;
        if placed > 0 {
            self.toasts
                .success("Voiceover added", Some(name), self.last_clock);
        } else {
            self.toast_error(
                "Could not add voiceover",
                "There was no room for that clip.",
            );
        }
    }

    /// Applies one worker event. Called only from `poll`.
    fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Imported {
                imported,
                skipped,
                error,
            } => {
                self.import_in_flight = false;
                let background_upload = self.pending_background_upload.take();
                let mut items = Vec::new();
                for media in &imported {
                    self.media_library
                        .assets
                        .retain(|asset| asset.id != media.bin.id);
                    self.media_library.assets.push(media.bin.clone());
                    items.push((
                        media.project_asset.clone(),
                        placement_for_asset(&media.bin, &media.project_asset),
                    ));
                }
                self.media_library.status = if self.media_library.assets.is_empty() {
                    media::LibraryStatus::Empty
                } else {
                    media::LibraryStatus::Ready
                };
                if let Some(first) = imported.first() {
                    self.media_library.select(Some(first.bin.id.clone()));
                }
                // A background upload registers the picked file as the
                // background fill instead of placing a clip on the timeline.
                let placed = if let Some(kind) = background_upload {
                    let expected = if kind == BackgroundType::Video {
                        MediaKind::Video
                    } else {
                        MediaKind::Image
                    };
                    if let Some(media) = imported.iter().find(|media| media.bin.kind == expected) {
                        let asset_id = media.bin.id.clone();
                        let url = media
                            .project_asset
                            .abs_path
                            .clone()
                            .or_else(|| media.project_asset.rel_path.clone());
                        let duration = media.project_asset.metadata.duration;
                        let project_asset = media.project_asset.clone();
                        let name = media.bin.name.clone();
                        inspector::Host::edit_project(self, "Background media", move |project| {
                            let assets = project.assets.get_or_insert_with(Vec::new);
                            if let Some(existing) =
                                assets.iter_mut().find(|entry| entry.id == project_asset.id)
                            {
                                *existing = project_asset;
                            } else {
                                assets.push(project_asset);
                            }
                            project.background.kind = kind;
                            project.background.asset_id = Some(asset_id);
                            if url.is_some() {
                                project.background.url = url;
                            }
                            // A video fill loops via `time % duration` in the
                            // scene builder, so record the clip's real length.
                            project.background.duration = (duration > 0.0).then_some(duration);
                            true
                        });
                        self.toasts
                            .success("Background updated", Some(name), self.last_clock);
                    }
                    0
                } else {
                    self.place_media(items, "Import media")
                };
                if placed > 0 {
                    self.toasts.success(
                        "Media imported",
                        Some(format!(
                            "{placed} clip{} on the timeline.",
                            if placed == 1 { "" } else { "s" }
                        )),
                        self.last_clock,
                    );
                }
                if skipped > 0 {
                    self.toasts.warning(
                        "Some files skipped",
                        Some(format!(
                            "{skipped} unsupported file{} skipped.",
                            if skipped == 1 { "" } else { "s" }
                        )),
                        self.last_clock,
                    );
                }
                if let Some(error) = error {
                    self.toasts
                        .error("Import failed", Some(error), self.last_clock);
                }
            }
            WorkerEvent::YoutubeProgress {
                generation,
                ratio,
                message,
                stage,
                speed_bps,
                eta_seconds,
                downloaded_bytes,
                total_bytes,
            } => {
                if generation == self.youtube_generation {
                    self.youtube_state
                        .tick_progress(&dialogs::youtube::ProgressUpdate {
                            ratio,
                            stage,
                            message,
                            speed_bps,
                            eta_seconds,
                            downloaded_bytes,
                            total_bytes,
                        });
                }
            }
            WorkerEvent::YoutubeDone { generation } => {
                if generation == self.youtube_generation {
                    self.youtube_state.complete();
                    self.youtube_state.open = false;
                    // Dropping the sender releases the worker's watcher thread.
                    self.youtube_cancel = None;
                }
            }
            WorkerEvent::YoutubeFailed {
                generation,
                message,
            } => {
                if generation == self.youtube_generation {
                    self.youtube_state.fail(message.clone());
                    self.youtube_cancel = None;
                    self.toasts
                        .error("YouTube import failed", Some(message), self.last_clock);
                }
            }
            WorkerEvent::AssetsRegistered(count) => {
                tracing::info!(count, "project media registered with the engine");
            }
            WorkerEvent::ProjectList(list) => {
                if let Some(current) = list
                    .iter()
                    .find(|entry| entry.id == self.store.project().id)
                {
                    self.set_bundle_path(current.path.clone());
                }
                let current = self.project_menu_state.current.clone();
                self.project_menu_state.set_recent(list, current);
            }
            WorkerEvent::ProjectLoaded { project, summary } => {
                self.apply_loaded_project(*project, summary);
                self.send_project_command(ProjectCommand::List);
            }
            WorkerEvent::ProjectRenamed(summary) => {
                let is_current = summary.id == self.store.project().id;
                let name = summary.name.clone();
                self.project_menu_state.renamed(summary);
                if is_current {
                    self.store.execute(
                        "Rename project",
                        Box::new(move |project| {
                            if project.name == name {
                                return false;
                            }
                            project.name = name;
                            true
                        }),
                    );
                }
            }
            WorkerEvent::ProjectDeleted(id) => {
                self.project_menu_state.deleted(&id);
                if id == self.store.project().id {
                    let next = self
                        .project_menu_state
                        .recent
                        .first()
                        .map(|entry| entry.id.clone());
                    match next {
                        Some(next_id) => self.send_project_command(ProjectCommand::Action(
                            projects::ProjectAction::Open(next_id),
                        )),
                        None => self.send_project_command(ProjectCommand::Action(
                            projects::ProjectAction::New,
                        )),
                    }
                }
            }
            WorkerEvent::ProjectError(message) => {
                self.project_menu_state.error = Some(message.clone());
                self.project_menu_state.busy = false;
                self.toasts.error("Project", Some(message), self.last_clock);
            }
            WorkerEvent::ExportCapabilitiesReady {
                generation,
                capabilities,
            } => {
                if generation == self.export_generation {
                    self.export_state.capabilities = capabilities;
                    if !capabilities.supports(self.export_state.codec) {
                        self.export_state.codec = capabilities.preferred();
                    }
                }
            }
            WorkerEvent::ExportProgress {
                generation,
                ratio,
                eta,
                done,
                total,
                fps,
                phase,
            } => {
                if generation == self.export_generation {
                    self.export_state.apply(dialogs::export::Msg::Tick {
                        ratio,
                        eta,
                        done,
                        total,
                        fps,
                        stage: phase.map(export_stage),
                    });
                }
            }
            WorkerEvent::ExportDone {
                generation,
                summary,
            } => {
                if generation == self.export_generation {
                    let filename = summary.filename.clone();
                    self.export_state
                        .apply(dialogs::export::Msg::Complete(summary));
                    self.toasts
                        .success("Export complete", Some(filename), self.last_clock);
                }
            }
            WorkerEvent::ExportFailed {
                generation,
                message,
            } => {
                if generation == self.export_generation
                    && self.export_state.phase == dialogs::export::Phase::Exporting
                {
                    self.export_state
                        .apply(dialogs::export::Msg::Fail(message.clone()));
                    self.toasts
                        .error("Export failed", Some(message), self.last_clock);
                }
            }
            WorkerEvent::ExportDirChosen(Some(dir)) => {
                self.export_state.output_dir = dir.display().to_string();
            }
            WorkerEvent::ExportDirChosen(None) => {}
            WorkerEvent::CaptionsHexStatus(status) => {
                self.captions_state.status = Some(status);
            }
            WorkerEvent::CaptionsProgress {
                generation,
                ratio,
                message,
            } => {
                if generation == self.captions_generation {
                    self.captions_state.tick(ratio, message);
                }
            }
            WorkerEvent::CaptionsDone {
                generation,
                generated,
            } => {
                if generation == self.captions_generation {
                    let count = generated.captions.len();
                    let words = generated.words();
                    let duration = generated.duration;
                    let language = generated
                        .transcript
                        .language
                        .clone()
                        .unwrap_or_else(|| "auto".to_owned());
                    crate::flows::captions::apply_to_store(
                        &mut self.store,
                        generated.captions.clone(),
                    );
                    self.captions_state.complete(dialogs::captions::Result {
                        count,
                        words,
                        duration,
                        language,
                        warnings: Vec::new(),
                    });
                    self.refresh_captions_summary();
                    self.toasts.success(
                        "Captions ready",
                        Some(format!(
                            "{count} caption{} added.",
                            if count == 1 { "" } else { "s" }
                        )),
                        self.last_clock,
                    );
                }
            }
            WorkerEvent::CaptionsFailed {
                generation,
                message,
            } => {
                if generation == self.captions_generation {
                    self.captions_state.fail(message.clone());
                    // Re-probe Hex so the card reflects a missing binary or model.
                    self.captions_state.status = None;
                    work::spawn_captions_hex_status(self.events_tx.clone());
                    self.toasts
                        .error("Captions failed", Some(message), self.last_clock);
                }
            }
            WorkerEvent::VoiceoverStarted => {
                self.voiceover_started_at = self.last_clock;
                if self.voiceover_state.phase != dialogs::voiceover::Phase::Recording {
                    self.voiceover_state.recording();
                }
            }
            WorkerEvent::VoiceoverStopped(take) => {
                self.voiceover_stop = None;
                if self.voiceover_state.open {
                    self.voiceover_state.stop();
                    self.voiceover_state.take = Some(dialogs::voiceover::Take {
                        duration: take.duration,
                        bytes: take.bytes,
                    });
                    self.pending_voiceover_take = Some(take);
                }
            }
            WorkerEvent::VoiceoverFailed(message) => {
                self.voiceover_stop = None;
                self.voiceover_state.mic_error(message.clone());
                self.toasts
                    .error("Voiceover", Some(message), self.last_clock);
            }
            WorkerEvent::SaveFlushed(Ok(())) => {
                self.toast_info("Saved locally", "");
            }
            WorkerEvent::SaveFlushed(Err(message)) => {
                self.toasts
                    .error("Save failed", Some(message), self.last_clock);
            }
            WorkerEvent::MatteModelProgress { generation, ratio } => {
                if generation == self.matte_download_generation {
                    self.matte_download_progress = Some(ratio);
                }
            }
            WorkerEvent::MatteModelDone { generation, bytes } => {
                if generation == self.matte_download_generation {
                    self.matte_download_cancel = None;
                    self.matte_download_progress = None;
                    self.matte = MatteController::new(crate::flows::matte::resolve_matte_settings(
                        &self.app_data.join("models"),
                    ));
                    self.matte_error_shown = None;
                    self.matte_dirty = true;
                    self.toasts.success(
                        "Webcam model ready",
                        Some(format!(
                            "Background blur downloaded ({} KB); clips prepare in \
                             the background.",
                            bytes.div_ceil(1024)
                        )),
                        self.last_clock,
                    );
                }
            }
            WorkerEvent::MatteModelFailed {
                generation,
                message,
            } => {
                if generation == self.matte_download_generation {
                    self.matte_download_cancel = None;
                    self.matte_download_progress = None;
                    tracing::warn!(%message, "webcam matte model download failed");
                    self.toasts.error(
                        "Webcam model download failed",
                        Some(message),
                        self.last_clock,
                    );
                }
            }
            WorkerEvent::AudioEngineReady { engine, error } => {
                self.audio_starting = false;
                match engine {
                    Some(engine) => {
                        engine.attach_transport(self.transport.clone());
                        engine.set_project(self.store.project_arc());
                        if self.transport.is_playing() {
                            engine.play();
                        }
                        self.audio_engine = Some(engine);
                    }
                    None => {
                        if !self.audio_warned {
                            self.audio_warned = true;
                            self.toasts
                                .warning("Audio unavailable", error, self.last_clock);
                        }
                    }
                }
            }
        }
    }

    /// Applies one recorder-session event. Called only from `poll`.
    fn handle_recorder_event(&mut self, event: recorder::session_worker::RecorderEvent) {
        use recorder::session_worker::RecorderEvent;
        match event {
            RecorderEvent::Catalog { surfaces, devices } => {
                self.recorder.apply(recorder::Msg::SetSurfaces(surfaces));
                self.recorder.apply(recorder::Msg::SetDevices(devices));
            }
            RecorderEvent::Snapshot(snapshot) => {
                if snapshot.warnings.len() > self.recorder_warnings_seen {
                    if let Some(warning) = snapshot.warnings.last() {
                        self.toasts
                            .warning("Recording", Some(warning.clone()), self.last_clock);
                    }
                    self.recorder_warnings_seen = snapshot.warnings.len();
                }
                let previous_phase = self.recorder.phase;
                let previous_countdown = self.recorder.countdown;
                self.recorder.apply(recorder::Msg::SetPhase(snapshot.phase));
                self.recorder.apply(recorder::Msg::Tick {
                    elapsed: snapshot.elapsed,
                    countdown: snapshot.countdown,
                });
                match recorder::sfx::cue_for_transition(
                    previous_phase,
                    previous_countdown,
                    self.recorder.phase,
                    self.recorder.countdown,
                ) {
                    recorder::sfx::CountdownCue::Tick => recorder::sfx::play_tick(),
                    recorder::sfx::CountdownCue::Go => recorder::sfx::play_go(),
                    recorder::sfx::CountdownCue::None => {}
                }
                self.recording = self.recorder.is_active();
            }
            RecorderEvent::Finished(result) => {
                self.stop_phone_camera();
                self.recording = false;
                self.recorder_warnings_seen = 0;
                let saved = recorder::SavedTake::from_result(&result);
                let media_dir = self.recorder_media_dir.clone();
                let take = crate::media::recording_import::import_recording(&result, |asset| {
                    let path = media_dir.join(&asset.file_name);
                    if path.is_file() {
                        crate::media::recording_import::TakeFile::Ready {
                            fingerprint: ezdit_storage::fingerprint_file(&path).unwrap_or_default(),
                            path,
                        }
                    } else {
                        crate::media::recording_import::TakeFile::Missing
                    }
                });
                let options = crate::flows::recording::RecordingFlowOptions {
                    at: self.transport.time(),
                    canvas: self.store.project().canvas,
                    auto_edit: crate::flows::recording::AutoEditOptions {
                        auto_zoom: self.recorder.preferences.auto_zoom,
                        keystrokes: self.recorder.preferences.keys.overlay,
                        sfx: self.recorder.preferences.keys.sfx,
                        ..Default::default()
                    },
                };
                let flow =
                    crate::flows::recording::commit_recording(&mut self.store, &take, &options);
                // Bin cards + engine registration for the landed sources.
                let mut registrations = Vec::new();
                for source in &take.ready {
                    self.media_library
                        .assets
                        .retain(|asset| asset.id != source.asset_id());
                    self.media_library.assets.push(source.to_bin_asset());
                    registrations.push((
                        source.asset_id(),
                        source.path.clone(),
                        source.to_project_asset().metadata,
                    ));
                }
                if !registrations.is_empty() {
                    self.media_library.status = media::LibraryStatus::Ready;
                    work::spawn_register_assets(
                        self.events_tx.clone(),
                        Arc::clone(&self.media_engine),
                        registrations,
                    );
                }
                if let Some(screen_clip) = &flow.screen_clip_id {
                    self.telemetry_by_clip
                        .insert(screen_clip.as_str().to_owned(), take.telemetry.clone());
                }
                self.recorder.apply(recorder::Msg::Saved(saved));
                if let Some(warning) = &flow.warning {
                    self.toasts
                        .warning("Recording saved", Some(warning.clone()), self.last_clock);
                } else {
                    self.toasts.success(
                        "Recording added",
                        Some(format!(
                            "{} clips · {} zooms · {} keys",
                            flow.clips.len(),
                            flow.auto_zoom_added,
                            flow.keystrokes_added
                        )),
                        self.last_clock,
                    );
                    if let Some(notice) = &flow.notice {
                        self.toast_info("Auto-edit", notice.clone());
                    }
                }
            }
            RecorderEvent::Cancelled => {
                // Dismissing the OS screen picker is a normal choice, not an error.
                self.stop_phone_camera();
                self.recording = false;
                self.recorder_warnings_seen = 0;
                self.recorder
                    .apply(recorder::Msg::SetPhase(ezdit_capture::RecorderPhase::Idle));
            }
            RecorderEvent::Failed(message) => {
                self.stop_phone_camera();
                self.recording = false;
                self.recorder.apply(recorder::Msg::Error(message.clone()));
                self.toasts
                    .error("Recording failed", Some(message), self.last_clock);
            }
        }
    }

    /// Applies HUD and countdown overlay button presses and publishes current states to both
    /// native overlay windows.
    fn sync_hud(&mut self) -> bool {
        let mut changed = false;
        if let Some(receiver) = self.countdown_messages.take() {
            while let Ok(msg) = receiver.try_recv() {
                match msg {
                    recorder::hud::CountdownMsg::Cancel => {
                        self.handle_recorder_msg(recorder::Msg::Cancel);
                    }
                }
                changed = true;
            }
            self.countdown_messages = Some(receiver);
        }
        if let Some(receiver) = self.hud_messages.take() {
            while let Ok(msg) = receiver.try_recv() {
                on_hud_msg(self, msg);
                changed = true;
            }
            self.hud_messages = Some(receiver);
        }

        let countdown_state = recorder::hud::CountdownState {
            phase: self.recorder.phase,
            countdown: self.recorder.countdown,
        };
        let countdown_active = self.recorder.phase == ezdit_capture::RecorderPhase::Countdown;
        if let Some(bridge) = self.countdown_bridge.as_ref()
            && let Ok(mut bridge) = bridge.lock()
        {
            let became_active = countdown_active && !bridge.active;
            let became_idle = !countdown_active && bridge.active;
            let state_changed = bridge.state != countdown_state;
            bridge.state = countdown_state;
            bridge.active = countdown_active;
            if let Some(overlay) = bridge.overlay.clone() {
                if became_active {
                    overlay.show();
                } else if became_idle {
                    overlay.hide();
                }
                if state_changed || became_active || became_idle {
                    overlay.update(|_, _| {});
                }
            }
            if state_changed || became_active || became_idle {
                changed = true;
            }
        }

        let Some(bridge) = self.hud_bridge.as_ref() else {
            return changed;
        };
        let hud = self.recorder.hud();
        let active = matches!(
            self.recorder.phase,
            ezdit_capture::RecorderPhase::Recording | ezdit_capture::RecorderPhase::Paused
        );
        let Ok(mut bridge) = bridge.lock() else {
            return changed;
        };
        let became_active = active && !bridge.active;
        let became_idle = !active && bridge.active;
        let state_changed = bridge.state != hud;
        let size = hud.window_size();
        bridge.state = hud;
        bridge.active = active;
        if let Some(overlay) = bridge.overlay.clone() {
            if active {
                if became_active || bridge.size != size {
                    overlay.resize((size.0 as f32, size.1 as f32));
                    bridge.size = size;
                }
                if became_active {
                    overlay.show();
                }
            } else if became_idle {
                overlay.hide();
            }
            if state_changed || became_active || became_idle {
                // The overlay's view reads `bridge.state`; asking for a frame repaints the clock
                // and controls without a second window to keep in sync.
                overlay.update(|_, _| {});
            }
        }
        if state_changed || became_active || became_idle {
            changed = true;
        }
        changed
    }

    /// Starts or continues a panel resize gesture.
    pub fn resize_panel(&mut self, panel: shell::Panel, phase: Phase, travel: f32) {
        let target = match panel {
            shell::Panel::Media => Resize::Media,
            shell::Panel::Inspector => Resize::Inspector,
            shell::Panel::Timeline => Resize::Timeline,
        };
        match phase {
            Phase::Down => {
                self.resize = target;
                if matches!(target, Resize::Media) {
                    self.media_w_auto = false;
                }
                if matches!(target, Resize::Timeline) {
                    self.timeline_h_auto = false;
                }
                self.resize_origin = match target {
                    Resize::Media => self.media_w,
                    Resize::Inspector => self.inspector_w,
                    Resize::Timeline => self.timeline_h,
                    Resize::None => 0.0,
                };
            }
            Phase::Move => {
                if self.resize != target {
                    return;
                }
                match target {
                    Resize::Media => {
                        self.media_w = (self.resize_origin + travel)
                            .clamp(metrics::MEDIA_MIN, metrics::MEDIA_MAX);
                    }
                    Resize::Inspector => {
                        self.inspector_w = (self.resize_origin - travel)
                            .clamp(metrics::INSPECTOR_MIN, metrics::INSPECTOR_MAX);
                    }
                    Resize::Timeline => {
                        self.timeline_h = (self.resize_origin - travel)
                            .clamp(metrics::TIMELINE_MIN, metrics::TIMELINE_MAX);
                    }
                    Resize::None => {}
                }
            }
            Phase::Up => self.resize = Resize::None,
        }
    }

    fn palette_edit(&mut self) -> &mut TextEdit {
        &mut self.palette.query
    }

    fn move_palette_selection(&mut self, delta: i32) {
        let len = self.palette.filtered(&self.commands).len();
        self.palette.move_selection(delta, len);
        self.palette.clamp(len);
    }

    fn activate_palette(&mut self, position: usize) {
        let filtered = self.palette.filtered(&self.commands);
        if let Some(index) = filtered.get(position) {
            let run = self.commands[*index].run;
            run(self);
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for App {
    /// Cancels a running export and joins its probe/worker threads.
    ///
    /// The export worker initialises wgpu (libvulkan/GLX) and FFmpeg; a detached
    /// worker outliving the shell keeps touching those process-global libraries
    /// while libc runs static destructors at process exit, which aborts the
    /// process with SIGSEGV or `double free or corruption` (SIGABRT) even though
    /// the test itself already passed.
    fn drop(&mut self) {
        if let Some(cancel) = &self.matte_download_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.export_cancel.cancel();
        for worker in self.export_workers.drain(..) {
            if worker.join().is_err() {
                tracing::debug!("an export worker panicked during shutdown");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Host adapters: the shell's panels bind to this one App state.

impl inspector::Host for App {
    fn project(&self) -> &Project {
        self.store.project()
    }

    fn project_arc(&self) -> Arc<Project> {
        self.store.project_arc()
    }

    fn playhead(&self) -> f64 {
        self.transport.time()
    }

    fn selected_clip(&self) -> Option<ClipId> {
        self.store.selected_clip().cloned()
    }

    fn ui(&self) -> &inspector::InspectorUi {
        &self.inspector_ui
    }

    fn ui_mut(&mut self) -> &mut inspector::InspectorUi {
        &mut self.inspector_ui
    }

    fn commit(&mut self, label: &'static str, next: Arc<Project>) {
        if Arc::ptr_eq(&self.store.project_arc(), &next) {
            return;
        }
        let next_project = (*next).clone();
        self.store.execute(
            label,
            Box::new(move |project| {
                if *project == next_project {
                    return false;
                }
                *project = next_project;
                true
            }),
        );
    }

    fn begin_gesture(&mut self, label: &'static str) {
        self.store.begin_transaction(label);
    }

    fn end_gesture(&mut self) {
        self.store.commit_transaction();
    }

    fn can_regenerate_auto_edit(&self, clip: &ClipId) -> bool {
        self.telemetry_by_clip.contains_key(clip.as_str())
    }

    fn regenerate_auto_edit(&mut self, clip: &ClipId) {
        let Some(telemetry) = self.telemetry_by_clip.get(clip.as_str()).cloned() else {
            self.toast_info(
                "No recording telemetry",
                "Record this clip with ezdit to regenerate from its input.",
            );
            return;
        };
        let result = crate::flows::recording::commit_regenerated_auto_edit(
            &mut self.store,
            clip,
            &telemetry,
            &crate::flows::recording::AutoEditOptions::default(),
        );
        if let Some(warning) = &result.warning {
            self.toasts
                .warning("Auto-edit", Some(warning.clone()), self.last_clock);
        } else if let Some(notice) = &result.notice {
            self.toast_info("Auto-edit", notice.clone());
        } else {
            self.toasts.success(
                "Auto-edit regenerated",
                Some(format!(
                    "{} zooms · {} keys · {} click SFX",
                    result.auto_zoom_added, result.keystrokes_added, result.sfx_clicks
                )),
                self.last_clock,
            );
        }
    }

    fn open_captions(&mut self) {
        self.open_captions_dialog();
    }

    fn upload_background(&mut self, kind: BackgroundType) {
        if self.import_in_flight {
            self.toast_info(
                "Import in progress",
                "Wait for the current import to finish, then upload again.",
            );
            return;
        }
        self.pending_background_upload = Some(kind);
        self.import_in_flight = true;
        work::spawn_background_picker(self.events_tx.clone(), Arc::clone(&self.media_engine), kind);
    }

    fn background_blur_status(&self, clip: &Clip) -> inspector::BlurStatus {
        if let Some(progress) = self.matte_download_progress {
            return inspector::BlurStatus::Downloading(progress);
        }
        match self.matte.clip_status(&clip.id) {
            MatteClipStatus::Ready => inspector::BlurStatus::Ready,
            MatteClipStatus::Preparing(progress) => {
                inspector::BlurStatus::Preparing(progress.unwrap_or(0.0))
            }
            MatteClipStatus::MissingModel => inspector::BlurStatus::MissingModel,
            MatteClipStatus::Failed(message) => inspector::BlurStatus::Failed(message),
            MatteClipStatus::Idle => {
                if crate::flows::matte::needs_matte(clip) {
                    inspector::BlurStatus::Preparing(0.0)
                } else {
                    inspector::BlurStatus::Ready
                }
            }
        }
    }

    fn download_matte_model(&mut self) {
        if self.matte_download_cancel.is_some() {
            self.toast_info(
                "Downloading webcam model",
                "Wait for it to finish, or cancel it in the Webcam card.",
            );
            return;
        }
        if self.matte.model_path().is_some() {
            // Model present: this is the failed-clip Retry path.
            self.matte_error_shown = None;
            self.matte_dirty = true;
            self.toast_info(
                "Preparing background blur",
                "Segmenting the webcam clip in the background.",
            );
            return;
        }
        self.matte_download_generation = self.matte_download_generation.wrapping_add(1);
        let generation = self.matte_download_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.matte_download_cancel = Some(Arc::clone(&cancel));
        self.matte_download_progress = Some(0.0);
        let worker = work::spawn_matte_model_download(
            self.events_tx.clone(),
            generation,
            self.app_data.join("models"),
            cancel,
        );
        if worker.is_none() {
            self.matte_download_cancel = None;
            self.matte_download_progress = None;
            tracing::warn!("webcam matte model download thread could not start");
            self.toasts.error(
                "Background blur",
                Some("Could not start the webcam model download.".to_owned()),
                self.last_clock,
            );
        }
    }

    fn cancel_matte_download(&mut self) {
        if let Some(cancel) = &self.matte_download_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl media::MediaHost for App {
    fn media(&self) -> &MediaLibrary {
        &self.media_library
    }

    fn media_mut(&mut self) -> &mut MediaLibrary {
        &mut self.media_library
    }

    fn close_relink(&mut self) {
        self.media_library.close_relink();
    }

    fn open_youtube_import(&mut self) {
        self.open_youtube_dialog();
    }

    fn insert_selected_media(&mut self) {
        self.insert_selected_media_asset();
    }

    fn delete_selected_media(&mut self) {
        let Some(id) = self.media_library.selected.clone() else {
            return;
        };
        inspector::Host::edit_project(self, "Delete media", |project| {
            let mut changed = false;
            for track in &mut project.tracks {
                let before = track.clips.len();
                track
                    .clips
                    .retain(|clip| clip.media_id.as_ref() != Some(&id));
                changed |= track.clips.len() != before;
            }
            if let Some(assets) = project.assets.as_mut() {
                let before = assets.len();
                assets.retain(|asset| asset.id != id);
                changed |= assets.len() != before;
                if assets.is_empty() {
                    project.assets = None;
                }
            }
            changed
        });
        self.media_library.remove(&id);
    }
}

impl projects::ProjectHost for App {
    fn menu(&self) -> &ProjectMenu {
        &self.project_menu_state
    }

    fn menu_mut(&mut self) -> &mut ProjectMenu {
        &mut self.project_menu_state
    }

    fn name_edit(&mut self) -> &mut TextEdit {
        &mut self.project_menu_state.draft
    }

    fn close_menu(&mut self) {
        self.project_menu_state.close();
        self.project_menu_open = false;
    }
}

fn commands() -> Vec<Command<App>> {
    vec![
        Command {
            id: "play",
            title: "Play / pause",
            hint: "Transport",
            keys: "Space".to_string(),
            glyph: &icons::Play,
            run: |s| s.toggle_play(),
        },
        Command {
            id: "export",
            title: "Export MP4",
            hint: "File",
            keys: shortcuts::label(&["Mod", "E"]),
            glyph: &icons::Download,
            run: |s| s.open_export(),
        },
        Command {
            id: "import",
            title: "Import media",
            hint: "File",
            keys: shortcuts::label(&["Mod", "O"]),
            glyph: &icons::Upload,
            run: |s| s.import_media(),
        },
        Command {
            id: "youtube-import",
            title: "Import from YouTube",
            hint: "File",
            keys: shortcuts::label(&["Mod", "Shift", "Y"]),
            glyph: &icons::Youtube,
            run: |s| s.open_youtube_dialog(),
        },
        Command {
            id: "media",
            title: "Toggle media panel",
            hint: "View",
            keys: shortcuts::label(&["Mod", "B"]),
            glyph: &icons::PanelLeft,
            run: |s| s.toggle_media(),
        },
        Command {
            id: "inspector",
            title: "Toggle inspector",
            hint: "View",
            keys: shortcuts::label(&["Mod", "I"]),
            glyph: &icons::PanelRight,
            run: |s| s.toggle_inspector(),
        },
        Command {
            id: "timeline",
            title: "Toggle timeline",
            hint: "View",
            keys: shortcuts::label(&["Mod", "J"]),
            glyph: &icons::Rows,
            run: |s| s.toggle_timeline(),
        },
        Command {
            id: "shortcuts",
            title: "Keyboard shortcuts",
            hint: "Help",
            keys: shortcuts::label(&["Mod", "/"]),
            glyph: &icons::Keyboard,
            run: |s| s.open_cheatsheet(),
        },
        Command {
            id: "perf",
            title: "Toggle performance overlay",
            hint: "Developer",
            keys: "F12".to_string(),
            glyph: &icons::Gauge,
            run: |s| s.perf.open = !s.perf.open,
        },
        Command {
            id: "undo",
            title: "Undo",
            hint: "Edit",
            keys: shortcuts::label(&["Mod", "Z"]),
            glyph: &icons::Undo,
            run: |s| s.undo(),
        },
        Command {
            id: "redo",
            title: "Redo",
            hint: "Edit",
            keys: shortcuts::label(&["Mod", "Shift", "Z"]),
            glyph: &icons::Redo,
            run: |s| s.redo(),
        },
        Command {
            id: "captions",
            title: "Generate captions",
            hint: "ML",
            keys: shortcuts::label(&["Mod", "Shift", "C"]),
            glyph: &icons::Captions,
            run: |s| s.open_captions_dialog(),
        },
        Command {
            id: "voiceover",
            title: "Record voiceover",
            hint: "Audio",
            keys: shortcuts::label(&["Mod", "Shift", "V"]),
            glyph: &icons::Mic,
            run: |s| s.open_voiceover(),
        },
        Command {
            id: "record",
            title: "Record screen",
            hint: "Capture",
            keys: "REC".to_string(),
            glyph: &icons::Video,
            run: |s| s.open_recorder_setup(),
        },
        Command {
            id: "settings",
            title: "Settings",
            hint: "App",
            keys: shortcuts::label(&["Mod", ","]),
            glyph: &icons::Settings,
            run: |s| s.open_settings_dialog(),
        },
        Command {
            id: "save",
            title: "Save project now",
            hint: "File",
            keys: shortcuts::label(&["Mod", "S"]),
            glyph: &icons::Check,
            run: |s| s.save_now(),
        },
    ]
}

fn dismiss_toast(app: &mut App, id: u64) {
    app.toasts.dismiss(id);
}

fn close_export(app: &mut App) {
    app.export_open = false;
    app.export_state.open = false;
}

fn close_cheatsheet(app: &mut App) {
    app.cheatsheet_open = false;
}

fn close_palette(app: &mut App) {
    app.palette.close();
}

fn close_captions(app: &mut App) {
    app.captions_state.open = false;
}

fn close_captions_language(app: &mut App) {
    app.captions_state
        .apply(dialogs::captions::Msg::CloseLanguage);
}

fn close_youtube(app: &mut App) {
    // Only a close of the visible modal cancels: closing it is how the user
    // backed out before. With the modal already closed (background download
    // in the floating card) this path is unreachable, and Escape in the
    // editor must not kill a download the user is happily working past.
    if app.youtube_state.open && app.youtube_state.phase == dialogs::youtube::Phase::Downloading {
        app.cancel_youtube_download();
    }
    app.youtube_state.open = false;
}

fn close_voiceover(app: &mut App) {
    if app.voiceover_state.phase == dialogs::voiceover::Phase::Recording
        && let Some(stop) = app.voiceover_stop.take()
    {
        let _ = stop.send(());
    }
    app.voiceover_state.open = false;
}

fn close_settings(app: &mut App) {
    app.settings_state.open = false;
}

fn close_recorder_setup(app: &mut App) {
    app.recorder_setup_open = false;
    // Closing the dialog without recording releases the phone server immediately (no-op when
    // it never started, i.e. a normal camera was picked).
    if !app.recorder.is_active() {
        app.stop_phone_camera();
    }
}

fn export_filename_edit(app: &mut App) -> &mut TextEdit {
    &mut app.export_state.filename
}

fn voiceover_name_edit(app: &mut App) -> &mut TextEdit {
    &mut app.voiceover_state.name
}

fn youtube_url_edit(app: &mut App) -> &mut TextEdit {
    &mut app.youtube_state.url
}

fn on_export_msg(app: &mut App, msg: dialogs::export::Msg) {
    use dialogs::export::Msg;
    match msg {
        Msg::Start | Msg::Retry => {
            app.export_state.apply(msg);
            app.start_export();
        }
        Msg::Cancel => {
            app.export_cancel.cancel();
            app.export_generation = app.export_generation.wrapping_add(1);
            app.export_state.apply(msg);
            app.export_cancel = CancelToken::new();
        }
        Msg::ChooseOutput => {
            app.export_state.apply(msg);
            work::spawn_export_dir_picker(app.events_tx.clone());
        }
        Msg::Reveal => {
            let path = PathBuf::from(app.export_state.output_path());
            let done = app.export_state.phase == dialogs::export::Phase::Done;
            let target = if done {
                path
            } else {
                path.parent().map_or_else(
                    || PathBuf::from(app.export_state.output_dir.clone()),
                    Path::to_path_buf,
                )
            };
            work::spawn_reveal(target);
        }
        other => app.export_state.apply(other),
    }
}

fn on_captions_msg(app: &mut App, msg: dialogs::captions::Msg) {
    use dialogs::captions::Msg;
    match msg {
        Msg::Refresh => {
            app.captions_state.apply(msg);
            work::spawn_captions_hex_status(app.events_tx.clone());
        }
        Msg::StartHex => {
            app.captions_state.apply(msg);
            work::spawn_captions_hex_start(app.events_tx.clone());
        }
        Msg::OpenHexDownload => {
            app.captions_state.apply(msg);
            work::spawn_open_url(ezdit_ml::HEX_DOWNLOAD_URL);
        }
        Msg::Generate | Msg::Retry => {
            app.captions_state.apply(msg);
            app.captions_generation = app.captions_generation.wrapping_add(1);
            let generation = app.captions_generation;
            app.captions_cancel = Arc::new(AtomicBool::new(false));
            let code = app.captions_state.language_code();
            let language = (code != "auto").then(|| code.to_owned());
            work::spawn_captions_generate(
                app.events_tx.clone(),
                generation,
                Arc::clone(&app.media_engine),
                app.store.project().clone(),
                language,
                Arc::clone(&app.captions_cancel),
            );
        }
        Msg::Cancel => {
            app.captions_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            app.captions_generation = app.captions_generation.wrapping_add(1);
            app.captions_state.apply(msg);
        }
        other => app.captions_state.apply(other),
    }
}

fn on_voiceover_msg(app: &mut App, msg: dialogs::voiceover::Msg) {
    use dialogs::voiceover::Msg;
    match msg {
        Msg::Start => {
            app.voiceover_state.apply(msg);
            let (stop_tx, stop_rx) = channel::<()>();
            app.voiceover_stop = Some(stop_tx);
            let name = app.voiceover_state.take_name();
            work::spawn_voiceover(app.events_tx.clone(), stop_rx, app.bundle_media_dir(), name);
        }
        Msg::Stop => {
            app.voiceover_state.apply(msg);
            if let Some(stop) = app.voiceover_stop.take() {
                let _ = stop.send(());
            }
        }
        Msg::Retake => {
            if let Some(stop) = app.voiceover_stop.take() {
                let _ = stop.send(());
            }
            app.pending_voiceover_take = None;
            app.voiceover_state.apply(msg);
        }
        Msg::Confirm => app.confirm_voiceover(),
    }
}

fn on_youtube_msg(app: &mut App, msg: dialogs::youtube::Msg) {
    use dialogs::youtube::Msg;
    match msg {
        Msg::Import => {
            // The one and only spawn point: an explicit Import click. Validation is
            // pure and local; the worker thread and `yt-dlp` start only past it.
            if let Some((url, mode)) = app.youtube_state.try_start() {
                app.youtube_generation = app.youtube_generation.wrapping_add(1);
                let generation = app.youtube_generation;
                let (cancel_tx, cancel_rx) = channel::<()>();
                app.youtube_cancel = Some(cancel_tx);
                work::spawn_youtube_download(
                    app.events_tx.clone(),
                    generation,
                    url,
                    mode,
                    app.bundle_media_dir(),
                    Arc::clone(&app.media_engine),
                    cancel_rx,
                );
                // Close the modal immediately: the download continues in the
                // non-intrusive floating card (bottom-right) while the user
                // keeps working in the editor.
                app.youtube_state.open = false;
            }
        }
        Msg::Cancel => {
            app.cancel_youtube_download();
            app.youtube_state.apply(dialogs::youtube::Msg::Cancel);
            app.youtube_state.open = false;
        }
        Msg::Dismiss => {
            // The floating card's dismiss only clears a finished/failed state;
            // a running download is stopped with Cancel, never silently dropped.
            if app.youtube_state.phase != dialogs::youtube::Phase::Downloading {
                app.youtube_state.apply(dialogs::youtube::Msg::Dismiss);
                app.youtube_state.open = false;
            }
        }
        other => app.youtube_state.apply(other),
    }
}

fn on_settings_msg(app: &mut App, msg: dialogs::settings::Msg) {
    app.settings_state.apply(msg);
    app.apply_settings_preferences();
}

fn on_recorder_msg(app: &mut App, msg: recorder::Msg) {
    app.handle_recorder_msg(msg);
}

fn on_hud_msg(app: &mut App, msg: recorder::HudMsg) {
    match msg {
        recorder::HudMsg::TogglePause => app.handle_recorder_msg(recorder::Msg::TogglePause),
        recorder::HudMsg::Stop => app.handle_recorder_msg(recorder::Msg::Stop),
        recorder::HudMsg::ToggleCollapsed => {
            app.recorder.hud_collapsed = !app.recorder.hud_collapsed;
        }
        recorder::HudMsg::OpenEditor => {}
    }
}

fn on_permission(app: &mut App, permission: recorder::Permission) {
    let fix = permission.fix(app.recorder.platform);
    app.toast_info(permission.title(), fix.to_owned());
    spawn_permission_settings(permission, app.recorder.platform);
    app.onboarding.granted(permission);
}

/// Opens the OS settings pane named by a permission card (background thread).
fn spawn_permission_settings(permission: recorder::Permission, platform: recorder::Platform) {
    let command = match platform {
        recorder::Platform::MacOs => {
            let pane = match permission {
                recorder::Permission::Microphone => "Privacy_Microphone",
                recorder::Permission::Camera => "Privacy_Camera",
                recorder::Permission::Screen => "Privacy_ScreenCapture",
                recorder::Permission::InputMonitoring => "Privacy_Accessibility",
                recorder::Permission::SystemAudio => "Privacy_Microphone",
            };
            Some((
                "open",
                vec![format!(
                    "x-apple.systempreferences:com.apple.preference.security?{pane}"
                )],
            ))
        }
        recorder::Platform::Windows => Some((
            "explorer",
            vec![
                match permission {
                    recorder::Permission::Microphone | recorder::Permission::SystemAudio => {
                        "ms-settings:privacy-microphone"
                    }
                    recorder::Permission::Camera => "ms-settings:privacy-webcam",
                    _ => "ms-settings:privacy",
                }
                .to_owned(),
            ],
        )),
        recorder::Platform::LinuxX11 | recorder::Platform::LinuxWayland => {
            Some(("gnome-control-center", vec!["sound".to_owned()]))
        }
    };
    let Some((program, args)) = command else {
        return;
    };
    if std::thread::Builder::new()
        .name("ezdit-permission-settings".to_owned())
        .spawn(move || {
            let _ = std::process::Command::new(program).args(args).spawn();
        })
        .is_err()
    {
        tracing::warn!("could not open the platform settings pane");
    }
}

/// Maps the export engine's phase onto the dialog's progress stage.
fn export_stage(phase: ezdit_export::ExportPhase) -> dialogs::export::Stage {
    use dialogs::export::Stage;
    match phase {
        ezdit_export::ExportPhase::Preparing => Stage::Preparing,
        ezdit_export::ExportPhase::Audio => Stage::Audio,
        ezdit_export::ExportPhase::Video => Stage::Video,
        ezdit_export::ExportPhase::Finalizing => Stage::Finalizing,
        ezdit_export::ExportPhase::Done => Stage::Done,
    }
}

fn export_quality(quality: dialogs::export::Quality) -> ezdit_export::ExportQuality {
    use dialogs::export::Quality;
    match quality {
        Quality::Compact => ezdit_export::ExportQuality::Low,
        Quality::Balanced => ezdit_export::ExportQuality::High,
        Quality::Best => ezdit_export::ExportQuality::VeryHigh,
    }
}

/// Builds the media bin from a document's asset records.
///
/// With a bundle root, paths resolve against it and missing files are
/// flagged for relink. Without one (the seeded demo), relative paths are
/// kept as display labels and nothing reads as missing.
fn build_media_library(project: &Project, bundle: Option<&Path>) -> MediaLibrary {
    let assets = project
        .assets
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|asset| {
            let path = asset.abs_path.as_deref().map(PathBuf::from).or_else(|| {
                asset
                    .rel_path
                    .as_deref()
                    .map(|rel| bundle.map_or_else(|| PathBuf::from(rel), |root| root.join(rel)))
            });
            let missing = bundle.is_some_and(|_| path.as_ref().is_none_or(|p| !p.is_file()));
            media::BinAsset {
                missing,
                ..media::BinAsset::from_project_asset(asset, path)
            }
        })
        .collect();
    MediaLibrary::demo(assets)
}

fn placement_for_asset(
    bin: &media::BinAsset,
    project_asset: &ProjectAsset,
) -> ezdit_editor::placement::PlacementAsset {
    ezdit_editor::placement::PlacementAsset {
        start_offset: 0.0,
        id: bin.id.clone(),
        name: bin.name.clone(),
        kind: project_asset.metadata.kind,
        clip_kind: None,
        duration: (project_asset.metadata.duration > 0.0)
            .then_some(project_asset.metadata.duration),
        width: (bin.width > 0).then_some(bin.width),
        height: (bin.height > 0).then_some(bin.height),
        // Tier 1 (voice): a voiceover dragged from the bin keeps full
        // volume; plain imports take the per-kind placement default.
        volume: (bin.source == media::AssetSource::Voiceover)
            .then_some(ezdit_editor::placement::VOICE_VOLUME),
    }
}

/// Loads persisted shell settings (autosave + inspector/export toggles).
///
/// Returns `(autosave_enabled, settings)`. A tiny synchronous read of one
/// small JSON file at startup; missing or unreadable files yield defaults.
fn load_settings(app_data: &Path) -> (bool, Settings) {
    let mut settings = Settings::default();
    let mut autosave = true;
    let path = app_data.join("settings.json");
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
    {
        autosave = value["autosave"].as_bool().unwrap_or(true);
        settings.safe_margins = value["safeMargins"].as_bool().unwrap_or(false);
        settings.motion_blur = value["motionBlur"].as_bool().unwrap_or(false);
        settings.burn_captions = value["burnCaptions"].as_bool().unwrap_or(true);
        settings.quality = value["quality"].as_f64().map_or(80.0, |v| v as f32);
    }
    (autosave, settings)
}

fn persist_settings(app_data: &Path, preferences: &dialogs::settings::Preferences) {
    let root = app_data.to_path_buf();
    let (autosave, safe_margins, motion_blur, burn_captions, quality) = (
        preferences.autosave,
        preferences.safe_margins,
        preferences.motion_blur,
        preferences.burn_captions,
        preferences.quality,
    );
    if std::thread::Builder::new()
        .name("ezdit-save-settings".to_owned())
        .spawn(move || {
            let _ = std::fs::create_dir_all(&root);
            let value = serde_json::json!({
                "autosave": autosave,
                "safeMargins": safe_margins,
                "motionBlur": motion_blur,
                "burnCaptions": burn_captions,
                "quality": quality,
            });
            if let Ok(text) = serde_json::to_string_pretty(&value) {
                let _ = std::fs::write(root.join("settings.json"), text);
            }
        })
        .is_err()
    {
        tracing::warn!("could not start the settings writer thread");
    }
}

/// Creates the debounced autosaver writing into the current bundle.
fn make_autosave(bundle_path: Arc<Mutex<PathBuf>>) -> Option<Arc<Autosave>> {
    let save = move |project: &Project| -> Result<(), StorageError> {
        let path = bundle_path
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        if path.as_os_str().is_empty() {
            return Err(StorageError::InvalidProject {
                message: "No project folder is open to save into.".to_owned(),
            });
        }
        match Bundle::open(&path) {
            Ok(bundle) => bundle.save(project),
            Err(StorageError::AlreadyExists { .. }) => Bundle::open(&path)?.save(project),
            Err(_) => {
                let bundle = Bundle::create(&path, project)?;
                bundle.save(project)
            }
        }
    };
    match Autosave::with_default_delay(save) {
        Ok(autosave) => Some(Arc::new(autosave)),
        Err(error) => {
            tracing::error!(%error, "autosave could not start");
            None
        }
    }
}

/// A quiet build of the demo project: three tracks and three assets.
#[cfg(test)]
fn demo_project() -> Project {
    let mut project = Project::blank(ProjectId::from("demo-ship-faster"), "Demo — Ship faster");
    project.tracks = vec![
        Track {
            id: TrackId::from("track-webcam"),
            kind: TrackKind::Video,
            name: "Webcam".to_string(),
            muted: false,
            locked: false,
            clips: vec![demo_clip("clip-webcam", "Webcam", ClipKind::Webcam, 27.0)],
            extra: Default::default(),
        },
        Track {
            id: TrackId::from("track-screen"),
            kind: TrackKind::Video,
            name: "Screen".to_string(),
            muted: false,
            locked: false,
            clips: vec![demo_clip(
                "clip-screen",
                "Screen recording",
                ClipKind::Screen,
                27.0,
            )],
            extra: Default::default(),
        },
        Track {
            id: TrackId::from("track-narration"),
            kind: TrackKind::Audio,
            name: "Microphone".to_string(),
            muted: false,
            locked: false,
            clips: vec![demo_clip(
                "clip-narration",
                "Narration",
                ClipKind::Audio,
                27.0,
            )],
            extra: Default::default(),
        },
    ];
    project.assets = Some(vec![
        ProjectAsset {
            id: AssetId::from("asset-webcam"),
            name: "Webcam.mov".to_string(),
            rel_path: Some("media/webcam.mov".to_string()),
            abs_path: None,
            fingerprint: "demo-webcam".to_string(),
            metadata: video_meta(1280, 720, 27.0),
            extra: Default::default(),
        },
        ProjectAsset {
            id: AssetId::from("asset-screen"),
            name: "Screen 2026-12-04.mov".to_string(),
            rel_path: Some("media/screen.mov".to_string()),
            abs_path: None,
            fingerprint: "demo-screen".to_string(),
            metadata: video_meta(1920, 1080, 27.0),
            extra: Default::default(),
        },
        ProjectAsset {
            id: AssetId::from("asset-voice"),
            name: "Narration.wav".to_string(),
            rel_path: Some("media/narration.wav".to_string()),
            abs_path: None,
            fingerprint: "demo-voice".to_string(),
            metadata: audio_meta(27.0),
            extra: Default::default(),
        },
    ]);
    project
}

#[cfg(test)]
fn demo_clip(id: &str, name: &str, kind: ClipKind, duration: f64) -> Clip {
    let transform = match kind {
        ClipKind::Webcam => Transform {
            x: 1360.0,
            y: 660.0,
            width: 480.0,
            height: 360.0,
            ..Transform::default()
        },
        ClipKind::Audio => Transform::default(),
        _ => Transform {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            ..Transform::default()
        },
    };
    Clip {
        id: ClipId::from(id),
        name: name.to_string(),
        kind,
        start: 0.0,
        duration,
        source_in: 0.0,
        media_id: None,
        transform,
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
        extra: Default::default(),
    }
}

#[cfg(test)]
fn video_meta(width: u32, height: u32, duration: f64) -> AssetMetadata {
    AssetMetadata {
        kind: MediaKind::Video,
        duration,
        width,
        height,
        fps: Some(60.0),
        video_codec: Some("h264".to_string()),
        audio_codec: None,
        has_video: true,
        has_audio: false,
        rotation: 0,
        sample_rate: None,
        channels: None,
        bitrate: None,
        file_size: 0,
        mime_type: "video/quicktime".to_string(),
    }
}

#[cfg(test)]
fn audio_meta(duration: f64) -> AssetMetadata {
    AssetMetadata {
        kind: MediaKind::Audio,
        duration,
        width: 0,
        height: 0,
        fps: None,
        video_codec: None,
        audio_codec: Some("pcm_s16le".to_string()),
        has_video: false,
        has_audio: true,
        rotation: 0,
        sample_rate: Some(48_000),
        channels: Some(2),
        bitrate: None,
        file_size: 0,
        mime_type: "audio/wav".to_string(),
    }
}

/// A deterministic BGRA stand-in for the composited preview.
///
/// T3.3 replaces the source with `ezdit-render`'s output; the surface push contract is identical.
fn push_demo_frame(surface: &NativeSurface) -> Result<(), String> {
    const W: usize = 960;
    const H: usize = 540;
    let mut px = vec![0u8; W * H * 4];
    for y in 0..H {
        let t = y as f32 / H as f32;
        let shade = 13.0 - 4.0 * t;
        fill_rect(
            &mut px,
            W,
            0,
            y,
            W,
            1,
            [shade as u8, shade as u8, (shade - 1.0) as u8, 255],
        );
    }
    // Editor window.
    fill_rect(&mut px, W, 96, 64, 768, 404, [26, 26, 24, 255]);
    fill_rect(&mut px, W, 96, 64, 768, 26, [23, 23, 21, 255]);
    for (index, color) in [[201, 122, 107], [201, 162, 95], [143, 174, 150]]
        .into_iter()
        .enumerate()
    {
        fill_circle(
            &mut px,
            W,
            112 + index as i32 * 16,
            77,
            4,
            [color[0], color[1], color[2], 255],
        );
    }
    // Sidebar.
    fill_rect(&mut px, W, 96, 90, 140, 378, [16, 16, 15, 255]);
    for row in 0..7 {
        let alpha = if row == 1 {
            [36, 36, 32, 255]
        } else {
            [30, 30, 27, 255]
        };
        fill_rect(&mut px, W, 108, 104 + row * 22, 96, 12, alpha);
    }
    // Code lines.
    let lines = [
        (236, 150, 300, [169, 188, 201, 255]),
        (552, 150, 210, [173, 167, 157, 255]),
        (236, 168, 420, [143, 174, 150, 255]),
        (300, 186, 360, [201, 162, 95, 255]),
        (236, 204, 480, [130, 124, 114, 255]),
        (260, 222, 300, [169, 188, 201, 255]),
        (236, 240, 520, [173, 167, 157, 255]),
        (236, 258, 260, [143, 174, 150, 255]),
        (300, 276, 380, [130, 124, 114, 255]),
        (236, 294, 440, [169, 188, 201, 255]),
        (236, 312, 340, [130, 124, 114, 255]),
        (260, 330, 300, [201, 162, 95, 255]),
    ];
    for (x, y, w, color) in lines {
        fill_rect(&mut px, W, x, y, w, 7, color);
    }
    // Synthetic cursor ring.
    for radius in 26..42 {
        ring(&mut px, W, 700, 336, radius, [233, 228, 216, 255]);
    }
    fill_rect(&mut px, W, 660, 296, 16, 16, [233, 228, 216, 255]);

    present_bgra(surface, W as u32, H as u32, px, 1)
}

/// Presents a composited BGRA frame on Rune's preview surface.
///
/// This is the seam `ezdit-render` fills in T3.3: the compositor renders the scene into a
/// texture, reads it back once, and hands the bytes here. Rune owns the window swapchain.
pub fn present_bgra(
    surface: &NativeSurface,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    frame_id: u64,
) -> Result<(), String> {
    if width == 0 || height == 0 {
        let error = ezdit_render::RenderError::InvalidTarget { width, height };
        return Err(error.to_string());
    }
    let expected = width as usize * height as usize * 4;
    if bgra.len() != expected {
        return Err(format!(
            "The preview frame is {} bytes; a {width}×{height} BGRA frame needs {expected}.",
            bgra.len()
        ));
    }
    surface.push_bytes(
        ByteFrame {
            width,
            height,
            format: Format::Bgra,
            color: ColorInfo::default(),
            planes: [bgra, Vec::new()],
        },
        frame_id,
    )
}

fn fill_rect(px: &mut [u8], width: usize, x: usize, y: usize, w: usize, h: usize, color: [u8; 4]) {
    for row in y..(y + h).min(px.len() / (width * 4)) {
        let start = (row * width + x) * 4;
        let end = start + w * 4;
        if end > px.len() {
            break;
        }
        for pixel in px[start..end].as_chunks_mut::<4>().0 {
            *pixel = [color[2], color[1], color[0], color[3]];
        }
    }
}

fn fill_circle(px: &mut [u8], width: usize, cx: i32, cy: i32, r: i32, color: [u8; 4]) {
    for y in (cy - r)..=(cy + r) {
        for x in (cx - r)..=(cx + r) {
            if (x - cx).pow(2) + (y - cy).pow(2) <= r * r
                && x >= 0
                && y >= 0
                && (x as usize) < width
                && (y as usize) < px.len() / (width * 4)
            {
                let i = (y as usize * width + x as usize) * 4;
                px[i..i + 4].copy_from_slice(&[color[2], color[1], color[0], color[3]]);
            }
        }
    }
}

fn ring(px: &mut [u8], width: usize, cx: i32, cy: i32, r: i32, color: [u8; 4]) {
    for y in (cy - r)..=(cy + r) {
        for x in (cx - r)..=(cx + r) {
            let d = (x - cx).pow(2) + (y - cy).pow(2);
            if d <= r * r
                && d >= (r - 1) * (r - 1)
                && x >= 0
                && y >= 0
                && (x as usize) < width
                && (y as usize) < px.len() / (width * 4)
            {
                let i = (y as usize * width + x as usize) * 4;
                px[i..i + 4].copy_from_slice(&[color[2], color[1], color[0], color[3]]);
            }
        }
    }
}

/// The recorder setup modal over a scrim, when open.
fn recorder_setup_overlay(app: &App) -> Option<El> {
    if !app.recorder_setup_open {
        return None;
    }
    let card = recorder::pickers::setup(
        &app.recorder,
        &app.onboarding,
        on_recorder_msg,
        on_permission,
        |s: &mut App| s.onboarding.dismiss(),
    );
    Some(
        el().key("recorder/setup-overlay")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .items_center()
            .justify_center()
            .fill(palette().scrim)
            .modal(true, close_recorder_setup)
            .child(
                el().w_full()
                    .h_full()
                    .items_center()
                    .justify_center()
                    .child(card),
            ),
    )
}

/// The bottom-right stack: the YouTube floating progress card (while a
/// download runs in the background) above any toasts, in one pinned column
/// so the two never overlap. `None` when neither is showing.
fn progress_stack(app: &App) -> Option<El> {
    let floating = dialogs::youtube::floating_view(&app.youtube_state, on_youtube_msg);
    let toasts = app.toasts.stack(dismiss_toast);
    match (floating, toasts) {
        (None, None) => None,
        (floating, toasts) => Some(
            col()
                .key("progress-stack")
                .pin(
                    None,
                    None,
                    Some(12.0),
                    Some(crate::theme::metrics::STATUS_H + 10.0),
                )
                .w(320.0)
                .gap(8.0)
                .items_end()
                .children(floating)
                .children(toasts),
        ),
    }
}

/// Rune's view function: a pure tree from [`App`].
///
/// The body is built inside a popup layer so anchored dropdowns and menus collect into one
/// overlay mounted after everything else. Rune paints in tree order without a z-index, so this
/// is what keeps an open menu above the controls below its trigger.
pub fn view(app: &App, _cx: &mut Cx<App>) -> El {
    let (mut root, popups) = ui::with_popup_layer(|| view_body(app));
    for popup in popups {
        root = root.child(popup);
    }
    root
}

fn view_body(app: &App) -> El {
    let p = palette();
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(p.canvas)
        .clip_rounded(0.0)
        .on_layout(|s: &mut App, rect: [f32; 4]| s.responsive_window(rect[2], rect[3]))
        .on_drop_files(|s: &mut App, files, _tx| s.queue_import_paths(files.to_vec()))
        .on_drop_hover(|s: &mut App, over, _tx| s.media_library.set_dragging(over))
        .child(shell::header(app))
        .child(shell::body(app))
        .child(shell::timeline(app));

    if let Some(menu) = shell::project_menu(app) {
        root = root.child(menu);
    }
    root = root
        .children(progress_stack(app))
        .children(command_palette::view(
            &app.palette,
            &app.commands,
            App::palette_edit,
            close_palette,
            App::activate_palette,
            App::move_palette_selection,
        ))
        .children(dialogs::export::view(
            &app.export_state,
            close_export,
            export_filename_edit,
            on_export_msg,
        ))
        .children(dialogs::captions::view(
            &app.captions_state,
            close_captions,
            close_captions_language,
            on_captions_msg,
        ))
        .children(dialogs::voiceover::view(
            &app.voiceover_state,
            close_voiceover,
            voiceover_name_edit,
            on_voiceover_msg,
        ))
        .children(dialogs::youtube::view(
            &app.youtube_state,
            close_youtube,
            youtube_url_edit,
            on_youtube_msg,
        ))
        .children(dialogs::settings::view(
            &app.settings_state,
            close_settings,
            on_settings_msg,
        ))
        .children(dialogs::cheatsheet::view(
            app.cheatsheet_open,
            close_cheatsheet,
        ))
        .children(recorder_setup_overlay(app));
    if app.recorder.is_preparing() {
        root = root.child(recorder::countdown::preparing_view());
    }
    if app.perf.open {
        root = root.child(shell::perf_overlay(app));
    }
    root
}

/// Rune's per-frame poll: advance the transport, drain worker events,
/// expire toasts and update frame timing.
///
/// This is the only place worker results land: import batches, project
/// loads, export/caption progress, recorder snapshots and the finished
/// take are all applied here (on the UI thread, from plain data), never
/// inside the worker threads themselves.
pub fn poll(app: &mut App, clock: f64, tx: &mut Tx) -> bool {
    let dt = (clock - app.last_clock).max(0.0);
    app.last_clock = clock;
    if dt > 0.0 {
        app.perf.frame_ms = (dt * 1000.0) as f32;
        let instant = (1.0 / dt) as f32;
        app.perf.fps = if app.perf.fps > 0.0 {
            app.perf.fps * 0.9 + instant * 0.1
        } else {
            instant
        };
    }
    let mut changed = false;
    // Any play/scrub/edit/worker activity postpones the idle cache trim.
    let mut activity = false;

    // Sync the legacy export_open flag with the dialog state (tests and
    // older handlers still flip the bool).
    if app.export_open && !app.export_state.open {
        app.export_state.open = true;
    }

    // Media import requests: picker and drops probe on worker threads.
    if app.media_library.take_import_request() && !app.import_in_flight {
        app.import_in_flight = true;
        app.media_library.status = media::LibraryStatus::Importing;
        work::spawn_import_picker(app.events_tx.clone(), Arc::clone(&app.media_engine));
        changed = true;
    }
    if !app.pending_import_paths.is_empty() && !app.import_in_flight {
        app.import_in_flight = true;
        app.media_library.status = media::LibraryStatus::Importing;
        let paths = std::mem::take(&mut app.pending_import_paths);
        work::spawn_import_paths(paths, app.events_tx.clone(), Arc::clone(&app.media_engine));
        changed = true;
    }
    if app.media_library.tick(clock) {
        changed = true;
        activity = true;
    }

    // Project menu actions queued by the popover go to the library worker.
    if let Some(action) = app.project_menu_state.take() {
        app.send_project_command(ProjectCommand::Action(action));
        app.project_menu_open = false;
    }

    // Drain worker events.
    while let Ok(event) = app.events_rx.try_recv() {
        app.handle_worker_event(event);
        changed = true;
        activity = true;
    }
    // Timeline waveforms: apply finished peaks and request any missing
    // ones (decoding runs on worker threads, never here).
    if app.drain_waveforms() {
        changed = true;
        activity = true;
    }
    app.request_waveforms();

    // Drain recorder events.
    if let Some(receiver) = app.recorder_events_rx.take() {
        while let Ok(event) = receiver.try_recv() {
            app.handle_recorder_event(event);
            changed = true;
            activity = true;
        }
        app.recorder_events_rx = Some(receiver);
    }
    // Phone pairing status is pushed over a channel by the server (connect/resolution/FPS
    // transitions); drain it here instead of polling the server.
    if app.drain_phone_status() {
        changed = true;
    }
    // Mirror the take into the real floating HUD window and apply its button presses.
    if app.sync_hud() {
        changed = true;
    }

    // Voiceover timer follows the UI clock while the mic is rolling.
    if app.voiceover_state.phase == dialogs::voiceover::Phase::Recording {
        app.voiceover_state
            .tick((clock - app.voiceover_started_at).max(0.0));
        changed = true;
    }

    // Autosave: schedule on document change, surface the worker's status.
    let arc = app.store.project_arc();
    if !Arc::ptr_eq(&arc, &app.last_project_arc) {
        activity = true;
        app.last_project_arc = Arc::clone(&arc);
        // The lane stack follows the document: re-fit before the next view so a fresh
        // recording's tracks are visible without scrolling.
        app.refit_timeline_height();
        if app.save_enabled
            && let Some(autosave) = &app.autosave
        {
            autosave.schedule(Arc::clone(&arc));
        }
        if let Some(engine) = &app.audio_engine {
            engine.set_project(arc);
        }
    }
    if let Some(autosave) = &app.autosave {
        // Compare before allocating: in steady state poll runs every frame and the label is
        // unchanged, so no fresh String is built.
        match autosave.status() {
            SaveStatus::Idle | SaveStatus::Saved => {
                if app.save_label != "Saved locally" {
                    app.save_label = "Saved locally".to_string();
                    changed = true;
                }
            }
            SaveStatus::Saving => {
                if app.save_label != "Saving…" {
                    app.save_label = "Saving…".to_string();
                    changed = true;
                }
            }
            SaveStatus::Error(message) => {
                let text = if message.chars().count() > 48 {
                    message.chars().take(47).collect::<String>() + "…"
                } else {
                    message
                };
                if app.save_label != text {
                    app.save_label = text;
                    changed = true;
                }
            }
        }
    }

    // Webcam mattes: reconcile on document change, drain segmentation
    // results, and surface failures. Runs on the UI thread but only diffs
    // and polls; decoding/inference stay on the matte worker.
    if app.sync_mattes() {
        changed = true;
    }

    let playing = app.transport.is_playing();
    let mut now = app.transport.time();
    if playing {
        let duration = app.project_duration();
        if (app.transport.duration() - duration).abs() > 1e-9 {
            app.transport.set_duration(duration);
        }
        let clock_running = app
            .audio_engine
            .as_ref()
            .is_some_and(|engine| engine.clock().is_running());
        if clock_running {
            // The audio clock owns presentation. A transport position far from the last
            // presented time is an external scrub: mirror it into the engine instead of
            // overwriting it. Otherwise follow the clock silently (one atomic store, no
            // listener emit) so the playhead and preview glide at display rate.
            if (now - app.last_transport_time).abs() > dt + 0.5 {
                if let Some(engine) = &app.audio_engine {
                    engine.seek(now);
                }
            } else {
                now = app.presentation_time();
                app.transport.set_time(now);
            }
        } else {
            // No audio clock yet (engine starting, or no output device): the poll advances.
            app.transport.advance(dt);
            now = app.transport.time();
        }
        if app.timeline.follow_playhead(now) {
            // A page-scroll moved every baked-in clip position with it, so the tree must
            // rebuild this poll. Without this the clips stay at the old scroll offset
            // while the live playhead teleports left — playback looks like it loops.
            changed = true;
        }
        // The playhead is a Live binding, so playback needs frame polls but no view rebuild.
        tx.request_poll();
    } else if let Some(engine) = &app.audio_engine {
        // Paused seek sync: timeline scrubs move the transport directly; mirror jumps.
        if (now - app.last_transport_time).abs() > dt + 0.5 {
            engine.seek(now);
        }
    }
    if (now - app.last_transport_time).abs() > 1e-9 {
        activity = true;
    }
    app.last_transport_time = now;

    let duration = app.project_duration();
    if app.timeline.poll(now, dt, duration) {
        changed = true;
        activity = true;
    }
    if app.toasts.tick(clock) {
        changed = true;
    }
    // The perf overlay only needs ~4 Hz: redrawing it on every poll tick forced a
    // full view rebuild at display rate for a handful of numbers.
    if perf_due(app.perf.open, app.perf.last_refresh, clock) {
        app.perf.last_refresh = clock;
        tx.wake_after(std::time::Duration::from_secs_f64(PERF_REFRESH_SECS));
        changed = true;
    }
    let dpr = f64::from(tx.scale());
    let time = now;
    if app.preview.tick(time, &app.store, &app.surface, dpr) {
        changed = true;
    }

    // Idle memory diet: after >20 s paused with no play/scrub/edit or worker
    // activity, release every cached frame except the one on screen (the
    // pumps re-decode seamlessly on the next play or scrub). A wake-up is
    // scheduled for the deadline so the trim runs even when nothing else
    // polls the UI.
    if activity || playing {
        app.last_activity_clock = clock;
        app.idle_trimmed = false;
    } else if !app.idle_trimmed {
        let idle_for = (clock - app.last_activity_clock).max(0.0);
        if idle_for >= IDLE_TRIM_SECS {
            let freed = app.media_engine.trim_idle_cache();
            if freed > 0 {
                tracing::debug!(freed_bytes = freed, "trimmed idle frame cache");
            }
            app.idle_trimmed = true;
        } else {
            let remaining = (IDLE_TRIM_SECS - idle_for).clamp(0.05, IDLE_TRIM_SECS);
            tx.wake_after(std::time::Duration::from_secs_f64(remaining));
        }
    }
    changed
}

/// Rune's setup hook: hand the preview surface the frame waker.
pub fn setup(app: &mut App, wake: Waker) {
    app.surface.set_waker(wake.clone());
    app.app_wake = Some(wake.clone());
    app.preview.request_render();
    // The HUD window posts presses through the bridge; this waker lets a HUD button wake the
    // editor even while it has no other reason to draw.
    if let Some(bridge) = app.hud_bridge.as_ref()
        && let Ok(mut bridge) = bridge.lock()
    {
        bridge.main_wake = Some(wake.clone());
    }
    if let Some(bridge) = app.countdown_bridge.as_ref()
        && let Ok(mut bridge) = bridge.lock()
    {
        bridge.main_wake = Some(wake);
    }
    app.sync_hud();
}

/// Rune's global key router. Overlays that consume a key never reach this.
pub fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    // Overlays own the keyboard: typing a space in the palette must not start playback, and
    // Escape must still close the topmost one.
    let overlay = app.palette.open
        || app.export_open
        || app.export_state.open
        || app.captions_state.open
        || app.youtube_state.open
        || app.voiceover_state.open
        || app.settings_state.open
        || app.recorder_setup_open
        || app.cheatsheet_open
        || app.project_menu_open
        || app.project_menu_state.open
        || app.open_select.is_some();
    // A focused text field (caption/keystroke editor, rename, dialog inputs) owns
    // plain typing: Space must insert a space and "?" must type, never toggle
    // playback or open the cheatsheet. Modifier chords (hence Save/Redo) still run.
    let text_focused = tx.text_focused();
    if !overlay && !text_focused && app.preview.handle_key(event, &mut app.store) {
        tx.request_poll();
        return true;
    }
    let Some(action) = shortcuts::action_for(event) else {
        return false;
    };
    if text_focused
        && (action == Action::TogglePlay
            || (action == Action::Cheatsheet && matches!(event.key, rune::Key::Text(_))))
    {
        return false;
    }
    if overlay && !matches!(action, Action::Dismiss | Action::Palette) {
        return false;
    }
    if action == Action::Palette && overlay && !app.palette.open {
        return false;
    }
    match action {
        Action::Palette => {
            if app.palette.open {
                app.palette.close();
            } else {
                app.palette.open();
            }
            tx.request_poll();
        }
        Action::TogglePlay => app.toggle_play(),
        Action::Export => app.open_export(),
        Action::Cheatsheet => app.open_cheatsheet(),
        Action::ToggleMedia => app.toggle_media(),
        Action::ToggleInspector => app.toggle_inspector(),
        Action::ToggleTimeline => app.toggle_timeline(),
        Action::TogglePerf => {
            app.perf.open = !app.perf.open;
            app.perf.last_refresh = app.last_clock;
            if app.perf.open {
                tx.wake_after(std::time::Duration::from_secs_f64(PERF_REFRESH_SECS));
            }
        }
        Action::Save => app.save_now(),
        Action::Undo => app.undo(),
        Action::Redo => app.redo(),
        Action::Import => app.import_media(),
        Action::Captions => app.open_captions_dialog(),
        Action::Voiceover => app.open_voiceover(),
        Action::Settings => app.open_settings_dialog(),
        Action::Dismiss => {
            app.palette.close();
            app.export_open = false;
            app.export_state.open = false;
            app.captions_state.open = false;
            // Escape cancels a download only when its modal is actually up;
            // a background download (floating card, modal closed) keeps
            // running while the user presses Escape for the editor.
            if app.youtube_state.open
                && app.youtube_state.phase == dialogs::youtube::Phase::Downloading
            {
                app.cancel_youtube_download();
            }
            app.youtube_state.open = false;
            app.settings_state.open = false;
            close_recorder_setup(app);
            app.cheatsheet_open = false;
            app.project_menu_open = false;
            app.project_menu_state.close();
            app.open_select = None;
        }
    }
    true
}

/// Applies a scene by name (headless `--scene`).
fn scene(app: &mut App) {
    app.collapse.inspector = true;
}

/// The Rune application spec.
#[must_use]
pub fn spec() -> AppSpec<App> {
    AppSpec {
        fonts: fonts::FONTS,
        families: fonts::FAMILIES,
        scenes: &[("inspector-collapsed", scene)],
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("ScreenFast", (1440.0, 900.0), App::new, view)
    }
}

/// Runs the desktop app with the editor and the real floating HUD as a native overlay.
///
/// The HUD starts hidden and is shown only while a take is recording or paused. On Wayland it is
/// a `wlr-layer-shell` overlay that compositors such as Niri float above tiled windows instead of
/// tiling it; on Windows and macOS it maps to a non-activating, capture-excluded panel. Its
/// buttons reach this window through [`recorder::hud::HudBridge`].
pub fn run() {
    let (hud_tx, hud_rx) = channel();
    let bridge = Arc::new(Mutex::new(recorder::hud::HudBridge::new(hud_tx)));
    let state_bridge = Arc::clone(&bridge);
    let (countdown_tx, countdown_rx) = channel();
    let countdown_bridge = Arc::new(Mutex::new(recorder::hud::CountdownBridge::new(
        countdown_tx,
    )));
    let state_countdown_bridge = Arc::clone(&countdown_bridge);
    let mut app = rune::App::new(spec())
        .compositor(crate::preview::PreviewCompositor::new())
        .init(move || {
            let mut state = App::new();
            state.hud_bridge = Some(state_bridge);
            state.hud_messages = Some(hud_rx);
            state.countdown_bridge = Some(state_countdown_bridge);
            state.countdown_messages = Some(countdown_rx);
            state
        });
    let overlay = app.overlay(
        recorder::hud::overlay_spec(),
        recorder::hud::HudWindow::new(Arc::clone(&bridge)),
    );
    if let Ok(mut bridge) = bridge.lock() {
        bridge.overlay = Some(overlay);
    }
    let countdown_overlay = app.overlay(
        recorder::hud::countdown_overlay_spec(),
        recorder::hud::CountdownWindow::new(Arc::clone(&countdown_bridge)),
    );
    if let Ok(mut bridge) = countdown_bridge.lock() {
        bridge.overlay = Some(countdown_overlay);
    }
    app.run();
}

/// Cold-start timestamp, so the smoke test can assert the budget.
#[cfg(test)]
#[must_use]
pub fn cold_start() -> (App, f64) {
    let started = Instant::now();
    let app = App::new();
    (app, started.elapsed().as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    use rune::{Env, Runtime};

    fn runtime(width: f32, height: f32) -> Runtime<App> {
        let mut rt = Runtime::new(App::new(), view, (width, height), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    #[test]
    fn perf_overlay_refreshes_at_about_four_hertz() {
        assert!(!perf_due(false, 0.0, 10.0), "closed overlay never redraws");
        assert!(!perf_due(true, 1.0, 1.1), "too soon after the last refresh");
        assert!(!perf_due(true, 1.0, 1.24), "just under the interval");
        assert!(perf_due(true, 1.0, 1.25), "due at the interval");
        assert!(perf_due(true, 1.0, 2.0), "due after the interval");
    }

    #[test]
    fn auto_left_panel_width_caps_at_360_but_manual_drag_reaches_460() {
        let mut app = App::new();
        app.media_w_auto = true;
        app.responsive_panel_width(1920.0);
        assert_eq!(app.media_w, 360.0, "auto width never squeezes the stage");
        // Manual drag (splitter press clears auto) still allows the full range.
        app.resize_panel(shell::Panel::Media, Phase::Down, 0.0);
        app.resize_panel(shell::Panel::Media, Phase::Move, 500.0);
        assert_eq!(app.media_w, 460.0, "manual drag keeps the 460 pt ceiling");
    }

    #[test]
    fn export_refuses_an_empty_project() {
        let mut rt = runtime(1280.0, 800.0);
        rt.update(|state, _| {
            state.store = Store::new(Project::blank(ProjectId::from("empty"), "Untitled"));
            state.open_export();
        });
        assert!(!rt.state.export_open, "no export dialog without clips");
        assert!(!rt.state.export_state.open);
    }

    #[test]
    fn present_bgra_rejects_a_wrong_sized_frame() {
        let surface = NativeSurface::new();
        let error = present_bgra(&surface, 4, 4, vec![0; 10], 1)
            .expect_err("a short buffer must be rejected");
        assert!(error.contains("needs 64"), "error names the size: {error}");

        let error =
            present_bgra(&surface, 0, 4, Vec::new(), 1).expect_err("a zero width must be rejected");
        assert!(error.contains("positive"), "error is readable: {error}");
    }

    #[test]
    fn cold_start_is_under_the_budget() {
        let (_, millis) = cold_start();
        assert!(
            millis < 500.0,
            "cold start took {millis:.1} ms, budget is 500 ms"
        );
    }

    #[test]
    fn shell_regions_exist_at_1440x900() {
        let rt = runtime(1440.0, 900.0);
        for key in [
            "header",
            "media-panel",
            "options-rail",
            "left-panel",
            "stage",
            "stage/preview",
            "transport",
            "timeline",
            "timeline/ruler",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        assert!(
            rt.find("statusbar").is_none(),
            "the bottom status bar is gone"
        );
        assert!(
            rt.find("transport/play").is_some(),
            "the preview transport owns the only Play button"
        );
        assert!(
            rt.find("timeline/toolbar/play").is_none(),
            "the timeline toolbar must not repeat the transport"
        );
        let (media, _) = rt.presented("media-panel").expect("media panel");
        let media_w = media[2];
        assert!(
            (metrics::MEDIA_MIN..=metrics::MEDIA_MAX).contains(&media_w),
            "options panel sits inside its responsive range, got {media_w}"
        );
        assert!(
            media_w >= metrics::MEDIA_W - 1.0,
            "the 1440 pt window gives the panel at least its 360 pt default, got {media_w}"
        );
        let (timeline, _) = rt.presented("timeline").expect("timeline");
        assert!(timeline[3] >= metrics::TIMELINE_MIN, "timeline has height");
    }

    #[test]
    fn shell_regions_exist_at_1280x800() {
        let rt = runtime(1280.0, 800.0);
        for key in [
            "header",
            "media-panel",
            "options-rail",
            "left-panel",
            "stage",
            "timeline",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out at 1280x800");
        }
        assert!(
            rt.find("statusbar").is_none(),
            "the bottom status bar is gone at 1280x800"
        );
        let (preview, _) = rt.presented("stage/preview").expect("preview");
        let width = preview[2];
        assert!(width > 400.0, "preview keeps a usable width ({width})");
    }

    #[test]
    fn command_palette_filters_and_export_dialog_mounts() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| s.palette.open());
        rt.frame(0.05);
        assert!(
            rt.find("palette/input").is_some(),
            "palette input is mounted"
        );

        rt.update(|s, _| s.palette.query = rune::edit::TextEdit::new("export"));
        rt.frame(0.1);
        assert!(
            rt.find("palette/row/export").is_some(),
            "filter finds Export"
        );
        assert!(
            rt.find("palette/row/play").is_none(),
            "non-matching commands are filtered out"
        );

        rt.update(|s, _| {
            s.palette.close();
            s.open_export();
        });
        rt.frame(0.15);
        assert!(rt.state.export_open, "the dialog is open");
        assert!(
            rt.find("dialog/Export video").is_some(),
            "export dialog mounts"
        );
    }

    #[test]
    fn media_panel_collapses_to_a_rail() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| s.toggle_media());
        rt.frame(0.2);
        assert!(rt.find("media-panel").is_none(), "panel unmounts");
        assert!(
            rt.find("left-panel").is_none(),
            "the options panel unmounts"
        );
        assert!(
            rt.find("options-rail").is_some(),
            "the icon rail stays available"
        );
    }

    #[test]
    fn left_rail_tracks_selection_and_toggles_collapse() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.inspector_ui.selected_zoom = Some(ezdit_model::ZoomId::from("zoom-1"));
            s.focus_left_tab();
        });
        rt.frame(0.05);
        assert_eq!(rt.state.inspector_ui.left_tab, inspector::LeftTab::Effects);
        assert!(
            rt.state.inspector_ui.context.is_some(),
            "the zoom segment opens its contextual panel"
        );

        rt.update(|s, _| s.activate_left_tab(inspector::LeftTab::Effects));
        assert!(rt.state.collapse.media, "pressing the active tab collapses");
        assert!(
            rt.state.inspector_ui.context.is_none(),
            "a rail press returns to the general tab"
        );
        rt.update(|s, _| s.activate_left_tab(inspector::LeftTab::Audio));
        assert!(!rt.state.collapse.media, "a new tab reopens the panel");
        assert_eq!(rt.state.inspector_ui.left_tab, inspector::LeftTab::Audio);

        rt.update(|s, _| {
            s.inspector_ui.selected_zoom = None;
            s.store.select_clip(Some(ClipId::from("clip-mic")));
            s.focus_left_tab();
        });
        assert_eq!(
            rt.state.inspector_ui.left_tab,
            inspector::LeftTab::Audio,
            "an audio clip lands on the Audio tab"
        );
    }

    #[test]
    fn rail_has_six_project_categories_and_no_video_tab() {
        let rt = runtime(1440.0, 900.0);
        for key in ["media", "canvas", "effects", "cursor", "audio", "text"] {
            assert!(
                rt.find(&format!("options-rail/{key}")).is_some(),
                "{key} is on the rail"
            );
        }
        for gone in ["video", "zoom", "captions"] {
            assert!(
                rt.find(&format!("options-rail/{gone}")).is_none(),
                "{gone} is merged away"
            );
        }
    }

    #[test]
    fn preview_header_has_only_fill_and_center() {
        let rt = runtime(1440.0, 900.0);
        for key in ["preview/fill", "preview/center"] {
            assert!(rt.find(key).is_some(), "{key} is in the preview header");
        }
        for gone in [
            "preview/aspect/0",
            "preview/aspect/1",
            "preview/aspect/2",
            "preview/aspect/3",
            "preview/format",
            "preview/zoom/fit",
            "preview/zoom/actual",
            "preview/zoom/center",
        ] {
            assert!(
                rt.find(gone).is_none(),
                "{gone} is gone from the preview header"
            );
        }
    }

    #[test]
    fn preview_fill_and_center_edit_the_primary_clip_as_one_undo_each() {
        let mut rt = runtime(1440.0, 900.0);
        // Shrink/offset the primary clip first so Center and Fill are real edits.
        rt.update(|app, _| {
            app.store.execute(
                "Shrink screen clip",
                Box::new(|project| {
                    if let Some(clip) = project
                        .tracks
                        .iter_mut()
                        .flat_map(|track| track.clips.iter_mut())
                        .find(|clip| clip.id == ClipId::from("clip-screen"))
                    {
                        clip.transform.x = 100.0;
                        clip.transform.y = 80.0;
                        clip.transform.width = 800.0;
                        clip.transform.height = 450.0;
                        true
                    } else {
                        false
                    }
                }),
            );
        });
        rt.frame(0.02);
        let before = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("demo screen clip")
            .transform;
        tap(&mut rt, "preview/center");
        rt.frame(0.05);
        let centered = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("demo screen clip")
            .transform;
        assert_eq!(centered.width, before.width, "Center keeps the size");
        assert_eq!(centered.height, before.height, "Center keeps the size");
        assert_eq!(centered.scale, before.scale, "Center keeps the scale");
        assert_eq!(
            centered.x + centered.width / 2.0,
            1920.0 / 2.0,
            "Center puts the clip in the canvas middle"
        );
        assert!(rt.state.store.undo(), "Center is one undo entry");

        tap(&mut rt, "preview/fill");
        rt.frame(0.08);
        let filled = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("demo screen clip")
            .transform;
        assert!(filled.width >= 1920.0, "Fill covers the canvas width");
        assert!(filled.height >= 1080.0, "Fill covers the canvas height");
        assert!(rt.state.store.undo(), "Fill is one undo entry");
        let restored = rt
            .state
            .store
            .project()
            .find_clip(&ClipId::from("clip-screen"))
            .expect("demo screen clip")
            .transform;
        assert_eq!(restored.x, before.x, "undo restores the pre-Fill transform");
    }

    #[test]
    fn overlays_own_the_keyboard() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| s.palette.open());
        rt.frame(0.05);
        rt.key(KeyEvent {
            key: rune::Key::Text(" ".into()),
            mods: rune::Mods::default(),
        });
        rt.frame(0.06);
        assert!(
            !rt.state.transport.is_playing(),
            "space stays in the search field"
        );

        rt.update(|s, _| {
            s.palette.close();
            s.open_export();
        });
        rt.frame(0.1);
        rt.key(KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        });
        rt.frame(0.12);
        assert!(!rt.state.export_open, "Escape closes the dialog");
        assert!(!rt.state.export_state.open, "the dialog state closes too");
    }

    /// Taps the centre of a laid-out element.
    fn tap(rt: &mut Runtime<App>, key: &str) {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("{key} is laid out"));
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }

    #[test]
    fn export_start_enters_exporting_and_cancel_returns_to_setup() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| s.open_export());
        rt.frame(0.05);
        assert!(rt.find("export/start").is_some(), "export start is mounted");
        tap(&mut rt, "export/start");
        rt.frame(0.1);
        assert_eq!(
            rt.state.export_state.phase,
            dialogs::export::Phase::Exporting,
            "start hands off to the export worker"
        );
        assert!(rt.find("export/cancel").is_some(), "cancel is mounted");
        tap(&mut rt, "export/cancel");
        rt.frame(0.15);
        assert_eq!(
            rt.state.export_state.phase,
            dialogs::export::Phase::Setup,
            "cancel returns to setup"
        );
    }

    #[test]
    fn youtube_download_runs_in_the_floating_card_not_the_modal() {
        let mut rt = runtime(1440.0, 900.0);
        // Simulate the state right after a successful Import click in the
        // real handler: try_start succeeded, the modal was closed, and the
        // worker's first progress landed. (No subprocess is spawned here.)
        rt.update(|s, _| {
            s.youtube_state.url = rune::edit::TextEdit::new("https://youtu.be/dQw4w9WgXcQ");
            assert!(s.youtube_state.try_start().is_some());
            s.youtube_state.open = false;
            s.youtube_state
                .tick_progress(&dialogs::youtube::ProgressUpdate {
                    ratio: Some(0.3),
                    stage: dialogs::youtube::Stage::DownloadingVideo,
                    message: dialogs::youtube::Stage::DownloadingVideo.label().to_owned(),
                    speed_bps: Some(2_097_152.0),
                    eta_seconds: Some(8.0),
                    downloaded_bytes: Some(3_145_728),
                    total_bytes: Some(10_485_760),
                });
        });
        rt.frame(0.1);
        assert!(
            rt.find("dialog/Importing from YouTube").is_none(),
            "the modal is closed while downloading"
        );
        assert!(
            rt.find("youtube/floating").is_some(),
            "floating card mounts"
        );
        assert!(rt.find("youtube/floating-progress").is_some());
        assert!(rt.find("youtube/floating-cancel").is_some());
        assert!(rt.find("progress-stack").is_some());

        // Escape in the editor must not cancel the background download
        // (the modal is closed, so Dismiss only affects open dialogs).
        rt.key(KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        });
        rt.frame(0.15);
        assert_eq!(
            rt.state.youtube_state.phase,
            dialogs::youtube::Phase::Downloading,
            "background download survives Escape"
        );

        // Cancelling from the card stops the download and hides the card.
        tap(&mut rt, "youtube/floating-cancel");
        rt.frame(0.2);
        assert_eq!(rt.state.youtube_state.phase, dialogs::youtube::Phase::Setup);
        assert!(rt.find("youtube/floating").is_none());
    }

    #[test]
    fn dropping_the_shell_joins_an_in_flight_export() {
        let mut rt = runtime(1280.0, 800.0);
        rt.update(|state, _| state.open_export());
        rt.frame(0.05);
        tap(&mut rt, "export/start");
        rt.frame(0.06);
        // The export worker is still probing/initialising wgpu at this point.
        // Dropping the shell must cancel and join it: a detached worker would
        // touch libvulkan/FFmpeg while libc runs static destructors at process
        // exit, aborting the test process with SIGABRT/SIGSEGV after this body
        // already succeeded.
        drop(rt);
    }

    #[test]
    fn wired_panels_mount_media_inspector_captions_and_recorder() {
        let mut rt = runtime(1440.0, 900.0);
        // Real media bin from the demo project's assets.
        assert!(rt.find("media/header").is_some(), "media header mounts");
        assert!(
            rt.find("media/asset/asset-screen").is_some(),
            "demo assets are in the bin"
        );
        assert!(rt.find("media/filter/video").is_some(), "filters mount");

        // Inspector bound to the store: selecting the screen clip shows
        // its transform card.
        rt.update(|s, _| {
            let id = ClipId::from("clip-screen");
            s.store.select_clip(Some(id.clone()));
            s.inspector_ui
                .open_context(inspector::ContextPanel::Clip(id));
        });
        rt.frame(0.1);
        assert!(
            rt.find("section/transform").is_some(),
            "transform card mounts"
        );
        assert!(
            rt.find("transform/opacity").is_some(),
            "transform slider binds"
        );
        assert!(rt.find("transform/x").is_none(), "numeric position is gone");

        // Captions dialog mounts through the shell.
        rt.update(|s, _| s.open_captions_dialog());
        rt.frame(0.15);
        assert!(
            rt.find("dialog/Generate captions").is_some(),
            "captions dialog mounts"
        );
        rt.update(|s, _| s.captions_state.open = false);
        rt.frame(0.2);

        // Recorder setup modal mounts (catalog refresh runs off-thread).
        rt.update(|s, _| s.open_recorder_setup());
        rt.frame(0.25);
        assert!(rt.find("recorder/setup").is_some(), "recorder setup mounts");
        assert!(rt.state.recorder_setup_open);
    }

    #[test]
    fn deleting_a_media_item_is_one_undo_entry() {
        let mut rt = runtime(1440.0, 900.0);
        rt.update(|s, _| {
            s.media_library.select(Some(AssetId::from("asset-screen")));
        });
        let history = rt.state.store.history_len();
        media::MediaHost::delete_selected_media(&mut rt.state);
        rt.frame(0.05);
        assert_eq!(rt.state.store.history_len(), history + 1, "one undo entry");
        assert!(
            rt.state
                .store
                .project()
                .assets
                .as_ref()
                .is_none_or(|assets| !assets
                    .iter()
                    .any(|asset| asset.id.as_str() == "asset-screen")),
            "the project asset is gone"
        );
        assert!(
            rt.state
                .media_library
                .assets
                .iter()
                .all(|asset| asset.id.as_str() != "asset-screen"),
            "the media card is gone"
        );
        rt.state.undo();
        assert!(
            rt.state
                .store
                .project()
                .assets
                .as_ref()
                .is_some_and(|assets| assets
                    .iter()
                    .any(|asset| asset.id.as_str() == "asset-screen")),
            "undo restores the asset record"
        );
    }

    #[test]
    fn preview_png_is_not_blank() {
        let gpu = Gpu::headless();
        let (w, h) = (1440u32, 900u32);
        let mut rt = runtime(w as f32, h as f32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, w, h);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let rgba = target.read(&gpu.device);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let distinct: std::collections::HashSet<[u8; 3]> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| [p[0], p[1], p[2]])
            .collect();
        assert!(
            distinct.len() > 24,
            "the shell draws surfaces, not one fill"
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("snapshot.png");
        write_png(&path, w, h, &rgba).expect("png");
        let size = std::fs::metadata(&path).expect("png exists").len();
        assert!(size > 8192, "snapshot is a real image ({size} bytes)");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn countdown_and_hud_overlays_switch_cleanly_across_phases() {
        let mut app = App::new();
        let (hud_tx, hud_rx) = channel();
        let hud_bridge = Arc::new(Mutex::new(recorder::hud::HudBridge::new(hud_tx)));
        let (countdown_tx, countdown_rx) = channel();
        let countdown_bridge = Arc::new(Mutex::new(recorder::hud::CountdownBridge::new(
            countdown_tx.clone(),
        )));
        app.hud_bridge = Some(Arc::clone(&hud_bridge));
        app.hud_messages = Some(hud_rx);
        app.countdown_bridge = Some(Arc::clone(&countdown_bridge));
        app.countdown_messages = Some(countdown_rx);

        // Countdown phase: countdown overlay active, HUD hidden, main window has no countdown view.
        app.recorder.apply(recorder::Msg::SetPhase(
            ezdit_capture::RecorderPhase::Countdown,
        ));
        app.recorder.apply(recorder::Msg::Tick {
            elapsed: 0.0,
            countdown: 3,
        });
        assert!(app.sync_hud());
        assert!(countdown_bridge.lock().expect("lock").active);
        assert_eq!(countdown_bridge.lock().expect("lock").state.countdown, 3);
        assert!(!hud_bridge.lock().expect("lock").active);

        // Recording phase: countdown overlay hides, HUD overlay activates.
        app.recorder.apply(recorder::Msg::SetPhase(
            ezdit_capture::RecorderPhase::Recording,
        ));
        app.recorder.apply(recorder::Msg::Tick {
            elapsed: 0.1,
            countdown: 0,
        });
        assert!(app.sync_hud());
        assert!(!countdown_bridge.lock().expect("lock").active);
        assert!(hud_bridge.lock().expect("lock").active);

        // Idle/Stopped phase: both overlays hidden.
        app.recorder
            .apply(recorder::Msg::SetPhase(ezdit_capture::RecorderPhase::Idle));
        assert!(app.sync_hud());
        assert!(!countdown_bridge.lock().expect("lock").active);
        assert!(!hud_bridge.lock().expect("lock").active);

        // Cancel message from countdown overlay returns phase to Cancelled and keeps both hidden.
        app.recorder.apply(recorder::Msg::SetPhase(
            ezdit_capture::RecorderPhase::Countdown,
        ));
        app.sync_hud();
        assert!(countdown_bridge.lock().expect("lock").active);
        let _ = countdown_tx.send(recorder::hud::CountdownMsg::Cancel);
        assert!(app.sync_hud());
        assert_eq!(app.recorder.phase, ezdit_capture::RecorderPhase::Cancelled);
        assert!(!countdown_bridge.lock().expect("lock").active);
        assert!(!hud_bridge.lock().expect("lock").active);
    }

    #[test]
    fn timeline_grows_after_a_multitrack_recording_lands() {
        use ezdit_editor::timeline_math::{RULER_HEIGHT, TIMELINE_TOOLBAR_HEIGHT};

        let empty = ezdit_model::factory::create_empty_project_at("Empty", "2026-01-01T00:00:00Z");
        let mut rt = Runtime::new(
            App::with_project(empty),
            view,
            (1280.0, 900.0),
            Env::new(true, 1.0),
        );
        rt.poll = Some(poll);
        rt.frame(0.0);
        assert!(rt.state.timeline_h_auto, "fresh project auto-fits");
        let before = rt.state.timeline_h;

        // A finished recording: two video lanes (screen + webcam), three audio lanes, plus the
        // effects and text lanes the overlay/captions populate.
        let mut recorded = demo_project();
        for (index, name) in ["System audio", "SFX"].into_iter().enumerate() {
            recorded.tracks.push(Track {
                id: TrackId::from(format!("track-rec-{index}")),
                kind: TrackKind::Audio,
                name: name.to_string(),
                muted: false,
                locked: false,
                clips: vec![demo_clip(
                    &format!("clip-rec-{index}"),
                    name,
                    ClipKind::Audio,
                    27.0,
                )],
                extra: Default::default(),
            });
        }
        recorded.keystrokes = Some(vec![ezdit_editor::keys_lane::create_keystroke_block(
            ezdit_model::KeystrokeId::from("key-rec"),
            1.0,
            "Ctrl+Shift+P",
            ezdit_model::KeystrokeKind::Shortcut,
        )]);
        recorded.blurs = Some(vec![ezdit_scene::blur::create_blur_block(
            &ezdit_scene::blur::BlurBlockInit {
                id: Some("blur-rec".into()),
                ..ezdit_scene::blur::BlurBlockInit::default()
            },
        )]);

        rt.update(|app, _| app.store = Store::new(recorded));
        rt.frame(0.05);

        let after = rt.state.timeline_h;
        assert!(
            after > before + 20.0,
            "the timeline grows when the recording's lanes land: {before} -> {after}"
        );
        let content = crate::timeline::content_height(&rt.state);
        let viewport = f64::from(after) - TIMELINE_TOOLBAR_HEIGHT - RULER_HEIGHT;
        assert!(
            content <= viewport + 1.0,
            "every recorded lane fits without scrolling: content {content} > viewport {viewport}"
        );
    }
}
