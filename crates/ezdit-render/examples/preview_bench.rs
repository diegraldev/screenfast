//! Real end-to-end preview-playback benchmark (BEFORE/AFTER gate for 60 fps work).
//!
//! Drives the same hot path the live editor uses — `MediaEngine::preview_frame`
//! (background decode pump) → `SceneBuilder::build` → `Compositor::render`
//! (NV12 upload + GPU YUV convert + background/layers/post/cursor/captions/
//! keystrokes/blur/present) — over a paced 60 fps loop, with a synthetic but
//! realistic effects load: fullscreen 1080p60 screen clip, gradient backdrop,
//! keyframed zoom camera + motion blur, one active caption (word highlight
//! churn), one keystroke chip, one blur block and a moving cursor.
//!
//! If the source file is missing it is generated with `ffmpeg` using the
//! recorder's own settings (`libx264`, `veryfast`, `zerolatency`, `yuv420p`,
//! GOP = 1 s; see `recorder/encode.rs`).
//!
//! The only segment the live preview does *not* pay is readback: the live
//! path blits on Rune's device with zero readback (`preview/gpu.rs`), so the
//! readback here is a synchronous *present proxy* — it forces the GPU queue
//! to drain and proves the frame actually finished. Disable it with
//! `--no-readback` to see the pure CPU-submit cost.
//!
//! # Usage
//!
//! ```text
//! cargo run --release -p ezdit-render --example preview_bench -- [path.mp4]
//!   [--frames=180] [--warmup=30] [--start=0.5] [--target=1280x720]
//!   [--no-readback] [--generate]
//! ```
//!
//! Default target is 1280×720, the live playback cap (`cap_for_playback` in
//! `preview/viewport.rs`); the *source* is always decoded at its real
//! 1920×1080. Pass `--target=1920x1080` for the uncapped cost.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ezdit_core::{AssetId, Viewport};
use ezdit_media::{FrameLease, FramePixels, MediaEngine, MediaEngineOptions};
use ezdit_model::{
    BackgroundType, BlurBlock, BlurBlockId, Caption, CaptionId, CaptionWord, Clip, ClipEffects,
    ClipId, ClipKeyframes, ClipKind, Keyframe, KeystrokeChip, KeystrokeId, KeystrokeKind, Project,
    ProjectId, Track, TrackId, TrackKind, Transform,
};
use ezdit_render::{
    CaptionTheme, Compositor, FrameRef, FrameSource, GpuContext, OffscreenTarget, Overlays,
    RenderOptions, TargetReader,
};
use ezdit_scene::{BuildSceneOptions, RenderCursor, SceneBuilder};

const BUDGET_MS: f64 = 1000.0 / 60.0;
const DEFAULT_SOURCE: &str = "/tmp/test_1080p60.mp4";

#[derive(Debug)]
struct Args {
    path: PathBuf,
    frames: usize,
    warmup: usize,
    start: f64,
    target: (u32, u32),
    readback: bool,
    generate: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        path: PathBuf::from(DEFAULT_SOURCE),
        frames: 180,
        warmup: 30,
        start: 0.5,
        target: (1280, 720),
        readback: true,
        generate: false,
    };
    for arg in std::env::args().skip(1) {
        if arg == "--no-readback" {
            args.readback = false;
        } else if arg == "--generate" {
            args.generate = true;
        } else if let Some(value) = arg.strip_prefix("--frames=") {
            args.frames = value
                .parse()
                .map_err(|_| format!("--frames needs a number, got {value:?}"))?;
        } else if let Some(value) = arg.strip_prefix("--warmup=") {
            args.warmup = value
                .parse()
                .map_err(|_| format!("--warmup needs a number, got {value:?}"))?;
        } else if let Some(value) = arg.strip_prefix("--start=") {
            args.start = value
                .parse()
                .map_err(|_| format!("--start needs seconds, got {value:?}"))?;
        } else if let Some(value) = arg.strip_prefix("--target=") {
            let (w, h) = value
                .split_once('x')
                .ok_or_else(|| format!("--target needs WxH, got {value:?}"))?;
            args.target = (
                w.parse()
                    .map_err(|_| format!("--target width is not a number: {value:?}"))?,
                h.parse()
                    .map_err(|_| format!("--target height is not a number: {value:?}"))?,
            );
        } else if let Some(value) = arg.strip_prefix("--") {
            return Err(format!("unknown flag --{value} (try --frames=180)"));
        } else {
            args.path = PathBuf::from(arg);
        }
    }
    if args.frames == 0 || args.target.0 == 0 || args.target.1 == 0 || !args.start.is_finite() {
        return Err("frames/target must be positive and start must be finite.".to_string());
    }
    Ok(args)
}

