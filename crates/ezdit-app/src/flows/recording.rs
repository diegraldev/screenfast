//! Record → place → auto-edit.
//!
//! One finished take becomes media-bin assets, timed clips, auto-zoom blocks, keystroke chips and
//! click/typing SFX. Everything is computed as one next document and committed once, so a whole
//! recording is a single undo entry. The same editor runs again from the inspector when the user
//! asks to regenerate auto-edit for the screen clip.
//!
//! The flow is framework-free: it consumes capture data adapted by
//! [`crate::media::recording_import`] and returns the next project. Preview, storage and the
//! shell decide when to run it and what to toast.

#![allow(dead_code)] // Wired into the shell by the recording UI integration.

use ezdit_autoedit::{
    ApplyAutoZoomOptions, AutoZoomOptions, AutoZoomSpotlight, KeystrokeGenerateOptions,
    SfxPlanOptions, apply_auto_zoom_with_options, apply_keystrokes_from_telemetry,
    apply_sfx_from_telemetry, plan_auto_zoom,
};
use ezdit_core::{AssetId, ClipId, TelemetryTrack};
use ezdit_editor::placement::{
    PlacedClip, PlacementOptions, find_clip_id_for_media, insert_media_assets,
};
use ezdit_model::{Canvas, Project, ProjectAsset, Store};

use crate::media::recording_import::RecordingImport;

/// Shown when the take has a screen clip but the planner found no clicks.
pub const NO_CLICKS_NOTICE: &str = "No clicks detected — no auto-zoom added";

/// What to generate for a take or a clip.
#[derive(Clone, Debug)]
pub struct AutoEditOptions {
    /// Generate auto-zoom blocks from clicks.
    pub auto_zoom: bool,
    /// Auto-zoom planner tuning.
    pub zoom: AutoZoomOptions,
    /// Generate keystroke chips from typing telemetry.
    pub keystrokes: bool,
    /// Keystroke generator tuning.
    pub keystroke: KeystrokeGenerateOptions,
    /// Generate click and typing SFX clips.
    pub sfx: bool,
    /// SFX planner tuning.
    pub sfx_options: SfxPlanOptions,
}

impl Default for AutoEditOptions {
    fn default() -> Self {
        Self {
            auto_zoom: true,
            zoom: AutoZoomOptions::default(),
            keystrokes: true,
            keystroke: KeystrokeGenerateOptions::default(),
            sfx: true,
            sfx_options: SfxPlanOptions::default(),
        }
    }
}

/// Where and how a take lands on the timeline.
#[derive(Clone, Debug)]
pub struct RecordingFlowOptions {
    /// Timeline second where the take starts; negative values clamp to 0.
    pub at: f64,
    /// Project canvas, used for default clip transforms.
    pub canvas: Canvas,
    /// Generated layers.
    pub auto_edit: AutoEditOptions,
}

impl Default for RecordingFlowOptions {
    fn default() -> Self {
        Self {
            at: 0.0,
            canvas: Canvas::default(),
            auto_edit: AutoEditOptions::default(),
        }
    }
}

/// The next document plus what the flow produced, for toasts and selection.
#[derive(Clone, Debug)]
pub struct RecordingFlowResult {
    /// The document after the take landed.
    pub project: Project,
    /// Clips created by placement, in source order (screen first).
    pub clips: Vec<PlacedClip>,
    /// Project assets registered for the take.
    pub asset_ids: Vec<AssetId>,
    /// The screen clip that received auto-edit, when the screen source was readable.
    pub screen_clip_id: Option<ClipId>,
    /// Auto-zoom blocks added.
    pub auto_zoom_added: usize,
    /// Keystroke chips added.
    pub keystrokes_added: usize,
    /// Click SFX clips added.
    pub sfx_clicks: usize,
    /// Typing SFX beds added.
    pub sfx_bursts: usize,
    /// Import problems that kept part of the take off the timeline.
    pub warning: Option<String>,
    /// Informational status such as [`NO_CLICKS_NOTICE`].
    pub notice: Option<String>,
}

