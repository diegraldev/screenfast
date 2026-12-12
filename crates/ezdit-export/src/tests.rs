#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use ezdit_core::{AssetId, ClipId, ProjectId, TrackId};
use ezdit_media::{
    AudioBuffer, AudioDecodeOptions, ColorInfo, FrameLease, FramePixels, MediaError,
};
use ezdit_model::{
    Clip, ClipEffects, ClipKeyframes, ClipKind, Extra, Project, Track, TrackKind, Transform,
};

use crate::{
    CancelToken, ExportAudioSettings, ExportCallbacks, ExportError, ExportMedia, ExportOptions,
    ExportSettings, ExportTarget, export_project,
};

struct TestMedia {
    width: u32,
    height: u32,
}

impl TestMedia {
    fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

impl ExportMedia for TestMedia {
    fn frame_lease(&self, asset: &AssetId, source_time: f64) -> Result<FrameLease, MediaError> {
        let width = self.width;
        let height = self.height;
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        let shift = ((source_time * 60.0) as u8) % 64;
        for y in 0..height {
            for x in 0..width {
                let index = ((y * width + x) * 4) as usize;
                pixels[index] = (x * 255 / width.max(1)) as u8;
                pixels[index + 1] = (y * 255 / height.max(1)) as u8;
                pixels[index + 2] = 40 + shift;
                pixels[index + 3] = 255;
            }
        }
        Ok(FrameLease {
            asset_id: asset.clone(),
            timestamp: source_time,
            duration: 0.0,
            exact: true,
            pixels: Arc::new(FramePixels::Rgba8 {
                width,
                height,
                pixels,
            }),
            color: ColorInfo::default(),
        })
    }

    fn decode_audio(
        &self,
        _asset: &AssetId,
        options: &AudioDecodeOptions,
    ) -> Result<AudioBuffer, MediaError> {
        let start = options.start.unwrap_or(0.0);
        let end = options.end.unwrap_or(start);
        let frames = (((end - start).max(0.0) * 48_000.0).ceil() as usize).max(1);
        let mut samples = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let value = ((frame as f64 / 48_000.0) * 440.0 * std::f64::consts::TAU).sin() * 0.1;
            samples.push(value as f32);
            samples.push(value as f32);
        }
        Ok(AudioBuffer {
            sample_rate: 48_000,
            channels: 2,
            samples,
        })
    }

    fn prefetch(&self, _asset: &AssetId, _from: f64, _frames: usize) -> Result<(), MediaError> {
        Ok(())
    }
}

