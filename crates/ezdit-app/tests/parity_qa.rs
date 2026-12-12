//! Headless parity tests: every feature in `docs/PRODUCT.md`, exercised through the same public
//! APIs the desktop shell calls.
//!
//! The tests are deliberately integration-level. They do not re-test an engine's internals; they
//! check that a PRODUCT.md promise is true after the shell, flows and engines are composed:
//! recording lands editable sources, auto-edit reacts to clicks, backgrounds/mattes/captions reach
//! the scene, timeline edits stay one undo entry, exports plan the promised format, and projects
//! round-trip through a bundle. Failures here are feature gaps, not unit-test gaps.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use ezdit_app::flows;
use ezdit_app::media::recording_import::{TakeFile, import_recording};
use ezdit_app::preview::gesture::{Gesture, GestureContext};
use ezdit_app::projects::library::{DemoLibrary, ProjectProvider};
use ezdit_app::projects::menu::{self, ProjectAction, ProjectOutcome};
use ezdit_app::recorder::hud;
use ezdit_app::recorder::state::{
    HudMode, Msg, Platform, Recorder, RecorderPreferences, SourceChoice, SurfaceItem,
};
use ezdit_autoedit::{
    ClickEffectOptions, CursorBlurOptions, CursorOptions, CursorOverlay, CursorOverlayOptions,
    ReframeOptions, build_click_effects, build_cursor_path, cursor_appearance_size, plan_auto_zoom,
    plan_reframe,
};
use ezdit_capture::{AssetKind, CaptureSurface, PanelMode, RecordedAsset, RecordingResult};
use ezdit_core::{
    ClipId, CursorShape, MouseButton, Point, Size, TelemetryEvent, TelemetrySource, TelemetryTrack,
    Viewport,
};
use ezdit_editor::preview_gestures::{Camera, ResizeHandle};
use ezdit_export::{
    ExportAspect, ExportFormat, ExportQuality, ExportSettings, ReframeChoice, export_filename,
    plan_export,
};
use ezdit_model::{
    Background, BackgroundType, Caption, CaptionWord, Clip, ClipEffects, ClipFades, ClipKeyframes,
    ClipKind, ClipPatch, Extra, GradientPreset, MaskShape, MediaKind, Project, ProjectId, Store,
    Track, TrackId, TrackKind, Transform, ZoomFocus, ZoomSegment,
};
use ezdit_scene::{
    BuildSceneOptions, build_scene, crossfade_duration, find_scene_layer, mask_kind_index,
};
use ezdit_storage::{Bundle, ProjectBundle};
use rune::{Env, Runtime};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn clip(id: &str, kind: ClipKind, start: f64, duration: f64) -> Clip {
    Clip {
        id: ClipId::from(id),
        name: id.to_owned(),
        kind,
        start,
        duration,
        source_in: 0.0,
        media_id: Some(ezdit_core::AssetId::from(format!("asset-{id}"))),
        transform: Transform::default(),
        keyframes: ClipKeyframes::default(),
        volume: 1.0,
        fade_in: 0.0,
        fade_out: 0.0,
        video_fade_in: 0.0,
        video_fade_out: 0.0,
        crossfade: None,
        muted: false,
        effects: ClipEffects::default(),
        shadow: None,
        crop: None,
        mask: None,
        frame: None,
        extra: Extra::new(),
    }
}

fn track(id: &str, kind: TrackKind, clips: Vec<Clip>) -> Track {
    Track {
        id: TrackId::from(id),
        kind,
        name: id.to_owned(),
        muted: false,
        locked: false,
        clips,
        extra: Extra::new(),
    }
}

fn project_with(tracks: Vec<Track>) -> Arc<Project> {
    let mut project = Project::blank(ProjectId::from("qa"), "QA");
    project.tracks = tracks;
    Arc::new(project)
}

fn telemetry(events: Vec<TelemetryEvent>) -> TelemetryTrack {
    let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
    track.events = events;
    track
}

fn click_track() -> TelemetryTrack {
    telemetry(vec![
        TelemetryEvent::Move {
            t: 0.5,
            x: 0.20,
            y: 0.20,
        },
        TelemetryEvent::Down {
            t: 1.0,
            x: 0.30,
            y: 0.32,
            button: MouseButton::Left,
        },
        TelemetryEvent::Up {
            t: 1.04,
            x: 0.30,
            y: 0.32,
            button: MouseButton::Left,
        },
        TelemetryEvent::Down {
            t: 1.4,
            x: 0.32,
            y: 0.33,
            button: MouseButton::Left,
        },
        TelemetryEvent::Up {
            t: 1.44,
            x: 0.32,
            y: 0.33,
            button: MouseButton::Left,
        },
        TelemetryEvent::Key {
            t: 2.0,
            key: "s".to_owned(),
            code: "KeyS".to_owned(),
            modifiers: ezdit_core::KeyModifiers {
                ctrl: true,
                ..ezdit_core::KeyModifiers::default()
            },
            down: true,
        },
        TelemetryEvent::Key {
            t: 2.06,
            key: "s".to_owned(),
            code: "KeyS".to_owned(),
            modifiers: ezdit_core::KeyModifiers {
                ctrl: true,
                ..ezdit_core::KeyModifiers::default()
            },
            down: false,
        },
        TelemetryEvent::Move {
            t: 4.0,
            x: 0.72,
            y: 0.68,
        },
        TelemetryEvent::Down {
            t: 5.0,
            x: 0.74,
            y: 0.70,
            button: MouseButton::Left,
        },
        TelemetryEvent::Up {
            t: 5.04,
            x: 0.74,
            y: 0.70,
            button: MouseButton::Left,
        },
    ])
}