/// The result of regenerating auto-edit for one clip.
#[derive(Clone, Debug)]
pub struct AutoEditResult {
    /// The document with generated layers replaced.
    pub project: Project,
    /// Auto-zoom blocks added.
    pub auto_zoom_added: usize,
    /// Keystroke chips added.
    pub keystrokes_added: usize,
    /// Click SFX clips added.
    pub sfx_clicks: usize,
    /// Typing SFX beds added.
    pub sfx_bursts: usize,
    /// Informational status such as [`NO_CLICKS_NOTICE`].
    pub notice: Option<String>,
    /// An actionable problem, for example a locked SFX track.
    pub warning: Option<String>,
}

/// Places a finished take and generates every auto-edit layer.
///
/// Sources that could not be read are reported through [`RecordingFlowResult::warning`]; the rest
/// of the take still lands. The returned project is unchanged when nothing could be placed.
#[must_use]
pub fn record_take(
    project: &Project,
    take: &RecordingImport,
    options: &RecordingFlowOptions,
) -> RecordingFlowResult {
    let project_assets: Vec<ProjectAsset> = take
        .ready
        .iter()
        .map(|asset| asset.to_project_asset())
        .collect();
    let placements: Vec<_> = take
        .ready
        .iter()
        .map(|asset| asset.to_placement_asset())
        .collect();
    let asset_ids: Vec<AssetId> = take.ready.iter().map(|asset| asset.asset_id()).collect();

    let with_assets = upsert_assets(project, &project_assets);
    let placed = insert_media_assets(
        &with_assets,
        &placements,
        &PlacementOptions {
            at: options.at,
            canvas: options.canvas,
            track_id: None,
        },
    );
    let screen_clip_id = take
        .screen()
        .and_then(|screen| find_clip_id_for_media(&placed.project, &screen.asset_id()));

    let duration = take.duration.max(0.0);
    let applied = screen_clip_id.as_ref().map_or_else(
        || AutoEditResult {
            project: placed.project.clone(),
            auto_zoom_added: 0,
            keystrokes_added: 0,
            sfx_clicks: 0,
            sfx_bursts: 0,
            notice: None,
            warning: None,
        },
        |clip_id| {
            apply_auto_edit_inner(
                &placed.project,
                clip_id,
                &take.telemetry,
                &options.auto_edit,
                false,
                duration,
            )
        },
    );

    RecordingFlowResult {
        project: applied.project,
        clips: placed.clips,
        asset_ids,
        screen_clip_id,
        auto_zoom_added: applied.auto_zoom_added,
        keystrokes_added: applied.keystrokes_added,
        sfx_clicks: applied.sfx_clicks,
        sfx_bursts: applied.sfx_bursts,
        warning: combine_warnings(take.warning(), applied.warning),
        notice: applied.notice,
    }
}

/// Regenerates auto-edit for one screen clip, replacing previously generated blocks and SFX.
///
/// This is the inspector's "Regenerate" action: manual zoom blocks and manual SFX stay, only the
/// layers generated for `clip_id` are replaced.
#[must_use]
pub fn regenerate_auto_edit(
    project: &Project,
    clip_id: &ClipId,
    telemetry: &TelemetryTrack,
    options: &AutoEditOptions,
) -> AutoEditResult {
    let duration = project.find_clip(clip_id).map_or(0.0, |clip| clip.duration);
    apply_auto_edit_inner(project, clip_id, telemetry, options, true, duration)
}

/// Runs [`record_take`] and commits the whole take as one undo entry.
///
/// Selects the screen clip, or the first placed clip when the screen source is missing. Returns
/// the computed result even when the document was already up to date.
pub fn commit_recording(
    store: &mut Store,
    take: &RecordingImport,
    options: &RecordingFlowOptions,
) -> RecordingFlowResult {
    let result = record_take(store.project(), take, options);
    if result.project != *store.project() {
        let next = result.project.clone();
        store.execute(
            "Record take",
            Box::new(move |project| {
                if *project == next {
                    return false;
                }
                *project = next;
                true
            }),
        );
    }
    let selected = result
        .screen_clip_id
        .clone()
        .or_else(|| result.clips.first().map(|clip| clip.clip_id.clone()));
    store.select_clip(selected);
    result
}