fn clip(id: &str, kind: ClipKind, start: f64, duration: f64) -> Clip {
    Clip {
        id: ClipId::from(id),
        name: id.to_owned(),
        kind,
        start,
        duration,
        source_in: 0.0,
        media_id: Some(AssetId::from(format!("asset-{id}"))),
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

fn project() -> Project {
    let mut project = Project::blank(ProjectId::from("test"), "Export Test");
    project.canvas.width = 320;
    project.canvas.height = 180;
    project.canvas.fps = 30.0;
    project.tracks = vec![
        Track {
            id: TrackId::from("video"),
            kind: TrackKind::Video,
            name: "Screen".to_owned(),
            muted: false,
            locked: false,
            clips: vec![clip("screen", ClipKind::Screen, 0.0, 1.0)],
            extra: Extra::new(),
        },
        Track {
            id: TrackId::from("audio"),
            kind: TrackKind::Audio,
            name: "Mic".to_owned(),
            muted: false,
            locked: false,
            clips: vec![clip("voice", ClipKind::Audio, 0.0, 1.0)],
            extra: Extra::new(),
        },
    ];
    project
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn ffprobe(path: &std::path::Path) -> serde_json::Value {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height,nb_frames,r_frame_rate",
            "-show_entries",
            "format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(
        output.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("ffprobe json")
}

fn temp_output(name: &str) -> PathBuf {
    std::env::temp_dir()
        .join("ezdit-export-tests")
        .join(format!("{name}-{}.mp4", std::process::id()))
}

#[test]
fn golden_project_exports_and_matches_ffprobe() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg is not on PATH");
        return;
    }
    let project = project();
    let media = TestMedia::new(320, 180);
    let path = temp_output("golden");
    let _ = std::fs::remove_file(&path);
    let settings = ExportSettings {
        width: Some(320),
        height: Some(180),
        fps: Some(10.0),
        range: Some(crate::ExportRange {
            start: Some(0.0),
            end: Some(1.0),
        }),
        audio: Some(true),
        audio_settings: Some(ExportAudioSettings {
            master_volume: Some(1.0),
            ..ExportAudioSettings::default()
        }),
        format: Some(crate::ExportFormat::Mp4),
        hardware_acceleration: Some(crate::ExportHardwarePreference::PreferSoftware),
        target: Some(ExportTarget::File { path: path.clone() }),
        ..ExportSettings::default()
    };
    let options = ExportOptions {
        settings,
        media: &media,
        matte_source: None,
        cursor: None,
        cancel: None,
        scratch_dir: None,
    };

    let result = match export_project(&project, &options, &ExportCallbacks::default()) {
        Ok(result) => result,
        Err(ExportError::Unsupported { message }) => {
            eprintln!("skipping: no software encoder available ({message})");
            return;
        }
        Err(error) => panic!("export failed: {error}"),
    };

    assert_eq!(result.frames, 10);
    assert!(result.bytes > 0);
    assert!(path.exists());
    let probe = ffprobe(&path);
    let stream = &probe["streams"][0];
    // PreferSoftware probes the LGPL software encoders in candidate order — H.264 via
    // libopenh264 first, then the MP4/AV1 fallback on FFmpeg builds without it
    // (e.g. distro builds shipping libx264 only). The probed plan is the authority;
    // ffprobe must agree with whichever candidate was chosen.
    assert_eq!(stream["codec_name"], result.codec.as_str());
    assert!(matches!(result.codec.as_str(), "h264" | "hevc" | "av1"));
    assert_eq!(stream["width"], 320);
    assert_eq!(stream["height"], 180);
    assert_eq!(stream["nb_frames"], "10");
    assert_eq!(stream["r_frame_rate"], "10/1");
    let duration = probe["format"]["duration"]
        .as_str()
        .and_then(|value| value.parse::<f64>().ok())
        .expect("duration");
    assert!((duration - 1.0).abs() < 0.11, "duration was {duration}");
    // A user-chosen file is never deleted by cleanup.
    result.cleanup().expect("cleanup");
    assert!(path.exists());
    std::fs::remove_file(&path).expect("remove test output");
}

#[test]
fn gif_export_produces_a_valid_gif_file() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg is not on PATH");
        return;
    }
    let project = project();
    let media = TestMedia::new(320, 180);
    let path = std::env::temp_dir()
        .join("ezdit-export-tests")
        .join(format!("gif-{}.gif", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let settings = ExportSettings {
        width: Some(320),
        height: Some(180),
        // 60 fps in, GIF cap keeps 15 fps out.
        fps: Some(60.0),
        range: Some(crate::ExportRange {
            start: Some(0.0),
            end: Some(1.0),
        }),
        format: Some(crate::ExportFormat::Gif),
        target: Some(ExportTarget::File { path: path.clone() }),
        ..ExportSettings::default()
    };
    let options = ExportOptions {
        settings,
        media: &media,
        matte_source: None,
        cursor: None,
        cancel: None,
        scratch_dir: None,
    };
    let result = match export_project(&project, &options, &ExportCallbacks::default()) {
        Ok(result) => result,
        Err(ExportError::Unsupported { message }) => {
            eprintln!("skipping: no GIF encoder available ({message})");
            return;
        }
        Err(error) => panic!("gif export failed: {error}"),
    };
    assert_eq!(result.container, crate::ExportContainer::Gif);
    assert_eq!(result.codec, "gif");
    assert_eq!(result.fps, 15.0);
    assert!(result.bytes > 0);
    let header = std::fs::read(&path).expect("read gif");
    assert!(
        header.starts_with(b"GIF89a") || header.starts_with(b"GIF87a"),
        "not a GIF: {:?}",
        &header[..header.len().min(6)]
    );
    result.cleanup().expect("cleanup");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn export_does_not_write_an_srt_sidecar_alongside_the_video() {
    // Captions are rendered into the exported frames: even with projects
    // that have captions and the legacy toggle switched on, no `.srt`
    // file appears next to the video and no subtitle path is recorded.
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg is not on PATH");
        return;
    }
    let mut project = project();
    project.captions = vec![ezdit_model::Caption {
        id: ezdit_core::CaptionId::from("cap-1"),
        start: 0.1,
        end: 0.6,
        text: "Hello export".to_owned(),
        words: Vec::new(),
        style: None,
        extra: Extra::new(),
    }];
    let media = TestMedia::new(320, 180);
    let path = temp_output("sidecar");
    let srt_path = crate::srt_sidecar_path(&path);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&srt_path);
    let settings = ExportSettings {
        width: Some(320),
        height: Some(180),
        fps: Some(10.0),
        range: Some(crate::ExportRange {
            start: Some(0.0),
            end: Some(1.0),
        }),
        format: Some(crate::ExportFormat::Mp4),
        hardware_acceleration: Some(crate::ExportHardwarePreference::PreferSoftware),
        export_captions: Some(true),
        target: Some(ExportTarget::File { path: path.clone() }),
        ..ExportSettings::default()
    };
    let options = ExportOptions {
        settings,
        media: &media,
        matte_source: None,
        cursor: None,
        cancel: None,
        scratch_dir: None,
    };
    let result = match export_project(&project, &options, &ExportCallbacks::default()) {
        Ok(result) => result,
        Err(ExportError::Unsupported { message }) => {
            eprintln!("skipping: no software encoder available ({message})");
            return;
        }
        Err(error) => panic!("export failed: {error}"),
    };
    assert_eq!(
        result.subtitle_path, None,
        "no subtitle sidecar path is recorded"
    );
    assert!(
        !srt_path.exists(),
        "no .srt sidecar is written next to the exported video"
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&srt_path);
}