fn recorded(kind: AssetKind, id: &str) -> RecordedAsset {
    RecordedAsset {
        start_offset: 0.0,
        id: id.to_owned(),
        kind,
        mime_type: "video/mp4".to_owned(),
        file_name: format!("{id}.mp4"),
        bytes: 1_024,
        duration: 6.0,
        width: matches!(kind, AssetKind::Screen | AssetKind::Webcam).then_some(1920),
        height: matches!(kind, AssetKind::Screen | AssetKind::Webcam).then_some(1080),
        has_audio: false,
    }
}

fn take() -> RecordingResult {
    let screen = recorded(AssetKind::Screen, "take-screen");
    RecordingResult {
        id: "take".to_owned(),
        started_at: 0,
        duration: 6.0,
        surface: CaptureSurface::Monitor,
        panel_mode: PanelMode::Overlay,
        screen,
        webcam: Some(recorded(AssetKind::Webcam, "take-webcam")),
        mic: Some(recorded(AssetKind::Mic, "take-mic")),
        system_audio: Some(recorded(AssetKind::SystemAudio, "take-system")),
        telemetry: click_track(),
        telemetry_file: None,
        pip_rects: Vec::new(),
        warnings: Vec::new(),
    }
}

fn imported_take() -> ezdit_app::media::RecordingImport {
    let result = take();
    import_recording(&result, |asset| TakeFile::Ready {
        path: std::path::PathBuf::from(format!("/recordings/{}.mp4", asset.id)),
        fingerprint: format!("sha256-{}", asset.id),
    })
}

// ---------------------------------------------------------------------------
// Recording
// ---------------------------------------------------------------------------

#[test]
fn recording_sources_land_as_independently_editable_clips() {
    let take = imported_take();
    assert_eq!(take.ready.len(), 4, "screen, webcam, mic and system audio");

    let project = Arc::new(ezdit_model::create_empty_project("Record"));
    let mut store = Store::new((*project).clone());
    let result = flows::recording::commit_recording(
        &mut store,
        &take,
        &flows::recording::RecordingFlowOptions::default(),
    );

    assert!(result.screen_clip_id.is_some(), "screen clip is identified");
    assert_eq!(result.clips.len(), 4, "each source got its own clip");
    assert_eq!(result.auto_zoom_added, 2, "two click clusters became zooms");
    assert!(
        result.keystrokes_added > 0,
        "typing telemetry produced key chips"
    );
    assert_eq!(store.history_len(), 1, "a whole take is one undo entry");

    let project = store.project();
    let clips: Vec<_> = project.clips().collect();
    assert!(
        clips.len() >= 4,
        "four sources plus any generated SFX clips"
    );
    assert_eq!(
        clips
            .iter()
            .filter(|clip| clip.kind == ClipKind::Screen)
            .count(),
        1
    );
    assert_eq!(
        clips
            .iter()
            .filter(|clip| clip.kind == ClipKind::Webcam)
            .count(),
        1
    );
    assert_eq!(
        clips
            .iter()
            .filter(|clip| {
                clip.kind == ClipKind::Audio
                    && clip
                        .media_id
                        .as_ref()
                        .is_some_and(|id| id.as_str().starts_with("take-"))
            })
            .count(),
        2,
        "mic and system audio stay separate"
    );
    let screen = clips
        .iter()
        .find(|clip| clip.kind == ClipKind::Screen)
        .unwrap();
    assert!(screen.effects.cursor, "the captured cursor is replaced");
    assert_eq!(
        screen.media_id.as_ref().map(|id| id.as_str()),
        Some("take-screen")
    );

    assert!(store.undo());
    assert_eq!(store.project().clips().count(), 0, "undo removes the take");
}

#[test]
fn a_missing_source_warns_without_losing_the_rest_of_the_take() {
    let result = take();
    let take = import_recording(&result, |asset| {
        if asset.kind == AssetKind::Webcam {
            TakeFile::Failed
        } else {
            TakeFile::Ready {
                path: std::path::PathBuf::from("ok.mp4"),
                fingerprint: "fp".to_owned(),
            }
        }
    });

    let warning = take.warning().expect("a readable warning");
    assert!(warning.contains("camera"), "warning names the source");
    assert!(
        warning.contains("rest of the take"),
        "warning is actionable"
    );

    let project = ezdit_model::create_empty_project("Partial");
    let result = flows::recording::record_take(
        &project,
        &take,
        &flows::recording::RecordingFlowOptions::default(),
    );
    assert_eq!(result.clips.len(), 3, "screen and both audio sources land");
    assert!(result.warning.is_some());
}