/// Runs [`regenerate_auto_edit`] and commits it as one undo entry.
pub fn commit_regenerated_auto_edit(
    store: &mut Store,
    clip_id: &ClipId,
    telemetry: &TelemetryTrack,
    options: &AutoEditOptions,
) -> AutoEditResult {
    let result = regenerate_auto_edit(store.project(), clip_id, telemetry, options);
    if result.project != *store.project() {
        let next = result.project.clone();
        store.execute(
            "Regenerate auto-edit",
            Box::new(move |project| {
                if *project == next {
                    return false;
                }
                *project = next;
                true
            }),
        );
    }
    result
}

fn apply_auto_edit_inner(
    project: &Project,
    clip_id: &ClipId,
    telemetry: &TelemetryTrack,
    options: &AutoEditOptions,
    replace_existing: bool,
    duration: f64,
) -> AutoEditResult {
    let mut working = project.clone();
    let mut auto_zoom_added = 0;
    let mut keystrokes_added = 0;
    let mut sfx_clicks = 0;
    let mut sfx_bursts = 0;
    let mut notice = None;
    let mut warning = None;

    if options.auto_zoom {
        let zoom_options = zoom_options_for(&options.zoom, duration);
        let plan = plan_auto_zoom(telemetry, &zoom_options);
        match apply_auto_zoom_with_options(
            &working,
            clip_id,
            &plan,
            &ApplyAutoZoomOptions {
                spotlight: AutoZoomSpotlight::Off,
                replace_existing,
                ..ApplyAutoZoomOptions::default()
            },
        ) {
            Ok(applied) => {
                working = applied.project;
                auto_zoom_added = applied.added;
                if plan.segments.is_empty() {
                    notice = Some(NO_CLICKS_NOTICE.to_owned());
                }
            }
            Err(error) => warning = Some(error.to_string()),
        }
    }

    if options.keystrokes {
        let mut keystroke_options = options.keystroke;
        keystroke_options.replace_existing = replace_existing;
        let applied = apply_keystrokes_from_telemetry(
            &working,
            clip_id.as_str(),
            telemetry,
            &keystroke_options,
        );
        working = applied.project;
        keystrokes_added = applied.added;
    }

    if options.sfx {
        let applied = apply_sfx_from_telemetry(
            &working,
            clip_id.as_str(),
            telemetry,
            &options.sfx_options,
            replace_existing,
        );
        working = applied.project;
        sfx_clicks = applied.clicks;
        sfx_bursts = applied.bursts;
        if !applied.ok {
            warning = Some(
                "The SFX track is locked; unlock it to add click and typing sounds.".to_owned(),
            );
        }
    }

    AutoEditResult {
        project: working,
        auto_zoom_added,
        keystrokes_added,
        sfx_clicks,
        sfx_bursts,
        notice,
        warning,
    }
}

fn zoom_options_for(base: &AutoZoomOptions, duration: f64) -> AutoZoomOptions {
    let mut options = base.clone();
    if options.end_time.is_none() && duration.is_finite() && duration > 0.0 {
        options.end_time = Some(duration);
    }
    options
}

fn combine_warnings(import: Option<String>, generated: Option<String>) -> Option<String> {
    match (import, generated) {
        (Some(import), Some(generated)) => Some(format!("{import} {generated}")),
        (Some(import), None) => Some(import),
        (None, generated) => generated,
    }
}