#[test]
fn scratch_targets_are_removed_by_cleanup() {
    let directory = std::env::temp_dir().join("ezdit-export-scratch-tests");
    let plan = crate::resolve_output(Some(&ExportTarget::Auto), "clip.mp4", Some(&directory))
        .expect("resolve");
    assert!(plan.temporary);
    std::fs::write(&plan.path, b"data").expect("write");
    assert!(plan.path.exists());
    crate::sink::remove_quiet(&plan.path);
    assert!(!plan.path.exists());
}

#[test]
fn cancelled_export_fails_before_writing() {
    let project = project();
    let media = TestMedia::new(64, 36);
    let token = CancelToken::new();
    token.cancel();
    let path = temp_output("cancelled");
    let settings = ExportSettings {
        width: Some(64),
        height: Some(36),
        fps: Some(10.0),
        target: Some(ExportTarget::File { path: path.clone() }),
        ..ExportSettings::default()
    };
    let options = ExportOptions {
        settings,
        media: &media,
        matte_source: None,
        cursor: None,
        cancel: Some(&token),
        scratch_dir: None,
    };
    let error =
        export_project(&project, &options, &ExportCallbacks::default()).expect_err("cancelled");
    assert!(matches!(error, ExportError::Cancelled));
    assert!(!path.exists());
}

#[test]
fn overall_percent_is_monotonic_across_stages() {
    use crate::ExportPhase;
    assert_eq!(
        crate::overall_percent(ExportPhase::Preparing, 0, 100, 0, 0),
        0.0
    );
    let audio_mid = crate::overall_percent(ExportPhase::Audio, 0, 100, 50, 100);
    assert!((audio_mid - 0.035).abs() < 1e-9, "audio mid {audio_mid}");
    assert_eq!(
        crate::overall_percent(ExportPhase::Audio, 0, 100, 100, 100),
        0.05
    );
    let video_start = crate::overall_percent(ExportPhase::Video, 1, 100, 0, 0);
    assert!(
        video_start > 0.05 && video_start < 0.06,
        "video start {video_start}"
    );
    let video_mid = crate::overall_percent(ExportPhase::Video, 50, 100, 0, 0);
    assert!((video_mid - 0.5).abs() < 1e-9, "video mid {video_mid}");
    assert_eq!(
        crate::overall_percent(ExportPhase::Video, 100, 100, 0, 0),
        0.95
    );
    assert_eq!(
        crate::overall_percent(ExportPhase::Finalizing, 100, 100, 0, 0),
        0.97
    );
    assert_eq!(
        crate::overall_percent(ExportPhase::Done, 100, 100, 0, 0),
        1.0
    );
    // No-audio exports still start video at the 5% boundary.
    assert_eq!(
        crate::overall_percent(ExportPhase::Video, 0, 100, 0, 0),
        0.05
    );
    assert_eq!(crate::overall_percent(ExportPhase::Video, 0, 0, 0, 0), 0.05);
}

