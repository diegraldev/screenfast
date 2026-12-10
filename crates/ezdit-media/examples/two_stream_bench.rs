//! Two-stream preview benchmark: screen + webcam through one shared engine.
//!
//! Drives `MediaEngine::preview_frame` for two assets at once over a paced
//! 60 fps loop — the exact call pattern `CombinedSource::prepare` uses in the
//! live preview (one non-blocking call per visible layer per display frame,
//! each with its own timeline-to-source offset). Three phases:
//!
//! 1. **Continuous** playback (default 300 frames / 5 s). A healthy engine
//!    performs *zero* decoder seeks here: the pump decodes sequentially ahead
//!    of the playhead and the shared frame cache serves every frame exact.
//! 2. **Pause → seek back (−2.5 s) → resume**: measures the wall time from the
//!    seek-back to the first *exact* frame on **both** streams, then 180
//!    frames of resumed continuous playback.
//! 3. **Rapid scrub**: alternating ±2.5 s jumps, 10 frames each.
//!
//! Per stream and phase it reports `preview_frame` latency
//! (mean/p50/p95/p99/max), exact/stale/none counts, unique timestamps served,
//! the longest stale run (frames shown frozen), and two seek proxies the
//! public API allows: a served timestamp moving *backwards* while the
//! playhead only moved forward, and a timestamp being re-served after the
//! playhead already advanced past its span (the decoder went back for it).
//! Cache occupancy is sampled through `frame_stats` throughout.
//!
//! # Usage
//!
//! ```text
//! cargo run --release -p ezdit-media --example two_stream_bench --
//!   [--screen=PATH] [--webcam=PATH] [--generate]
//!   [--frames=300] [--resume-frames=180] [--start=3.0]
//!   [--screen-offset=0.162] [--webcam-offset=1.024]
//!   [--cache-bytes=N] [--cache-entries=N] [--lookahead=N]
//! ```
//!
//! Defaults point at the real take this benchmark was written against
//! (`rec-1a25d9f5b8e`, screen placed at timeline 0.162 s, webcam at 1.024 s).
//! Missing files are generated with `ffmpeg` at the recorder's settings
//! (libx264 `veryfast`, `zerolatency`, yuv420p, GOP = 1 s): 1920×1080@60 for
//! the screen, 1280×720@30 for the webcam.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ezdit_core::AssetId;
use ezdit_media::{MediaEngine, MediaEngineOptions};

const DISPLAY_FPS: f64 = 60.0;
const DEFAULT_SCREEN: &str = "/home/diegral/.local/share/ezdit/projects/Untitled project.ezdit/media/rec-1a25d9f5b8e-0000-screen.mp4";
const DEFAULT_WEBCAM: &str = "/home/diegral/.local/share/ezdit/projects/Untitled project.ezdit/media/rec-1a25d9f5b8e-0000-webcam.mp4";
const GENERATED_SCREEN: &str = "/tmp/opencode/two-stream-screen-1080p60.mp4";
const GENERATED_WEBCAM: &str = "/tmp/opencode/two-stream-webcam-720p30.mp4";

