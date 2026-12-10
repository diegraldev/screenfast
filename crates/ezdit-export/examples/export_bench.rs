//! Real end-to-end export benchmark: a 5 s 1080p60 clip through the same
//! `export_project` path the desktop app uses (probe → GPU compositor →
//! NV12 readback → FFmpeg encoder → MP4).
//!
//! ```text
//! cargo run --release -p ezdit-export --example export_bench -- [input.mp4] [output.mp4]
//! ```
//!
//! Prints wall time, the export timings breakdown (probe / GPU init /
//! render / encode wait / audio / finalize) and peak RSS (`VmHWM`).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use ezdit_core::{AssetId, ClipId, ProjectId, TrackId};
use ezdit_media::{
    AudioBuffer, AudioDecodeOptions, FrameLease, MediaEngine, MediaEngineOptions, MediaError,
    MediaProvider,
};
use ezdit_model::{
    Clip, ClipEffects, ClipKeyframes, ClipKind, Extra, Project, Track, TrackKind, Transform,
};

/// [`ExportMedia`] adapter over the shared [`MediaEngine`].
struct EngineMedia {
    engine: Arc<MediaEngine>,
}

impl ezdit_export::ExportMedia for EngineMedia {
    fn frame_lease(&self, asset: &AssetId, source_time: f64) -> Result<FrameLease, MediaError> {
        self.engine.frame_lease(asset, source_time)
    }

    fn decode_audio(
        &self,
        asset: &AssetId,
        options: &AudioDecodeOptions,
    ) -> Result<AudioBuffer, MediaError> {
        self.engine.decode_audio(asset, options)
    }

    fn prefetch(&self, asset: &AssetId, from: f64, frames: usize) -> Result<(), MediaError> {
        self.engine.prefetch(asset, from, frames)
    }
}

fn peak_rss_mb() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb: f64 = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0.0);
            return kb / 1024.0;
        }
    }
    0.0
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let input = PathBuf::from(
        args.next()
            .unwrap_or_else(|| "/tmp/test_1080p60.mp4".to_owned()),
    );
    let output = PathBuf::from(
        args.next()
            .unwrap_or_else(|| "/tmp/opencode/export-bench-out.mp4".to_owned()),
    );
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }

    // Lean export decode cache: sequential export only ever needs the
    // current frame plus the decode-ahead ring (~8 frames), never the
    // 192 MiB random-access seek cache the interactive preview uses. This
    // bounds the media cache at ~32 MiB instead of letting it grow to fill
    // 192 MiB of decoded frames the export will never revisit.
    let engine = Arc::new(MediaEngine::new(MediaEngineOptions {
        max_frame_bytes: 32 * 1024 * 1024,
        max_frame_entries: 16,
        look_ahead_frames: 6,
    }));
    let (asset_id, meta) = engine
        .import(&input)
        .map_err(|error| format!("could not import {}: {error}", input.display()))?;
    let seconds = 5.0_f64.min(meta.duration.max(0.1));
    println!(
        "EXPORT_BENCH input={} {}x{} fps={:?} exporting {seconds:.2}s of {:.2}s",
        input.display(),
        meta.width,
        meta.height,
        meta.fps,
        meta.duration
    );

    let mut project = Project::blank(ProjectId::from("export-bench"), "Export Bench");
    project.canvas.width = meta.width.max(16);
    project.canvas.height = meta.height.max(16);
    project.canvas.fps = meta.fps.unwrap_or(60.0);
    project.tracks = vec![Track {
        id: TrackId::from("track-video"),
        kind: TrackKind::Video,
        name: "Screen".to_owned(),
        muted: false,
        locked: false,
        clips: vec![Clip {
            id: ClipId::from("clip-screen"),
            name: "Screen".to_owned(),
            kind: ClipKind::Screen,
            start: 0.0,
            duration: seconds,
            source_in: 0.0,
            media_id: Some(asset_id.clone()),
            transform: Transform {
                x: 0.0,
                y: 0.0,
                width: f64::from(project.canvas.width),
                height: f64::from(project.canvas.height),
                scale: 1.0,
                rotation: 0.0,
                opacity: 1.0,
                radius: 0.0,
            },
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
            frame: None,
            mask: None,
            extra: Extra::new(),
        }],
        extra: Extra::new(),
    }];

    let media = EngineMedia { engine };
    let settings = ezdit_export::ExportSettings {
        width: Some(project.canvas.width),
        height: Some(project.canvas.height),
        fps: Some(project.canvas.fps),
        range: Some(ezdit_export::ExportRange {
            start: Some(0.0),
            end: Some(seconds),
        }),
        audio: Some(false),
        format: Some(ezdit_export::ExportFormat::Mp4),
        hardware_acceleration: Some(ezdit_export::ExportHardwarePreference::Auto),
        target: Some(ezdit_export::ExportTarget::File {
            path: output.clone(),
        }),
        ..ezdit_export::ExportSettings::default()
    };
    let options = ezdit_export::ExportOptions {
        settings,
        media: &media,
        matte_source: None,
        cursor: None,
        cancel: None,
        scratch_dir: None,
    };

    let started = Instant::now();
    let result = ezdit_export::export_project(
        &project,
        &options,
        &ezdit_export::ExportCallbacks::default(),
    )
    .map_err(|error| error.to_string())?;
    let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "EXPORT_DONE wall_ms={wall_ms:.0} total_ms={} probe_ms={} gpu_init_ms={} render_ms={} decode_wait_ms={} encode_wait_ms={} audio_ms={} finalize_ms={} frames={} bytes={} codec={} encoder={} peak_rss_mb={:.1} path={}",
        result.timings.total_ms,
        result.timings.probe_ms,
        result.timings.gpu_init_ms,
        result.timings.render_ms,
        result.timings.decode_wait_ms,
        result.timings.encode_wait_ms,
        result.timings.audio_ms,
        result.timings.finalize_ms,
        result.frames,
        result.bytes,
        result.codec,
        result.codec,
        peak_rss_mb(),
        result.path.display()
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("export_bench: {error}");
            ExitCode::FAILURE
        }
    }
}