#[test]
fn hud_placement_follows_the_platform_limits() {
    for (platform, mode, excluded) in [
        (Platform::Windows, HudMode::Floating, true),
        (Platform::MacOs, HudMode::Floating, true),
        (Platform::LinuxX11, HudMode::CollapsedDot, false),
        (Platform::LinuxWayland, HudMode::CollapsedDot, false),
    ] {
        assert_eq!(ezdit_app::recorder::state::hud_mode(platform, true), mode);
        assert_eq!(platform.excludes_hud_from_capture(), excluded);
        assert!(
            !ezdit_app::recorder::state::hud_mode(platform, true)
                .explanation()
                .is_empty(),
            "the UI explains the HUD limitation"
        );
    }

    let (x, y) = hud::position(((0.0, 0.0), (1920.0, 1080.0)), (180, 48), 16.0);
    assert_eq!((x, y), (1920 - 180 - 16, 1080 - 48 - 16));
}

#[test]
fn recorder_settings_build_a_complete_capture_request() {
    let mut recorder = Recorder::new(RecorderPreferences::default(), Platform::LinuxWayland);
    assert_eq!(recorder.hud_mode, HudMode::CollapsedDot);
    assert!(
        recorder.can_start(),
        "screen capture is automatic; no surface pick is required first"
    );

    recorder.surfaces.push(SurfaceItem {
        id: "screen-1".to_owned(),
        title: "Display 1".to_owned(),
        app: String::new(),
        width: 1920,
        height: 1080,
        kind: CaptureSurface::Monitor,
    });
    recorder.apply(Msg::SelectSurface("screen-1".to_owned()));
    recorder.preferences.camera = SourceChoice::Default;
    recorder.preferences.microphone = SourceChoice::Default;
    assert!(recorder.can_start());
    assert_eq!(recorder.selected_surface.as_deref(), Some("screen-1"));

    let options = recorder.recording_options();
    assert!(options.webcam && options.mic && options.system_audio);
    assert_eq!(options.surface_id.as_deref(), Some("screen-1"));
    assert!(options.telemetry, "input telemetry is on for auto-edit");
}

// ---------------------------------------------------------------------------
// Auto-zoom and cursor
// ---------------------------------------------------------------------------

#[test]
fn clicks_generate_editable_zooms_but_pointer_moves_do_not() {
    let options = ezdit_autoedit::AutoZoomOptions {
        end_time: Some(6.0),
        ..ezdit_autoedit::AutoZoomOptions::default()
    };
    let plan = plan_auto_zoom(&click_track(), &options);
    assert_eq!(plan.segments.len(), 2, "one shot per click cluster");
    assert!(
        !plan.keyframes.is_empty(),
        "preview and export share a camera"
    );
    for segment in &plan.segments {
        assert!(segment.start < segment.end, "a zoom holds for a moment");
        assert!(segment.scale > 1.0, "clicks zoom in");
        assert!(segment.start >= 0.0 && segment.end <= 6.0);
    }
    assert!(plan.keyframes.iter().any(|frame| frame.scale > 1.0));

    let moves_only = telemetry(vec![
        TelemetryEvent::Move {
            t: 0.2,
            x: 0.2,
            y: 0.2,
        },
        TelemetryEvent::Move {
            t: 0.8,
            x: 0.8,
            y: 0.8,
        },
    ]);
    assert!(
        plan_auto_zoom(&moves_only, &options).segments.is_empty(),
        "cursor motion alone never zooms"
    );
}

#[test]
fn zooms_can_be_edited_and_deleted_like_any_other_document_data() {
    let mut project = ezdit_model::create_demo_project();
    project.zooms = None;
    let mut store = Store::new(project);
    let zooms = vec![ZoomSegment {
        id: ezdit_core::ZoomId::from("zoom-1"),
        start: 1.0,
        end: 3.0,
        scale: 1.5,
        focus: ZoomFocus::default(),
        spotlight: None,
        ease: None,
        effect: None,
        ramp_in: None,
        ramp_out: None,
        clicks: Some(2),
        focus_width: None,
        focus_height: None,
        extra: Extra::new(),
    }];
    assert!(store.execute(
        "Add zoom",
        Box::new(move |project| {
            project.zooms = Some(zooms);
            true
        })
    ));
    assert_eq!(store.project().zooms.as_deref().unwrap().len(), 1);
    assert!(store.undo());
    assert!(store.project().zooms.is_none());
}

#[test]
fn cursor_style_size_and_motion_blur_are_configurable() {
    let track = click_track();
    let options = CursorOverlayOptions {
        style: ezdit_model::CursorStyle::Soft,
        size: 1.6,
        ripple: 0.8,
        ..CursorOverlayOptions::default()
    };
    let mut overlay = CursorOverlay::new(&track, &options);
    let sample = overlay.sample(1.02);
    assert!(sample.visible, "the cursor is drawn over the action");
    assert_eq!(sample.style, ezdit_model::CursorStyle::Soft);
    assert!(sample.ripple_active, "a click draws its pulse");

    let large = cursor_appearance_size(CursorShape::Arrow, 1.6);
    let small = cursor_appearance_size(CursorShape::Arrow, 0.8);
    assert!(large > small, "size multiplier scales the sprite");

    let path = build_cursor_path(&track, &CursorOptions::default());
    let blurred = ezdit_autoedit::cursor_motion_blur(
        &path,
        1.0,
        &CursorBlurOptions {
            threshold: 0.01,
            ..CursorBlurOptions::default()
        },
    );
    assert!(blurred.active, "fast motion gets directional blur");
    assert!(!sample.blur_length.is_nan());
}