#[derive(Debug)]
struct Args {
    screen: PathBuf,
    webcam: PathBuf,
    generate: bool,
    frames: usize,
    resume_frames: usize,
    start: f64,
    screen_offset: f64,
    webcam_offset: f64,
    cache_bytes: Option<usize>,
    cache_entries: Option<usize>,
    lookahead: Option<usize>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        screen: PathBuf::from(DEFAULT_SCREEN),
        webcam: PathBuf::from(DEFAULT_WEBCAM),
        generate: false,
        frames: 300,
        resume_frames: 180,
        start: 3.0,
        screen_offset: 0.162,
        webcam_offset: 1.024,
        cache_bytes: None,
        cache_entries: None,
        lookahead: None,
    };
    for arg in std::env::args().skip(1) {
        if arg == "--generate" {
            args.generate = true;
        } else if let Some(value) = arg.strip_prefix("--screen=") {
            args.screen = PathBuf::from(value);
        } else if let Some(value) = arg.strip_prefix("--webcam=") {
            args.webcam = PathBuf::from(value);
        } else if let Some(value) = arg.strip_prefix("--frames=") {
            args.frames = parse_usize(value)?;
        } else if let Some(value) = arg.strip_prefix("--resume-frames=") {
            args.resume_frames = parse_usize(value)?;
        } else if let Some(value) = arg.strip_prefix("--start=") {
            args.start = parse_seconds("--start", value)?;
        } else if let Some(value) = arg.strip_prefix("--screen-offset=") {
            args.screen_offset = parse_seconds("--screen-offset", value)?;
        } else if let Some(value) = arg.strip_prefix("--webcam-offset=") {
            args.webcam_offset = parse_seconds("--webcam-offset", value)?;
        } else if let Some(value) = arg.strip_prefix("--cache-bytes=") {
            args.cache_bytes = Some(parse_usize(value)?);
        } else if let Some(value) = arg.strip_prefix("--cache-entries=") {
            args.cache_entries = Some(parse_usize(value)?);
        } else if let Some(value) = arg.strip_prefix("--lookahead=") {
            args.lookahead = Some(parse_usize(value)?);
        } else if let Some(value) = arg.strip_prefix("--") {
            return Err(format!("unknown flag --{value}"));
        } else {
            return Err(format!(
                "unexpected argument {arg:?} (use --screen=/--webcam=)"
            ));
        }
    }
    if args.frames == 0 || args.resume_frames == 0 {
        return Err("--frames and --resume-frames must be positive.".to_string());
    }
    if args.screen_offset < 0.0 || args.webcam_offset < 0.0 {
        return Err("offsets must be >= 0.".to_string());
    }
    // The seek-back phase jumps 2.5 s and must stay >= 0.5 s into both sources.
    let seek_target = args.start + args.frames as f64 / DISPLAY_FPS - 2.5;
    if seek_target - args.webcam_offset < 0.5 || seek_target - args.screen_offset < 0.5 {
        return Err(format!(
            "seek-back target {seek_target:.2}s is too close to the start for the offsets; raise --start."
        ));
    }
    Ok(args)
}

fn parse_usize(value: &str) -> Result<usize, String> {
    value
        .parse()
        .map_err(|_| format!("expected a number, got {value:?}"))
}

fn parse_seconds(flag: &str, value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("{flag} needs seconds, got {value:?}"))?;
    if !parsed.is_finite() {
        return Err(format!("{flag} needs finite seconds, got {value:?}"));
    }
    Ok(parsed)
}

/// Generates one synthetic fixture with the recorder's encoder settings.
fn generate(path: &Path, size: &str, rate: u32, seconds: f64) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    eprintln!(
        "two_stream_bench: generating {path} ({size}@{rate}, {seconds:.0}s)…",
        path = path.display()
    );
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={size}:rate={rate}:duration={seconds:.2}"),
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
            &rate.to_string(),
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

fn ensure_source(
    path: &Path,
    generated: &str,
    size: &str,
    rate: u32,
    seconds: f64,
    force: bool,
) -> Result<PathBuf, String> {
    if path.is_file() && !force {
        return Ok(path.to_path_buf());
    }
    let target = if path == Path::new(DEFAULT_SCREEN) || path == Path::new(DEFAULT_WEBCAM) {
        if path.is_file() {
            generate(path, size, rate, seconds)?;
            return Ok(path.to_path_buf());
        }
        PathBuf::from(generated)
    } else {
        path.to_path_buf()
    };
    if !target.is_file() || force {
        generate(&target, size, rate, seconds)?;
    }
    Ok(target)
}

#[derive(Default)]
struct StreamStats {
    latencies_ms: Vec<f64>,
    lag_ms: Vec<f64>,
    exact: usize,
    stale: usize,
    none: usize,
    unique_ts: HashSet<i64>,
    served_ts: HashSet<i64>,
    backward: usize,
    reserve_after_advance: usize,
    stale_run: usize,
    max_stale_run: usize,
    last_ts: Option<f64>,
}

impl StreamStats {
    fn record(
        &mut self,
        source_time: f64,
        latency_ms: f64,
        lease: Option<(f64, f64, bool)>,
        playhead_step: f64,
    ) {
        self.latencies_ms.push(latency_ms);
        match lease {
            Some((timestamp, duration, true)) => {
                self.exact += 1;
                self.stale_run = 0;
                self.observe(timestamp, duration, source_time, playhead_step);
            }
            Some((timestamp, duration, false)) => {
                self.stale += 1;
                self.stale_run += 1;
                self.max_stale_run = self.max_stale_run.max(self.stale_run);
                self.lag_ms
                    .push((source_time - timestamp).max(0.0) * 1000.0);
                self.observe(timestamp, duration, source_time, playhead_step);
            }
            None => {
                self.none += 1;
                self.stale_run += 1;
                self.max_stale_run = self.max_stale_run.max(self.stale_run);
            }
        }
    }