fn upsert_assets(project: &Project, assets: &[ProjectAsset]) -> Project {
    if assets.is_empty() {
        return project.clone();
    }
    let mut working = project.clone();
    let list = working.assets.get_or_insert_with(Vec::new);
    for asset in assets {
        if let Some(existing) = list.iter_mut().find(|entry| entry.id == asset.id) {
            *existing = asset.clone();
        } else {
            list.push(asset.clone());
        }
    }
    working
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_capture::{AssetKind, RecordedAsset, RecordingResult};
    use ezdit_core::{
        KeyModifiers, MouseButton, ProjectId, TelemetryEvent, TelemetrySource, TelemetryTrack,
    };
    use ezdit_model::{ClipKind, Project};

    fn recorded(id: &str, kind: AssetKind, width: u32, height: u32) -> RecordedAsset {
        RecordedAsset {
            start_offset: 0.0,
            id: id.to_owned(),
            kind,
            mime_type: if kind == AssetKind::Mic || kind == AssetKind::SystemAudio {
                "audio/wav".to_owned()
            } else {
                "video/mp4".to_owned()
            },
            file_name: format!("{id}.mp4"),
            bytes: 2048,
            duration: 6.0,
            width: (width > 0).then_some(width),
            height: (height > 0).then_some(height),
        }
    }

    fn telemetry() -> TelemetryTrack {
        TelemetryTrack {
            version: 1,
            source: TelemetrySource::Companion,
            width: 1920,
            height: 1080,
            events: vec![
                TelemetryEvent::Move {
                    t: 1.0,
                    x: 0.5,
                    y: 0.5,
                },
                TelemetryEvent::Down {
                    t: 2.0,
                    x: 0.4,
                    y: 0.5,
                    button: MouseButton::Left,
                },
                TelemetryEvent::Up {
                    t: 2.08,
                    x: 0.4,
                    y: 0.5,
                    button: MouseButton::Left,
                },
                TelemetryEvent::Key {
                    t: 3.0,
                    key: "a".to_owned(),
                    code: "KeyA".to_owned(),
                    modifiers: KeyModifiers::default(),
                    down: true,
                },
                TelemetryEvent::Key {
                    t: 3.1,
                    key: "b".to_owned(),
                    code: "KeyB".to_owned(),
                    modifiers: KeyModifiers::default(),
                    down: true,
                },
                // A real chord survives the smart hotkey filter (the bare
                // "ab" typing above must not become chips).
                TelemetryEvent::Key {
                    t: 5.0,
                    key: "s".to_owned(),
                    code: "KeyS".to_owned(),
                    modifiers: KeyModifiers {
                        ctrl: true,
                        ..KeyModifiers::default()
                    },
                    down: true,
                },
            ],
            hud_rects: None,
        }
    }

    fn take() -> RecordingImport {
        let result = RecordingResult {
            id: "take-1".to_owned(),
            started_at: 0,
            duration: 6.0,
            surface: ezdit_capture::CaptureSurface::Monitor,
            panel_mode: ezdit_capture::PanelMode::None,
            screen: recorded("screen-1", AssetKind::Screen, 1920, 1080),
            webcam: Some(recorded("cam-1", AssetKind::Webcam, 1280, 720)),
            mic: Some(recorded("mic-1", AssetKind::Mic, 0, 0)),
            system_audio: Some(recorded("sys-1", AssetKind::SystemAudio, 0, 0)),
            telemetry: telemetry(),
            telemetry_file: None,
            pip_rects: Vec::new(),
            warnings: Vec::new(),
        };
        crate::media::recording_import::import_recording(&result, |asset| {
            crate::media::recording_import::TakeFile::Ready {
                path: std::path::PathBuf::from(format!("/tmp/{}.mp4", asset.id)),
                fingerprint: format!("fp-{}", asset.id),
            }
        })
    }

    fn blank() -> Project {
        Project::blank(ProjectId::from("project"), "Untitled")
    }

    #[test]
    fn a_take_lands_as_assets_clips_and_one_undo_entry() {
        let mut store = Store::new(blank());
        let result = commit_recording(&mut store, &take(), &RecordingFlowOptions::default());

        assert_eq!(result.asset_ids.len(), 4);
        assert_eq!(result.clips.len(), 4);
        assert_eq!(
            store.project().assets.as_deref().unwrap_or_default().len(),
            4
        );
        assert!(result.auto_zoom_added > 0);
        assert!(result.keystrokes_added > 0);
        assert!(result.sfx_clicks > 0);
        assert!(result.sfx_bursts > 0);
        assert_eq!(store.history_len(), 1);
        assert_eq!(store.selected_clip(), result.screen_clip_id.as_ref());

        let screen_clip = store
            .project()
            .find_clip(result.screen_clip_id.as_ref().expect("screen clip"))
            .expect("screen clip exists");
        assert_eq!(screen_clip.kind, ClipKind::Screen);

        assert!(store.undo());
        assert!(
            store
                .project()
                .assets
                .as_deref()
                .unwrap_or_default()
                .is_empty()
        );
        assert!(store.project().tracks.is_empty());
    }

    #[test]
    fn no_clicks_reports_the_no_clicks_notice() {
        let mut empty = telemetry();
        empty.events.clear();
        let mut take = take();
        take.telemetry = empty;

        let result = record_take(&blank(), &take, &RecordingFlowOptions::default());
        assert_eq!(result.auto_zoom_added, 0);
        assert_eq!(result.notice.as_deref(), Some(NO_CLICKS_NOTICE));
        assert_eq!(result.keystrokes_added, 0);
        assert_eq!(result.sfx_clicks, 0);
    }

    #[test]
    fn a_missing_source_warns_and_the_rest_lands() {
        let result = RecordingResult {
            id: "take-2".to_owned(),
            started_at: 0,
            duration: 6.0,
            surface: ezdit_capture::CaptureSurface::Monitor,
            panel_mode: ezdit_capture::PanelMode::None,
            screen: recorded("screen-2", AssetKind::Screen, 1920, 1080),
            webcam: None,
            mic: Some(recorded("mic-2", AssetKind::Mic, 0, 0)),
            system_audio: None,
            telemetry: telemetry(),
            telemetry_file: None,
            pip_rects: Vec::new(),
            warnings: Vec::new(),
        };
        let take = crate::media::recording_import::import_recording(&result, |asset| {
            if asset.kind == AssetKind::Mic {
                crate::media::recording_import::TakeFile::Missing
            } else {
                crate::media::recording_import::TakeFile::Ready {
                    path: std::path::PathBuf::from(format!("/tmp/{}", asset.id)),
                    fingerprint: "fp".to_owned(),
                }
            }
        });
        let flow = record_take(&blank(), &take, &RecordingFlowOptions::default());
        let warning = flow.warning.expect("warning");
        assert!(warning.contains("microphone recording file was missing"));
        assert!(warning.contains("The rest of the take is on the timeline."));
        assert_eq!(flow.asset_ids.len(), 1);
    }

    #[test]
    fn regenerating_replaces_generated_layers_without_doubling_them() {
        let first = record_take(&blank(), &take(), &RecordingFlowOptions::default());
        let clip_id = first.screen_clip_id.clone().expect("screen clip");

        let regenerated = regenerate_auto_edit(
            &first.project,
            &clip_id,
            &telemetry(),
            &AutoEditOptions::default(),
        );
        assert_eq!(
            regenerated
                .project
                .zooms
                .as_deref()
                .unwrap_or_default()
                .len(),
            first.auto_zoom_added
        );
        assert_eq!(
            regenerated
                .project
                .keystrokes
                .as_deref()
                .unwrap_or_default()
                .len(),
            first.keystrokes_added
        );

        let twice = regenerate_auto_edit(
            &regenerated.project,
            &clip_id,
            &telemetry(),
            &AutoEditOptions::default(),
        );
        assert_eq!(twice.auto_zoom_added, regenerated.auto_zoom_added);
        assert_eq!(twice.keystrokes_added, regenerated.keystrokes_added);
        assert_eq!(twice.project, regenerated.project);
    }

    #[test]
    fn auto_edit_layers_can_be_disabled() {
        let options = RecordingFlowOptions {
            auto_edit: AutoEditOptions {
                auto_zoom: false,
                keystrokes: false,
                sfx: false,
                ..AutoEditOptions::default()
            },
            ..RecordingFlowOptions::default()
        };
        let result = record_take(&blank(), &take(), &options);
        assert_eq!(result.auto_zoom_added, 0);
        assert_eq!(result.keystrokes_added, 0);
        assert_eq!(result.sfx_clicks + result.sfx_bursts, 0);
        assert!(result.notice.is_none());
        assert_eq!(result.clips.len(), 4);
    }
}