#[test]
fn click_effects_are_built_from_real_press_and_release_pairs() {
    let effects = build_click_effects(&click_track(), &ClickEffectOptions::default());
    assert_eq!(effects.len(), 3, "every click has one effect");
    assert_eq!(effects[0].x, 0.30);
    assert_eq!(effects[2].y, 0.70);
}

// ---------------------------------------------------------------------------
// Canvas, backgrounds, webcam and matte
// ---------------------------------------------------------------------------

#[test]
fn every_supported_background_type_reaches_the_compositor() {
    let project = ezdit_model::create_demo_project();
    let mut builder = ezdit_scene::SceneBuilder::new(project.canvas.width, project.canvas.height);
    let options = BuildSceneOptions::default();

    for (kind, preset, asset) in [
        (BackgroundType::Gradient, Some(GradientPreset::Aurora), None),
        (BackgroundType::Color, None, None),
        (BackgroundType::Image, None, Some("bg-image")),
        (BackgroundType::Video, None, Some("bg-video")),
    ] {
        let mut next = project.clone();
        next.background = Background {
            kind,
            preset,
            asset_id: asset.map(ezdit_core::AssetId::from),
            duration: (kind == BackgroundType::Video).then_some(2.0),
            padding: Some(0.05),
            ..Background::default()
        };
        let scene = builder.build(&next, 3.0, &options);
        assert_eq!(scene.background.kind, kind);
        if kind == BackgroundType::Gradient {
            assert!(scene.background.preset >= 0, "preset is resolved");
        }
        if kind == BackgroundType::Image || kind == BackgroundType::Video {
            assert!(scene.background.asset_id.is_some());
        }
        if kind == BackgroundType::Video {
            assert!((scene.background.source_time - 1.0).abs() < 1e-9);
        }
    }
}

#[test]
fn the_webcam_is_a_separate_masked_layer_with_a_shadow() {
    let project = ezdit_model::create_demo_project();
    let scene = build_scene(&project, 1.0, &BuildSceneOptions::default());
    assert_eq!(scene.active_layers().len(), 2, "screen + webcam");

    let webcam = find_scene_layer(&scene, &ClipId::from("clip-webcam")).expect("webcam layer");
    let screen = find_scene_layer(&scene, &ClipId::from("clip-screen")).expect("screen layer");
    assert_eq!(webcam.mask_kind, mask_kind_index(MaskShape::Circle));
    assert!(webcam.shadow_opacity > 0.0);
    assert!(
        webcam.width < screen.width,
        "the bubble is smaller than the screen"
    );
    assert_eq!(
        webcam.border_width, 0.0,
        "webcam layers never draw a border"
    );
}

#[test]
fn webcam_background_removal_is_toggled_per_clip() {
    let project = ezdit_model::create_demo_project();
    let arc = Arc::new(project);
    let mut effects = arc.find_clip(&ClipId::from("clip-webcam")).unwrap().effects;
    effects.matte = Some(true);
    effects.matte_softness = Some(0.6);

    let edited = ezdit_model::update_clip(
        &arc,
        &ClipId::from("clip-webcam"),
        ClipPatch {
            effects: Some(effects),
            ..ClipPatch::default()
        },
    );

    let webcam = edited.find_clip(&ClipId::from("clip-webcam")).unwrap();
    assert!(flows::matte::needs_matte(webcam));
    assert!(
        !flows::matte::needs_matte(edited.find_clip(&ClipId::from("clip-screen")).unwrap()),
        "the matte stays per clip"
    );

    let scene = build_scene(&edited, 1.0, &BuildSceneOptions::default());
    let layer = find_scene_layer(&scene, &ClipId::from("clip-webcam")).unwrap();
    assert!(layer.matte, "the compositor receives the matte flag");
    assert!((layer.matte_softness - 0.6).abs() < 1e-9);
}

// ---------------------------------------------------------------------------
// Captions
// ---------------------------------------------------------------------------

#[test]
fn captions_keep_word_timing_and_edit_split_and_merge() {
    let words = vec![
        CaptionWord {
            text: "Hello".to_owned(),
            start: 0.0,
            end: 0.3,
        },
        CaptionWord {
            text: "there".to_owned(),
            start: 0.35,
            end: 0.7,
        },
        CaptionWord {
            text: "world.".to_owned(),
            start: 0.75,
            end: 1.1,
        },
        CaptionWord {
            text: "New".to_owned(),
            start: 2.0,
            end: 2.3,
        },
        CaptionWord {
            text: "sentence".to_owned(),
            start: 2.35,
            end: 2.9,
        },
    ];
    let captions = ezdit_ml::layout_captions(&words, &ezdit_ml::CaptionLayoutOptions::default());
    assert_eq!(captions.len(), 2, "a long pause starts a new caption");
    assert_eq!(captions[0].words.len(), 3);
    assert!(captions[0].text.contains("Hello"));

    let first = captions[0].clone();
    let split = ezdit_ml::split_caption(&first, 0.55);
    assert_eq!(split.len(), 2);
    assert_eq!(split[0].start, first.start);
    assert_eq!(split[1].end, first.end);
    assert_eq!(
        split[0].words.len() + split[1].words.len(),
        first.words.len(),
        "no word is duplicated or lost"
    );

    let merged = ezdit_ml::merge_captions(&split[0], &split[1]);
    assert_eq!(merged.words.len(), first.words.len());
    assert_eq!(merged.start, first.start);
    assert_eq!(merged.end, first.end);

    let edited = ezdit_ml::edit_caption_text(&first, "Hello brave world");
    assert_eq!(edited.id, first.id, "editing never moves the block");
    assert_eq!(edited.start, first.start);
    assert_eq!(edited.end, first.end);
    assert_eq!(edited.words.len(), 3);
}