#[test]
fn progress_due_throttles_to_a_smooth_cadence() {
    // Forced updates (first/last frame) always go through.
    assert!(crate::progress_due(true, 0, 0.5, 0.5));
    // Too soon, tiny move: held back.
    assert!(!crate::progress_due(false, 10, 0.50, 0.501));
    assert!(!crate::progress_due(false, 32, 0.50, 0.504));
    // Half a percent after 33 ms: due (~30 Hz ceiling).
    assert!(crate::progress_due(false, 33, 0.50, 0.505));
    // Any forward move after 50 ms: due (20 Hz floor while progressing).
    assert!(crate::progress_due(false, 50, 0.50, 0.501));
    // No forward move: never due on time alone.
    assert!(!crate::progress_due(false, 500, 0.50, 0.50));
}

struct NoFrames;

impl ezdit_render::FrameSource for NoFrames {
    fn frame<'a>(
        &'a self,
        _asset: &AssetId,
        _source_time: f64,
    ) -> Option<ezdit_render::FrameRef<'a>> {
        None
    }
}

#[test]
fn export_frame_matches_the_compositor_preview() {
    // Render one scene through the preview target, then through the export NV12 path, and
    // compare the two RGBA images. This is the frame-hash spot check the card asks for.
    let context = ezdit_render::GpuContext::new().expect("headless gpu");
    let (device, queue) = context.parts();
    let mut project = Project::blank(ProjectId::from("frame"), "Frame");
    project.canvas.width = 64;
    project.canvas.height = 36;
    let scene = ezdit_scene::build_scene(&project, 0.0, &Default::default());

    let target =
        ezdit_render::OffscreenTarget::new(&device, 64, 36, wgpu::TextureFormat::Rgba8Unorm)
            .expect("target");
    let mut compositor = ezdit_render::Compositor::new(device.clone(), queue.clone());
    compositor.resize(64, 36).expect("resize");
    compositor
        .render(
            &scene,
            &NoFrames,
            &ezdit_render::RenderOptions::default(),
            &target.render_target(),
        )
        .expect("render");
    let preview = target.read_rgba(&device, &queue);

    let mut pipeline =
        crate::Nv12Pipeline::new(&device, &queue, &target.view, 64, 36).expect("pipeline");
    let slot = pipeline.free_slot().expect("slot");
    pipeline.submit(slot, &target.view).expect("submit");
    pipeline.wait_idle().expect("wait");
    let mut frame = Vec::new();
    pipeline.write_frame(slot, &mut frame).expect("readback");
    let y = &frame[..64 * 36];
    let uv = &frame[64 * 36..];
    let exported = ezdit_render::yuv::nv12_to_rgba(y, uv, 64, 36).expect("convert");

    assert_eq!(preview.len(), exported.len());
    let mut total = 0_u64;
    for (left, right) in preview.iter().zip(exported.iter()) {
        total += u64::from(left.abs_diff(*right));
    }
    let mean = total as f64 / preview.len() as f64;
    assert!(mean < 8.0, "mean channel error was {mean}");
}

#[test]
fn nv12_conversion_round_trips_colour() {
    let context = ezdit_render::GpuContext::new().expect("headless gpu");
    let (device, queue) = context.parts();
    let (width, height) = (64_u32, 32_u32);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("nv12-test"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let pixels = vec![200_u8; (width * height * 4) as usize];
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let mut pipeline =
        crate::Nv12Pipeline::new(&device, &queue, &view, width, height).expect("pipeline");
    let slot = pipeline.free_slot().expect("slot");
    pipeline.submit(slot, &view).expect("submit");
    pipeline.wait_idle().expect("wait");
    let mut frame = Vec::new();
    pipeline.write_frame(slot, &mut frame).expect("readback");
    assert_eq!(frame.len(), (width * height * 3 / 2) as usize);
    let y = &frame[..(width * height) as usize];
    let uv = &frame[(width * height) as usize..];
    let rgba = ezdit_render::yuv::nv12_to_rgba(y, uv, width, height).expect("convert");
    let pixel = &rgba[..4];
    // A neutral grey round-trips within one codec step.
    for channel in &pixel[..3] {
        assert!((i32::from(*channel) - 200).abs() <= 6, "{pixel:?}");
    }
}