    fn observe(&mut self, timestamp: f64, duration: f64, source_time: f64, playhead_step: f64) {
        let key = (timestamp * 1e6).round() as i64;
        self.unique_ts.insert(key);
        if let Some(previous) = self.last_ts
            && timestamp < previous - 1e-6
            && playhead_step > -1e-9
        {
            self.backward += 1;
        }
        // Re-served after the playhead already advanced past this frame's span:
        // the pump had to go back and decode it again (a seek in all but name).
        if self.served_ts.contains(&key)
            && self
                .last_ts
                .is_some_and(|previous| (previous - timestamp).abs() > 1e-6)
            && source_time > timestamp + duration + duration.max(1e-3)
        {
            self.reserve_after_advance += 1;
        }
        self.served_ts.insert(key);
        self.last_ts = Some(timestamp);
    }

    fn reset() -> Self {
        Self::default()
    }
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[index.saturating_sub(1).min(sorted.len() - 1)]
}

fn stats_line(label: &str, name: &str, stats: &StreamStats) -> String {
    let mut sorted = stats.latencies_ms.clone();
    sorted.sort_by(f64::total_cmp);
    let mean = if sorted.is_empty() {
        0.0
    } else {
        sorted.iter().sum::<f64>() / sorted.len() as f64
    };
    let mut lags = stats.lag_ms.clone();
    lags.sort_by(f64::total_cmp);
    format!(
        "PHASE {label} {name}: n={} lat_mean={mean:.3}ms lat_p50={:.3}ms lat_p95={:.3}ms lat_p99={:.3}ms lat_max={:.3}ms lag_p95={:.1}ms exact={} stale={} none={} unique_ts={} backward={} reserve={} max_stale_run={}",
        stats.latencies_ms.len(),
        pct(&sorted, 50.0),
        pct(&sorted, 95.0),
        pct(&sorted, 99.0),
        sorted.last().copied().unwrap_or(0.0),
        pct(&lags, 95.0),
        stats.exact,
        stats.stale,
        stats.none,
        stats.unique_ts.len(),
        stats.backward,
        stats.reserve_after_advance,
        stats.max_stale_run,
    )
}

struct Stream {
    name: &'static str,
    asset: AssetId,
    offset: f64,
    stats: StreamStats,
}

impl Stream {
    fn source_time(&self, timeline: f64) -> f64 {
        (timeline - self.offset).max(0.0)
    }

    fn call(
        &mut self,
        engine: &MediaEngine,
        timeline: f64,
        previous_timeline: f64,
    ) -> Option<(f64, f64, bool)> {
        let source_time = self.source_time(timeline);
        let started = Instant::now();
        let lease = engine
            .preview_frame(&self.asset, source_time)
            .ok()
            .flatten();
        let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
        let observed = lease
            .as_ref()
            .map(|frame| (frame.timestamp, frame.duration, frame.exact));
        self.stats.record(
            source_time,
            latency_ms,
            observed,
            timeline - previous_timeline,
        );
        observed
    }
}

fn pace(schedule_start: Instant, index: usize) {
    let scheduled = schedule_start + Duration::from_secs_f64(index as f64 / DISPLAY_FPS);
    let now = Instant::now();
    if scheduled > now {
        std::thread::sleep(scheduled - now);
    }
}