#[test]
fn generated_captions_commit_as_one_undo_entry() {
    let mut store = Store::new(ezdit_model::create_demo_project());
    let captions: Vec<Caption> = ezdit_ml::layout_captions(
        &[
            CaptionWord {
                text: "One".to_owned(),
                start: 0.0,
                end: 0.4,
            },
            CaptionWord {
                text: "take".to_owned(),
                start: 0.45,
                end: 0.8,
            },
        ],
        &ezdit_ml::CaptionLayoutOptions::default(),
    );
    assert!(flows::captions::apply_to_store(
        &mut store,
        captions.clone()
    ));
    assert_eq!(store.project().captions, captions);
    assert_eq!(store.history_len(), 1);
    assert!(store.undo());
    assert!(store.project().captions.is_empty());
}

// ---------------------------------------------------------------------------
// Timeline
// ---------------------------------------------------------------------------

#[test]
fn eight_plus_tracks_keep_video_upward_and_audio_downward() {
    let mut blank = ezdit_model::create_empty_project("Tracks");
    blank.tracks.clear();
    let project = Arc::new(blank);
    let mut project = project;
    for _ in 0..8 {
        project = ezdit_model::add_track(&project, TrackKind::Video, None);
    }
    for _ in 0..3 {
        project = ezdit_model::add_track(&project, TrackKind::Audio, None);
    }

    assert_eq!(
        project
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .count(),
        8
    );
    assert_eq!(
        project
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
            .count(),
        3
    );
    assert_eq!(project.tracks.len(), 11, "eight video plus three audio");
    let first_audio = project
        .tracks
        .iter()
        .position(|track| track.kind == TrackKind::Audio)
        .unwrap();
    assert!(
        project.tracks[..first_audio]
            .iter()
            .all(|track| track.kind == TrackKind::Video),
        "video is always above audio"
    );
    assert!(
        project.tracks[first_audio..]
            .iter()
            .all(|track| track.kind == TrackKind::Audio),
        "audio stays in a contiguous group below"
    );
    let mut names: Vec<_> = project.tracks.iter().map(|track| &track.name).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), project.tracks.len(), "track names are unique");
}

#[test]
fn split_trim_fades_and_crossfade_are_pure_ops() {
    let project = project_with(vec![track(
        "video",
        TrackKind::Video,
        vec![clip("a", ClipKind::Video, 0.0, 4.0)],
    )]);

    let split = ezdit_model::split_clip(&project, &ClipId::from("a"), 2.0);
    assert_eq!(split.tracks[0].clips.len(), 2);
    assert_eq!(split.tracks[0].clips[1].start, 2.0);
    assert_eq!(split.tracks[0].clips[1].duration, 2.0);

    let trimmed = ezdit_model::trim_clip(
        &split,
        &split.tracks[0].clips[0].id,
        ezdit_model::TrimEdge::End,
        1.5,
    );
    assert!((trimmed.tracks[0].clips[0].duration - 1.5).abs() < 1e-9);

    let faded = ezdit_model::set_clip_fades(
        &project,
        &ClipId::from("a"),
        ClipFades {
            fade_in: Some(0.5),
            fade_out: Some(0.75),
        },
    );
    let faded_clip = &faded.tracks[0].clips[0];
    assert!((faded_clip.video_fade_in - 0.5).abs() < 1e-9);
    assert!((faded_clip.video_fade_out - 0.75).abs() < 1e-9);

    let adjacent = project_with(vec![track(
        "video",
        TrackKind::Video,
        vec![
            clip("left", ClipKind::Video, 0.0, 2.0),
            clip("right", ClipKind::Video, 2.0, 2.0),
        ],
    )]);
    let crossfaded = ezdit_model::add_crossfade(
        &adjacent,
        &TrackId::from("video"),
        &ClipId::from("left"),
        &ClipId::from("right"),
        0.5,
    );
    let right = &crossfaded.tracks[0].clips[1];
    assert_eq!(right.crossfade, Some(0.5));
    assert!(
        (right.start - 1.5).abs() < 1e-9,
        "the incoming clip overlaps"
    );
    assert!((crossfaded.duration() - 3.5).abs() < 1e-9);
    assert!((crossfade_duration(&crossfaded.tracks[0].clips[0], right) - 0.5).abs() < 1e-9);
}