/// Generates the fixture with the recorder's encoder settings when absent.
fn ensure_source(path: &Path, args: &Args) -> Result<(), String> {
    if path.is_file() && !args.generate {
        return Ok(());
    }
    let seconds = args.start + (args.frames + args.warmup) as f64 / 60.0 + 2.0;
    eprintln!(
        "preview_bench: generating {} ({seconds:.1}s 1080p60, recorder settings)…",
        path.display()
    );
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=1920x1080:rate=60:duration={seconds:.2}"),
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-tune",
            "zerolatency",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "23",
            "-g",
            "60",
            path.to_string_lossy().as_ref(),
        ])
        .status()
        .map_err(|error| {
            format!(
                "could not run ffmpeg to generate {}: {error}",
                path.display()
            )
        })?;
    if !status.success() {
        return Err(format!(
            "ffmpeg failed to generate {} (exit {status}).",
            path.display()
        ));
    }
    Ok(())
}

/// [`FrameSource`] over one in-flight lease — the `CombinedSource` contract
/// (`preview/render.rs`) reduced to the single-asset bench case.
struct BenchSource {
    asset: AssetId,
    lease: Option<FrameLease>,
}

impl FrameSource for BenchSource {
    fn frame<'a>(&'a self, asset: &AssetId, _source_time: f64) -> Option<FrameRef<'a>> {
        if asset != &self.asset {
            return None;
        }
        let lease = self.lease.as_ref()?;
        match lease.pixels.as_ref() {
            FramePixels::Nv12 {
                width,
                height,
                y,
                uv,
            } => Some(FrameRef::nv12(y, uv, *width, *height)),
            FramePixels::Rgba8 {
                width,
                height,
                pixels,
            } => Some(FrameRef::rgba(pixels, *width, *height)),
        }
    }

    fn frame_key(&self, asset: &AssetId, _source_time: f64) -> Option<u64> {
        let lease = self.lease.as_ref()?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        asset.hash(&mut hasher);
        lease.timestamp.to_bits().hash(&mut hasher);
        let (width, height) = lease.size();
        width.hash(&mut hasher);
        height.hash(&mut hasher);
        Some(hasher.finish())
    }
}