/// Polls both streams at a fixed timeline until both serve an exact frame.
fn await_exact_both(
    engine: &MediaEngine,
    streams: &mut [Stream],
    timeline: f64,
    timeout: Duration,
) -> (Option<f64>, Option<f64>, usize) {
    let started = Instant::now();
    let mut exact_at: [Option<f64>; 2] = [None, None];
    let mut calls = 0usize;
    while started.elapsed() < timeout {
        for (index, stream) in streams.iter_mut().enumerate() {
            let source_time = stream.source_time(timeline);
            let lease = engine
                .preview_frame(&stream.asset, source_time)
                .ok()
                .flatten();
            calls += 1;
            if exact_at[index].is_none() && lease.as_ref().is_some_and(|frame| frame.exact) {
                exact_at[index] = Some(started.elapsed().as_secs_f64() * 1000.0);
            }
        }
        if exact_at.iter().all(Option::is_some) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    (exact_at[0], exact_at[1], calls)
}

fn run(args: &Args) -> Result<(), String> {
    let seconds = args.start + (args.frames + args.resume_frames) as f64 / DISPLAY_FPS + 10.0;
    let screen_path = ensure_source(
        &args.screen,
        GENERATED_SCREEN,
        "1920x1080",
        60,
        seconds,
        args.generate,
    )?;
    let webcam_path = ensure_source(
        &args.webcam,
        GENERATED_WEBCAM,
        "1280x720",
        30,
        seconds,
        args.generate,
    )?;

    let defaults = MediaEngineOptions::default();
    let options = MediaEngineOptions {
        max_frame_bytes: args.cache_bytes.unwrap_or(defaults.max_frame_bytes),
        max_frame_entries: args.cache_entries.unwrap_or(defaults.max_frame_entries),
        look_ahead_frames: args.lookahead.unwrap_or(defaults.look_ahead_frames),
    };
    let engine = Arc::new(MediaEngine::new(options));
    let (screen_asset, screen_meta) = engine
        .import(&screen_path)
        .map_err(|error| format!("could not import {}: {error}", screen_path.display()))?;
    let (webcam_asset, webcam_meta) = engine
        .import(&webcam_path)
        .map_err(|error| format!("could not import {}: {error}", webcam_path.display()))?;

    println!(
        "BENCH_META screen={} {}x{} fps={:.2} dur={:.2}s offset={:.3} | webcam={} {}x{} fps={:.2} dur={:.2}s offset={:.3} | cache_bytes={} cache_entries={} lookahead={}",
        screen_path.display(),
        screen_meta.width,
        screen_meta.height,
        screen_meta.fps.unwrap_or(0.0),
        screen_meta.duration,
        args.screen_offset,
        webcam_path.display(),
        webcam_meta.width,
        webcam_meta.height,
        webcam_meta.fps.unwrap_or(0.0),
        webcam_meta.duration,
        args.webcam_offset,
        options.max_frame_bytes,
        options.max_frame_entries,
        options.look_ahead_frames,
    );

    let mut streams = [
        Stream {
            name: "screen",
            asset: screen_asset,
            offset: args.screen_offset,
            stats: StreamStats::default(),
        },
        Stream {
            name: "webcam",
            asset: webcam_asset,
            offset: args.webcam_offset,
            stats: StreamStats::default(),
        },
    ];

    // Cold start per stream: time to the first exact frame at the start line.
    for stream in &streams {
        let started = Instant::now();
        let mut found = None;
        while started.elapsed() < Duration::from_secs(10) {
            let source_time = stream.source_time(args.start);
            let asset = stream.asset.clone();
            match engine.preview_frame(&asset, source_time) {
                Ok(Some(lease)) if lease.exact => {
                    found = Some(started.elapsed().as_secs_f64() * 1000.0);
                    break;
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(2)),
                Err(error) => return Err(format!("preview_frame cold failed: {error}")),
            }
        }
        println!(
            "COLD {} first_frame_ms={:.3}",
            stream.name,
            found.unwrap_or(f64::NAN)
        );
    }

    let mut cache_samples: Vec<(usize, usize)> = Vec::new();
    let sample_cache = |engine: &MediaEngine, cache_samples: &mut Vec<(usize, usize)>| {
        cache_samples.push(engine.frame_stats());
    };

    // Phase 1: continuous playback.
    let phase_start = Instant::now();
    let mut previous = args.start;
    for i in 0..args.frames {
        pace(phase_start, i);
        let timeline = args.start + i as f64 / DISPLAY_FPS;
        for stream in &mut streams {
            stream.call(&engine, timeline, previous);
        }
        previous = timeline;
        if i % 60 == 0 {
            sample_cache(&engine, &mut cache_samples);
        }
    }
    sample_cache(&engine, &mut cache_samples);
    for stream in &streams {
        println!("{}", stats_line("continuous", stream.name, &stream.stats));
    }

    // Phase 2a: pause at the end, seek back 2.5 s, measure first-exact on both.
    let end_timeline = args.start + args.frames as f64 / DISPLAY_FPS;
    let seek_target = end_timeline - 2.5;
    for stream in &mut streams {
        stream.stats = StreamStats::reset();
    }
    let (screen_ms, webcam_ms, polls) =
        await_exact_both(&engine, &mut streams, seek_target, Duration::from_secs(10));
    let both_ms = match (screen_ms, webcam_ms) {
        (Some(a), Some(b)) => Some(a.max(b)),
        _ => None,
    };
    println!(
        "SEEKBACK first_exact screen_ms={} webcam_ms={} both_ms={} polls={polls}",
        screen_ms.map_or_else(|| "timeout".to_string(), |value| format!("{value:.3}")),
        webcam_ms.map_or_else(|| "timeout".to_string(), |value| format!("{value:.3}")),
        both_ms.map_or_else(|| "timeout".to_string(), |value| format!("{value:.3}")),
    );

    // Phase 2b: resumed continuous playback from the seek target.
    for stream in &mut streams {
        stream.stats = StreamStats::reset();
    }
    let resume_start = Instant::now();
    let mut previous = seek_target;
    for i in 0..args.resume_frames {
        pace(resume_start, i);
        let timeline = seek_target + i as f64 / DISPLAY_FPS;
        for stream in &mut streams {
            stream.call(&engine, timeline, previous);
        }
        previous = timeline;
        if i % 60 == 0 {
            sample_cache(&engine, &mut cache_samples);
        }
    }
    sample_cache(&engine, &mut cache_samples);
    for stream in &streams {
        println!("{}", stats_line("resume", stream.name, &stream.stats));
    }

    // Phase 3: rapid scrub, alternating ±2.5 s jumps.
    let mut scrub_exact_ms: Vec<f64> = Vec::new();
    let mut scrub_timeouts = 0usize;
    let jump_base = (seek_target + args.resume_frames as f64 / DISPLAY_FPS).min(end_timeline);
    for jump in 0..12 {
        let high = jump % 2 == 0;
        let target = if high {
            (jump_base - 2.5).max(args.webcam_offset + 0.5)
        } else {
            jump_base
        };
        let (first, second, _) =
            await_exact_both(&engine, &mut streams, target, Duration::from_secs(2));
        match (first, second) {
            (Some(a), Some(b)) => scrub_exact_ms.push(a.max(b)),
            _ => scrub_timeouts += 1,
        }
        let scrub_start = Instant::now();
        for i in 0..10 {
            pace(scrub_start, i);
            let timeline = target + i as f64 / DISPLAY_FPS;
            for stream in &mut streams {
                stream.call(&engine, timeline, target);
            }
        }
    }
    sample_cache(&engine, &mut cache_samples);
    scrub_exact_ms.sort_by(f64::total_cmp);
    println!(
        "SCRUB jumps=12 timeouts={scrub_timeouts} first_exact_both_ms mean={:.3} p95={:.3} max={:.3}",
        if scrub_exact_ms.is_empty() {
            0.0
        } else {
            scrub_exact_ms.iter().sum::<f64>() / scrub_exact_ms.len() as f64
        },
        pct(&scrub_exact_ms, 95.0),
        scrub_exact_ms.last().copied().unwrap_or(0.0),
    );
    for stream in &streams {
        println!("{}", stats_line("scrub_tail", stream.name, &stream.stats));
    }

    if cache_samples.is_empty() {
        println!("CACHE samples=0");
    } else {
        let entries: Vec<f64> = cache_samples.iter().map(|(len, _)| *len as f64).collect();
        let bytes: Vec<f64> = cache_samples
            .iter()
            .map(|(_, bytes)| *bytes as f64)
            .collect();
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        println!(
            "CACHE samples={} entries_min={} entries_mean={:.1} entries_max={} bytes_min_mib={:.1} bytes_mean_mib={:.1} bytes_max_mib={:.1} final={:?}",
            cache_samples.len(),
            entries.iter().copied().fold(f64::INFINITY, f64::min) as usize,
            mean(&entries),
            entries.iter().copied().fold(0.0, f64::max) as usize,
            bytes.iter().copied().fold(f64::INFINITY, f64::min) / 1048576.0,
            mean(&bytes) / 1048576.0,
            bytes.iter().copied().fold(0.0, f64::max) / 1048576.0,
            engine.frame_stats(),
        );
    }
    println!("SUMMARY done");
    Ok(())
}

fn main() -> ExitCode {
    match parse_args().and_then(|args| run(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("two_stream_bench: {error}");
            ExitCode::FAILURE
        }
    }
}