#[test]
fn audio_fades_and_crossfades_reach_the_mixdown_plan() {
    let project = project_with(vec![track(
        "audio",
        TrackKind::Audio,
        vec![
            clip("a", ClipKind::Audio, 0.0, 2.0),
            clip("b", ClipKind::Audio, 2.0, 2.0),
        ],
    )]);
    let faded = ezdit_model::set_clip_fades(
        &project,
        &ClipId::from("a"),
        ClipFades {
            fade_in: Some(0.5),
            fade_out: Some(0.25),
        },
    );
    let planned = ezdit_audio::plan_mixdown(&faded);
    assert_eq!(planned.segments.len(), 2);
    let first = &planned.segments[0];
    assert_eq!(first.gain, 1.0);
    assert!(first.envelope.len() >= 4, "fades become envelope points");
    assert!(
        first.envelope[0].gain.abs() < 1e-6,
        "the clip starts silent and ramps up"
    );
    assert!(
        first.envelope.last().unwrap().gain < 0.1,
        "the clip ramps down at its end"
    );

    let crossfaded = ezdit_model::add_crossfade(
        &project,
        &TrackId::from("audio"),
        &ClipId::from("a"),
        &ClipId::from("b"),
        0.4,
    );
    let left = &crossfaded.tracks[0].clips[0];
    let right = &crossfaded.tracks[0].clips[1];
    assert!((ezdit_audio::crossfade_seconds(left, right) - 0.4).abs() < 1e-9);
}

#[test]
fn clips_drag_between_tracks_and_volume_clamps() {
    let project = project_with(vec![
        track(
            "video-1",
            TrackKind::Video,
            vec![clip("a", ClipKind::Video, 0.0, 4.0)],
        ),
        track("video-2", TrackKind::Video, Vec::new()),
        track(
            "audio",
            TrackKind::Audio,
            vec![clip("voice", ClipKind::Audio, 0.0, 4.0)],
        ),
    ]);

    let moved = ezdit_model::move_clip(
        &project,
        &ClipId::from("a"),
        &TrackId::from("video-2"),
        1.25,
    );
    assert!(moved.tracks[0].clips.is_empty());
    assert_eq!(moved.tracks[1].clips.len(), 1);
    assert!((moved.tracks[1].clips[0].start - 1.25).abs() < 1e-9);

    let loud = ezdit_model::set_clip_volume(&moved, &ClipId::from("voice"), 4.0);
    assert_eq!(loud.tracks[2].clips[0].volume, 1.0, "gain clamps to 0..1");
    let quiet = ezdit_model::set_clip_volume(&moved, &ClipId::from("voice"), 0.35);
    assert!((quiet.tracks[2].clips[0].volume - 0.35).abs() < 1e-9);

    let audio_faded = ezdit_model::set_clip_fades(
        &quiet,
        &ClipId::from("voice"),
        ClipFades {
            fade_in: Some(0.3),
            fade_out: Some(0.4),
        },
    );
    assert!((audio_faded.tracks[2].clips[0].fade_in - 0.3).abs() < 1e-9);
    assert_eq!(
        audio_faded.tracks[2].clips[0].video_fade_in, 0.0,
        "audio fades use the audio fields"
    );
}

#[test]
fn every_edit_is_one_undo_entry_and_history_stops_at_one_hundred() {
    let mut store = Store::new(ezdit_model::create_empty_project("History"));
    for index in 0..120 {
        store.execute(
            "Rename",
            Box::new(move |project| {
                project.name = format!("Take {index}");
                true
            }),
        );
    }
    assert_eq!(store.history_len(), 100);
    let mut undone = 0;
    while store.undo() {
        undone += 1;
    }
    assert_eq!(undone, 100);
    assert!(!store.can_undo());
}

#[test]
fn direct_manipulation_locks_aspect_and_commits_one_edit() {
    let context = GestureContext {
        canvas: Size::new(1920.0, 1080.0),
        camera: Camera::centered(1920.0, 1080.0),
        viewport: Viewport::default(),
        safe_area: None,
        targets: Vec::new(),
    };
    let start = Transform {
        x: 100.0,
        y: 100.0,
        width: 400.0,
        height: 300.0,
        ..Transform::default()
    };
    let gesture = Gesture::resize_clip(
        &context,
        Point::new(500.0, 400.0),
        ClipId::from("clip"),
        start,
        ResizeHandle::Se,
    );
    let update = gesture.update(Point::new(700.0, 520.0), true);
    let (_, resized) = &update.transforms[0];
    assert!(
        (resized.height / resized.width - 300.0 / 400.0).abs() < 1e-6,
        "Shift keeps the ratio"
    );
    assert!(resized.width > 400.0);

    let elevated = project_with(vec![track(
        "video",
        TrackKind::Video,
        vec![clip("clip", ClipKind::Video, 0.0, 4.0)],
    )]);
    let mut store = Store::new((*elevated).clone());
    assert!(ezdit_app::preview::apply_transforms(
        &mut store,
        &[(ClipId::from("clip"), *resized)]
    ));
    assert_eq!(store.history_len(), 1, "a whole drag is one undo entry");
    assert_eq!(
        store
            .project()
            .find_clip(&ClipId::from("clip"))
            .unwrap()
            .transform,
        *resized
    );
}

// ---------------------------------------------------------------------------
// Shell composition
// ---------------------------------------------------------------------------