/// Builds the effects-loaded project played by the bench.
fn bench_project(asset: &AssetId, duration: f64, start: f64, end: f64) -> Project {
    let mut words = Vec::new();
    let mut word_time = start;
    for text in ["preview", "playback", "benchmark", "sixty", "frames"] {
        let word_end = (word_time + 0.5).min(end);
        words.push(CaptionWord {
            text: text.to_string(),
            start: word_time,
            end: word_end,
        });
        word_time = word_end;
    }
    let mid = (start + end) * 0.5;
    let mut project = Project::blank(ProjectId::from("preview-bench"), "Preview bench");
    project.canvas.width = 1920;
    project.canvas.height = 1080;
    project.canvas.fps = 60.0;
    project.background.kind = BackgroundType::Gradient;
    project.background.from = "#1b2430".to_string();
    project.background.to = "#3a4a63".to_string();
    project.captions = vec![Caption {
        id: CaptionId::from("bench-caption"),
        start,
        end,
        text: "Preview playback benchmark sixty frames".to_string(),
        words,
        style: None,
        extra: Default::default(),
    }];
    project.keystrokes = Some(vec![KeystrokeChip {
        id: KeystrokeId::from("bench-keys"),
        start,
        end,
        text: "Ctrl+Shift+P".to_string(),
        kind: KeystrokeKind::Shortcut,
        keys: vec!["Ctrl".to_string(), "Shift".to_string(), "P".to_string()],
        modifiers: Default::default(),
        key_count: 3,
        extra: Default::default(),
    }]);
    project.blurs = Some(vec![BlurBlock {
        id: BlurBlockId::from("bench-blur"),
        start,
        duration: end - start,
        x: 0.28,
        y: 0.3,
        width: 0.34,
        height: 0.3,
        rotation: 0.0,
        strength: 1.0,
        feather: 0.08,
        radius: None,
        follow: Default::default(),
        fade: None,
        extra: Default::default(),
    }]);
    project.tracks = vec![Track {
        id: TrackId::from("track-screen"),
        kind: TrackKind::Video,
        name: "Screen".to_string(),
        muted: false,
        locked: false,
        clips: vec![Clip {
            id: ClipId::from("clip-screen"),
            name: "Screen".to_string(),
            kind: ClipKind::Screen,
            start: 0.0,
            duration,
            source_in: 0.0,
            media_id: Some(asset.clone()),
            transform: Transform {
                x: 0.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
                scale: 1.0,
                rotation: 0.0,
                opacity: 1.0,
                radius: 12.0,
            },
            keyframes: ClipKeyframes {
                scale: Some(vec![
                    Keyframe {
                        time: start,
                        value: 1.0,
                        easing: None,
                    },
                    Keyframe {
                        time: mid,
                        value: 1.6,
                        easing: None,
                    },
                    Keyframe {
                        time: end,
                        value: 1.0,
                        easing: None,
                    },
                ]),
                x: None,
                y: None,
            },
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: ClipEffects {
                cursor: true,
                motion_blur: 0.4,
                ..ClipEffects::default()
            },
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: Default::default(),
        }],
        extra: Default::default(),
    }];
    project
}

#[derive(Default)]
struct Samples {
    fetch_ms: Vec<f64>,
    scene_ms: Vec<f64>,
    gpu_ms: Vec<f64>,
    present_ms: Vec<f64>,
    total_ms: Vec<f64>,
    lag_ms: Vec<f64>,
    exact: usize,
    stale: usize,
    misses: usize,
    late_starts: usize,
    unique_ts: HashSet<i64>,
}