#[test]
fn shell_panels_and_overlays_compose_without_dead_ends() {
    let mut runtime = Runtime::new(
        ezdit_app::app::App::new(),
        ezdit_app::app::view,
        (1440.0, 900.0),
        Env::new(true, 1.0),
    );
    runtime.frame(0.0);

    for key in [
        "header",
        "media-panel",
        "options-rail",
        "left-panel",
        "stage",
        "stage/preview",
        "timeline",
        "timeline/ruler",
    ] {
        assert!(runtime.find(key).is_some(), "{key} is part of the shell");
    }
    assert!(
        runtime.find("statusbar").is_none(),
        "the bottom status bar is removed"
    );

    // An empty project has nothing to export: the dialog stays shut until a clip lands.
    runtime.update(|state, _| state.open_export());
    runtime.frame(0.05);
    assert!(
        runtime.find("dialog/Export video").is_none(),
        "export is guarded on an empty project"
    );
    runtime.update(|state, _| {
        state.store.execute(
            "Add clip",
            Box::new(|project| {
                if let Some(track) = project.tracks.first_mut() {
                    track.clips.push(clip("clip", ClipKind::Screen, 0.0, 5.0));
                    true
                } else {
                    false
                }
            }),
        );
        state.open_export();
    });
    runtime.frame(0.1);
    assert!(runtime.find("dialog/Export video").is_some());
    assert!(runtime.find("export/start").is_some());

    runtime.update(|state, _| {
        state.export_open = false;
        state.export_state.open = false;
        state.palette.open();
    });
    runtime.frame(0.1);
    assert!(runtime.find("palette/input").is_some());

    runtime.update(|state, _| {
        state.palette.close();
        state.toggle_media();
        state.toggle_inspector();
    });
    runtime.frame(0.15);
    assert!(
        runtime.find("left-panel").is_none(),
        "the options panel collapses"
    );
    assert!(
        runtime.find("options-rail").is_some(),
        "the icon rail stays available"
    );
    assert!(
        runtime.find("stage/preview").is_some(),
        "the preview survives the panel collapsing"
    );
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

#[test]
fn export_plans_a_1080p60_h264_aac_mp4_for_the_whole_project() {
    let mut project = ezdit_model::create_demo_project();
    for track in &mut project.tracks {
        for clip in &mut track.clips {
            clip.media_id = Some(ezdit_core::AssetId::from(format!("asset-{}", clip.id)));
        }
    }
    let settings = ExportSettings {
        resolution: Some(ezdit_export::ExportResolution::P1080),
        fps: Some(60.0),
        format: Some(ExportFormat::Mp4),
        quality: Some(ExportQuality::Best),
        audio: Some(true),
        hardware_acceleration: Some(ezdit_export::ExportHardwarePreference::PreferHardware),
        ..ExportSettings::default()
    };
    let plan = plan_export(&project, &settings).unwrap();

    assert_eq!((plan.width, plan.height), (1920, 1080));
    assert_eq!(plan.fps, 60.0);
    assert_eq!(plan.container, ezdit_export::ExportContainer::Mp4);
    assert!(plan.audio, "the demo has narration and system audio");
    assert_eq!(plan.audio_sample_rate, 48_000);
    assert_eq!(plan.audio_channels, 2);
    assert_eq!(plan.frames, ezdit_export::frame_count(plan.duration, 60.0));
    assert!((plan.duration - project.duration()).abs() < 1e-9);
    assert_eq!(
        plan.frame_duration,
        1.0 / 60.0,
        "frames land at exact index/fps timestamps"
    );
    assert!(plan.video_bitrate >= 1_000_000);
    assert!(plan.estimated_bytes > 0);

    let filename = export_filename(&project.name, plan.container);
    assert!(filename.ends_with(".mp4"));
    assert!(!filename.contains('—'), "filenames are portable");
}

#[test]
fn vertical_and_square_exports_reframe_the_canvas() {
    let project = ezdit_model::create_demo_project();
    for (aspect, expected) in [
        (ExportAspect::Vertical, (1080, 1920)),
        (ExportAspect::Square, (1080, 1080)),
    ] {
        let settings = ExportSettings {
            aspect: Some(aspect),
            fps: Some(60.0),
            format: Some(ExportFormat::Mp4),
            reframe: Some(ReframeChoice::Mode("auto".to_owned())),
            ..ExportSettings::default()
        };
        let plan = plan_export(&project, &settings).unwrap();
        assert_eq!((plan.width, plan.height), expected, "aspect {aspect:?}");
        assert!(plan.crop.width > 0.0 && plan.crop.height > 0.0);
    }
}

#[test]
fn export_frames_request_exact_source_times_and_deduplicate() {
    let a = ezdit_export::frame_request_key(&ezdit_core::AssetId::from("asset"), 1.5);
    let b = ezdit_export::frame_request_key(&ezdit_core::AssetId::from("asset"), 1.5);
    let c = ezdit_export::frame_request_key(&ezdit_core::AssetId::from("asset"), 1.6);
    assert_eq!(a, b, "the same frame is requested once");
    assert_ne!(a, c, "timestamps stay distinct");
}

#[test]
fn auto_reframe_follows_the_cursor_into_a_vertical_export() {
    let track = click_track();
    let keyframes = plan_reframe(&track, &ReframeOptions::default());
    assert!(!keyframes.is_empty(), "the cursor drives the crop");
    for frame in keyframes {
        assert!(frame.w > 0.0 && frame.w <= 1.0);
        assert!(frame.h > 0.0 && frame.h <= 1.0);
        let pixel_aspect = (frame.w * 1920.0) / (frame.h * 1080.0);
        assert!(
            (pixel_aspect - 9.0 / 16.0).abs() < 1e-6,
            "the crop is vertical"
        );
    }
}

// ---------------------------------------------------------------------------
// Projects: open, save, menus
// ---------------------------------------------------------------------------

#[test]
fn a_project_bundle_round_trips_every_product_field() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("QA.ezdit");
    let mut project = ezdit_model::create_demo_project();
    project.captions = ezdit_ml::layout_captions(
        &[CaptionWord {
            text: "Hello".to_owned(),
            start: 0.0,
            end: 0.5,
        }],
        &ezdit_ml::CaptionLayoutOptions::default(),
    );
    project.zooms = Some(vec![ZoomSegment {
        id: ezdit_core::ZoomId::from("z"),
        start: 1.0,
        end: 2.0,
        scale: 1.4,
        focus: ZoomFocus::default(),
        spotlight: None,
        ease: None,
        effect: None,
        ramp_in: None,
        ramp_out: None,
        clicks: None,
        focus_width: None,
        focus_height: None,
        extra: Extra::new(),
    }]);
    project.assets = Some(vec![ezdit_model::ProjectAsset {
        id: ezdit_core::AssetId::from("asset"),
        name: "screen.mp4".to_owned(),
        rel_path: Some("media/screen.mp4".to_owned()),
        abs_path: None,
        fingerprint: "sha256".to_owned(),
        metadata: ezdit_model::AssetMetadata {
            kind: MediaKind::Video,
            duration: 27.0,
            width: 1920,
            height: 1080,
            has_video: true,
            mime_type: "video/mp4".to_owned(),
            ..ezdit_model::AssetMetadata::image(1920, 1080, "video/mp4")
        },
        extra: Extra::new(),
    }]);

    let bundle = Bundle::create(&root, &project).unwrap();
    bundle.save(&project).unwrap();
    let loaded = Bundle::open(&root).unwrap().load().unwrap();
    assert_eq!(loaded, project, "save/open is lossless");
    assert!(root.join("project.json").is_file());
}

#[test]
fn newer_project_versions_fail_with_a_readable_message() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Future.ezdit");
    let mut project = ezdit_model::create_empty_project("Future");
    let bundle = Bundle::create(&root, &project).unwrap();
    project.version = ezdit_model::PROJECT_VERSION + 1;
    bundle.save(&project).unwrap();
    let error = Bundle::open(&root).unwrap().load().unwrap_err();
    assert!(
        error.to_string().contains("newer version"),
        "users are told to update: {error}"
    );
}

#[test]
fn project_menu_create_rename_duplicate_open_delete() {
    let mut library = DemoLibrary::new();
    let initial = library.entries().len();

    let created = menu::execute(&mut library, &ProjectAction::New).unwrap();
    let ProjectOutcome::Opened(summary) = created else {
        panic!("create opens the new project");
    };
    assert_eq!(summary.name, "Untitled project");
    assert_eq!(library.entries().len(), initial + 1);
    assert_eq!(library.last_opened(), Some(summary.id.clone()));

    let renamed = menu::execute(
        &mut library,
        &ProjectAction::Rename {
            id: summary.id.clone(),
            name: "Launch demo".to_owned(),
        },
    )
    .unwrap();
    assert!(matches!(renamed, ProjectOutcome::Renamed(_)));
    assert_eq!(
        library
            .entries()
            .iter()
            .find(|entry| entry.id == summary.id)
            .unwrap()
            .name,
        "Launch demo"
    );

    let duplicated =
        menu::execute(&mut library, &ProjectAction::Duplicate(summary.id.clone())).unwrap();
    let ProjectOutcome::Opened(copy) = duplicated else {
        panic!("duplicate opens the copy");
    };
    assert!(copy.name.contains("copy"));

    let opened = menu::execute(&mut library, &ProjectAction::Open(summary.id.clone())).unwrap();
    let ProjectOutcome::Loaded(project) = opened else {
        panic!("open loads the document");
    };
    assert_eq!(project.name, "Launch demo");

    menu::execute(&mut library, &ProjectAction::Delete(copy.id.clone())).unwrap();
    assert!(
        library.entries().iter().all(|entry| entry.id != copy.id),
        "delete removes the row"
    );
}

#[test]
fn renaming_to_an_empty_name_is_rejected_with_a_readable_error() {
    let mut library = DemoLibrary::new();
    let id = library.entries()[0].id.clone();
    let error = menu::execute(
        &mut library,
        &ProjectAction::Rename {
            id,
            name: "   ".to_owned(),
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("name"),
        "error is actionable: {error}"
    );
}

// ---------------------------------------------------------------------------
// Local-first and startup
// ---------------------------------------------------------------------------

#[test]
fn cold_start_is_interactive_within_the_budget() {
    let started = std::time::Instant::now();
    let app = ezdit_app::app::App::new();
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    assert!(
        millis < 500.0,
        "cold start took {millis:.1} ms, budget is 500 ms"
    );
    assert!(
        !app.store.project().tracks.is_empty(),
        "the shell opens with an editable document"
    );
    assert_eq!(
        app.store.project().canvas.fps,
        60.0,
        "preview defaults to 60 fps"
    );
}