fn stats_line(label: &str, samples: &[f64]) -> String {
    if samples.is_empty() {
        return format!("STAGE {label:<10} n=0");
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    let pct = |p: f64| {
        let idx = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
        sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
    };
    format!(
        "STAGE {label:<10} n={:<4} mean={:>8.3}ms p50={:>8.3}ms p95={:>8.3}ms p99={:>8.3}ms max={:>8.3}ms",
        sorted.len(),
        mean,
        pct(50.0),
        pct(95.0),
        pct(99.0),
        sorted.last().copied().unwrap_or(0.0)
    )
}

fn run(args: &Args) -> Result<(), String> {
    ensure_source(&args.path, args)?;

    let engine = Arc::new(MediaEngine::new(MediaEngineOptions::default()));
    let (asset_id, meta) = engine
        .import(&args.path)
        .map_err(|error| format!("could not import {}: {error}", args.path.display()))?;
    let duration = meta.duration;
    let end = args.start + (args.frames + args.warmup) as f64 / 60.0;
    if end >= duration {
        return Err(format!(
            "{} is {duration:.2}s but the bench plays to {end:.2}s; delete it to regenerate a longer one.",
            args.path.display()
        ));
    }
    let project = bench_project(&asset_id, duration, args.start, end);

    let gpu = GpuContext::new()
        .or_else(|_| GpuContext::new_software())
        .map_err(|error| format!("no GPU adapter for the bench: {error}"))?;
    let (device, queue) = gpu.parts();
    let (target_w, target_h) = args.target;
    let target = OffscreenTarget::new(&device, target_w, target_h, wgpu::TextureFormat::Rgba8Unorm)
        .map_err(|error| error.to_string())?;
    let mut reader = TargetReader::new(&device, &target).map_err(|error| error.to_string())?;
    let mut compositor = Compositor::new(device.clone(), queue.clone());
    compositor
        .resize(target_w, target_h)
        .map_err(|error| error.to_string())?;
    let mut builder = SceneBuilder::new(1920, 1080);
    let mut source = BenchSource {
        asset: asset_id.clone(),
        lease: None,
    };
    let overlays = Overlays {
        captions: &project.captions,
        caption_theme: CaptionTheme::default(),
        keystrokes: project.keystrokes.as_deref().unwrap_or(&[]),
        keystroke_style: project.keystroke_style.as_ref(),
        blurs: project.blurs.as_deref().unwrap_or(&[]),
        canvas_width: 1920.0,
        canvas_height: 1080.0,
    };
    let viewport = Viewport {
        offset_x: 0.0,
        offset_y: 0.0,
        scale: f64::from(target_w) / 1920.0,
    };

    // Cold start: how long until the pump hands us the exact first frame?
    let cold_t0 = Instant::now();
    let mut cold_ms = f64::NAN;
    while cold_t0.elapsed() < Duration::from_secs(5) {
        match engine.preview_frame(&asset_id, args.start) {
            Ok(Some(lease)) if lease.exact => {
                cold_ms = cold_t0.elapsed().as_secs_f64() * 1000.0;
                break;
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(2)),
            Err(error) => return Err(format!("preview_frame failed cold: {error}")),
        }
    }

    let total_frames = args.warmup + args.frames;
    let loop_start = Instant::now();
    let mut samples = Samples::default();
    let mut checksum: u64 = 0;
    let mut measured_start: Option<Instant> = None;

    for i in 0..total_frames {
        let measured = i >= args.warmup;
        if measured && measured_start.is_none() {
            measured_start = Some(Instant::now());
        }
        let t = args.start + i as f64 / 60.0;
        let scheduled = loop_start + Duration::from_secs_f64(i as f64 / 60.0);
        let now = Instant::now();
        if scheduled > now {
            std::thread::sleep(scheduled - now);
        } else if measured && now.duration_since(scheduled).as_secs_f64() * 1000.0 > BUDGET_MS {
            samples.late_starts += 1;
        }

        // 1. Decode/fetch — non-blocking; the pump decodes ahead on its thread.
        let fetch_t0 = Instant::now();
        let fetched = engine
            .preview_frame(&asset_id, t)
            .map_err(|error| format!("preview_frame failed at {t:.3}s: {error}"))?;
        let fetch_ms = fetch_t0.elapsed().as_secs_f64() * 1000.0;
        if measured {
            samples.fetch_ms.push(fetch_ms);
            match fetched.as_ref() {
                Some(lease) if lease.exact => samples.exact += 1,
                Some(lease) => {
                    samples.stale += 1;
                    samples.lag_ms.push((t - lease.timestamp).max(0.0) * 1000.0);
                }
                None => samples.misses += 1,
            }
            if let Some(lease) = fetched.as_ref() {
                samples
                    .unique_ts
                    .insert((lease.timestamp * 1e6).round() as i64);
            }
        }
        source.lease = fetched;

        // 2. Scene build.
        let scene_t0 = Instant::now();
        let cursor = RenderCursor {
            x: 960.0 + 700.0 * (t * 0.7).sin(),
            y: 540.0 + 350.0 * (t * 0.9).cos(),
            visible: true,
            ..RenderCursor::default()
        };
        let scene = builder.build(&project, t, &BuildSceneOptions::default());
        let scene_ms = scene_t0.elapsed().as_secs_f64() * 1000.0;

        // 3. GPU upload + composite (NV12 planes → YUV pass → layer), submit.
        let gpu_t0 = Instant::now();
        let options = RenderOptions {
            viewport: Some(viewport),
            cursor: Some(&cursor),
            captions: true,
            keystrokes: true,
            overlays: Some(&overlays),
            fps: 60.0,
            ..RenderOptions::default()
        };
        compositor
            .render(scene, &source, &options, &target.render_target())
            .map_err(|error| format!("compositor failed at {t:.3}s: {error}"))?;
        let gpu_ms = gpu_t0.elapsed().as_secs_f64() * 1000.0;

        // 4. Present proxy — readback forces GPU completion (live path blits).
        let present_t0 = Instant::now();
        if args.readback {
            let pixels = reader.read(&device, &queue, &target);
            checksum = checksum.wrapping_add(u64::from(pixels.first().copied().unwrap_or(0)));
            checksum = checksum.wrapping_add(pixels.len() as u64);
        }
        let present_ms = present_t0.elapsed().as_secs_f64() * 1000.0;

        if measured {
            samples.scene_ms.push(scene_ms);
            samples.gpu_ms.push(gpu_ms);
            samples.present_ms.push(present_ms);
            samples
                .total_ms
                .push(fetch_ms + scene_ms + gpu_ms + present_ms);
        }
    }
    let wall_secs = measured_start.map_or_else(
        || loop_start.elapsed().as_secs_f64(),
        |start| start.elapsed().as_secs_f64(),
    );

    let dropped = samples
        .total_ms
        .iter()
        .filter(|ms| **ms > BUDGET_MS)
        .count();
    let mean_total = if samples.total_ms.is_empty() {
        0.0
    } else {
        samples.total_ms.iter().sum::<f64>() / samples.total_ms.len() as f64
    };
    let work_fps = if mean_total > 0.0 {
        1000.0 / mean_total
    } else {
        0.0
    };
    let wall_fps = if wall_secs > 0.0 && args.frames > 0 {
        args.frames as f64 / wall_secs
    } else {
        0.0
    };

    println!(
        "BENCH_META source={} {}x{}@{:.0}fps dur={:.2}s target={}x{} readback={} gpu={} budget_ms={BUDGET_MS:.2}",
        args.path.display(),
        meta.width,
        meta.height,
        meta.fps.unwrap_or(0.0),
        duration,
        target_w,
        target_h,
        args.readback,
        gpu.summary
    );
    println!("COLD first_exact_frame_ms={cold_ms:.3}");
    println!("{}", stats_line("fetch", &samples.fetch_ms));
    println!("{}", stats_line("scene", &samples.scene_ms));
    println!("{}", stats_line("gpu", &samples.gpu_ms));
    println!("{}", stats_line("present", &samples.present_ms));
    println!("{}", stats_line("TOTAL", &samples.total_ms));
    println!("{}", stats_line("lag", &samples.lag_ms));
    println!(
        "SUMMARY frames={} warmup={} dropped_over_budget={} late_starts={} exact={} stale={} none={} unique_ts={} mean_total_ms={mean_total:.3} work_fps={work_fps:.2} paced_wall_fps={wall_fps:.2} wall_secs={wall_secs:.3} checksum={checksum}",
        samples.total_ms.len(),
        args.warmup,
        dropped,
        samples.late_starts,
        samples.exact,
        samples.stale,
        samples.misses,
        samples.unique_ts.len()
    );
    Ok(())
}

fn main() -> ExitCode {
    match parse_args().and_then(|args| run(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("preview_bench: {error}");
            ExitCode::FAILURE
        }
    }
}
