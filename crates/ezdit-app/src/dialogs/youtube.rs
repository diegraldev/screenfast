//! Import a YouTube video or its audio track as project media.
//!
//! This module is presentational plus pure helpers: [`validate_youtube_url`] and
//! [`build_yt_dlp_args`] are shared by the dialog, the background worker in
//! [`crate::work`] and the `screenfast media youtube` CLI command, so all three build
//! exactly the same `yt-dlp` invocation. The download itself never runs here — the app
//! spawns it on a worker thread from [`Msg::Import`] and drives [`YoutubeState::tick`],
//! [`YoutubeState::complete`] and [`YoutubeState::fail`] from the worker events.

use std::collections::HashMap;
use std::path::Path;

use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, Transition, col, el, row, text};

use crate::theme::palette;
use crate::ui::{self, Size, Variant};

use super::common::{self, keyed};

/// What to download from the video page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Best video merged with best audio, as an MP4.
    #[default]
    Video,
    /// Best audio only, extracted to M4A.
    Audio,
}

impl Mode {
    /// Stable slug for CLI values, JSON and element keys.
    #[must_use]
    pub fn slug(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }

    /// Labels for the mode tiles.
    #[must_use]
    pub fn tile_title(self) -> &'static str {
        match self {
            Self::Video => "Video (Max quality)",
            Self::Audio => "Audio (Max quality)",
        }
    }

    /// Subtitle for the mode tiles.
    #[must_use]
    pub fn tile_subtitle(self) -> &'static str {
        match self {
            Self::Video => "Best video + audio · MP4",
            Self::Audio => "Best audio · M4A",
        }
    }
}

/// The `yt-dlp` stage a progress update belongs to, shown as the floating
/// card's title line so a long download reads as steps, not a frozen bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    /// Resolving the page and picking formats (`[youtube]`/`[info]` lines).
    #[default]
    FetchingInfo,
    /// A video stream is downloading.
    DownloadingVideo,
    /// An audio stream is downloading (or the whole audio-only download).
    DownloadingAudio,
    /// A stream of unknown kind is downloading.
    Downloading,
    /// Video and audio are being merged (`[Merger]`).
    Merging,
    /// Audio is being extracted to M4A (`[ExtractAudio]`).
    ExtractingAudio,
    /// The file landed and is being probed/registered with the media engine.
    Importing,
}

impl Stage {
    /// Human label ending in an ellipsis, ready for the card.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::FetchingInfo => "Fetching info…",
            Self::DownloadingVideo => "Downloading video…",
            Self::DownloadingAudio => "Downloading audio…",
            Self::Downloading => "Downloading…",
            Self::Merging => "Merging video and audio…",
            Self::ExtractingAudio => "Extracting audio…",
            Self::Importing => "Importing…",
        }
    }
}

/// One coalesced progress snapshot from the download worker: the *overall*
/// ratio (segment-aware, monotonic) plus the live stage/speed/ETA/sizes of
/// the stream currently downloading. Produced by [`YoutubeProgressTracker`]
/// in the worker and rendered by both the dialog body and the floating card.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressUpdate {
    /// Overall completed fraction (`0..=1`); downloads span `0..0.9` so the
    /// merging/importing tail stays visible instead of pinning at 100%.
    pub ratio: Option<f64>,
    /// Current stage.
    pub stage: Stage,
    /// Stage label (kept in sync with `stage.label()` by the tracker).
    pub message: String,
    /// Download speed in bytes per second, when `yt-dlp` reports one.
    pub speed_bps: Option<f64>,
    /// Estimated seconds for the whole download to finish.
    pub eta_seconds: Option<f64>,
    /// Bytes downloaded across the streams seen so far.
    pub downloaded_bytes: Option<u64>,
    /// Bytes expected across the streams seen so far.
    pub total_bytes: Option<u64>,
}

impl ProgressUpdate {
    fn new(stage: Stage) -> Self {
        Self {
            ratio: None,
            stage,
            message: stage.label().to_owned(),
            speed_bps: None,
            eta_seconds: None,
            downloaded_bytes: None,
            total_bytes: None,
        }
    }
}

/// Whether `next` is worth sending to the UI after `prev` was sent
/// `secs_since` seconds ago: immediately on a stage change or a half-percent
/// step, otherwise at most four times a second. This is the coalescing that
/// keeps the floating card silky without rebuilding the shell per line of
/// `yt-dlp` output (which can arrive many times a second on fast links).
#[must_use]
pub fn should_emit_progress(prev: &ProgressUpdate, next: &ProgressUpdate, secs_since: f64) -> bool {
    if prev.stage != next.stage || prev.message != next.message {
        return true;
    }
    let stepped = match (prev.ratio, next.ratio) {
        (None, Some(_)) => true,
        (Some(a), Some(b)) => (b - a).abs() >= 0.005,
        _ => false,
    };
    if stepped {
        // Still cap the rebuild rate at ~25 Hz for very fast downloads.
        return secs_since >= 0.04
            || (next.ratio.unwrap_or(0.0) - prev.ratio.unwrap_or(0.0)).abs() >= 0.02;
    }
    secs_since >= 0.25 && prev != next
}

/// Which stage the card is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    /// Paste a URL and pick a mode.
    #[default]
    Setup,
    /// `yt-dlp` is downloading on a worker thread.
    Downloading,
    /// The file landed in the project and the dialog is about to close.
    Done,
    /// The download (or `yt-dlp` itself) failed.
    Error,
}

/// Everything the YouTube card reads.
pub struct YoutubeState {
    /// Whether the card is mounted.
    pub open: bool,
    /// Current stage.
    pub phase: Phase,
    /// The editable URL field.
    pub url: TextEdit,
    /// Video or audio mode.
    pub mode: Mode,
    /// Inline validation or download error.
    pub error: Option<String>,
    /// Download progress fraction, when `yt-dlp` reports one.
    pub progress: Option<f64>,
    /// Current worker status line.
    pub message: String,
    /// Current `yt-dlp` stage (fetching, downloading, merging, …).
    pub stage: Stage,
    /// Live download speed in bytes per second.
    pub speed_bps: Option<f64>,
    /// Estimated seconds remaining for the whole download.
    pub eta_seconds: Option<f64>,
    /// Bytes downloaded across the streams seen so far.
    pub downloaded_bytes: Option<u64>,
    /// Bytes expected across the streams seen so far.
    pub total_bytes: Option<u64>,
}

impl Default for YoutubeState {
    fn default() -> Self {
        Self::new()
    }
}

impl YoutubeState {
    /// A fresh, closed card.
    #[must_use]
    pub fn new() -> Self {
        Self {
            open: false,
            phase: Phase::Setup,
            url: TextEdit::new(""),
            mode: Mode::Video,
            error: None,
            progress: None,
            message: String::from("Downloading…"),
            stage: Stage::FetchingInfo,
            speed_bps: None,
            eta_seconds: None,
            downloaded_bytes: None,
            total_bytes: None,
        }
    }

    /// Opens the card on a clean setup form.
    pub fn open(&mut self) {
        self.open = true;
        self.reset();
    }

    /// Returns to setup with an empty URL.
    pub fn reset(&mut self) {
        self.phase = Phase::Setup;
        self.url = TextEdit::new("");
        self.mode = Mode::Video;
        self.error = None;
        self.progress = None;
        self.message = String::from("Downloading…");
        self.stage = Stage::FetchingInfo;
        self.speed_bps = None;
        self.eta_seconds = None;
        self.downloaded_bytes = None;
        self.total_bytes = None;
    }

    /// Whether the non-modal floating card should be on screen: while a
    /// download runs in the background, and after a failure (so the retry
    /// stays reachable after the error toast fades). A finished download
    /// hides the card; the import toast confirms it instead.
    #[must_use]
    pub fn floating_visible(&self) -> bool {
        // Only while the modal is closed: with it open, the card would sit
        // unreachable behind the dialog scrim duplicating its body.
        !self.open && matches!(self.phase, Phase::Downloading | Phase::Error)
    }

    /// One-line live detail for the progress cards: speed, sizes and ETA,
    /// whichever pieces the last worker update carried.
    #[must_use]
    pub fn detail_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let (Some(downloaded), Some(total)) = (self.downloaded_bytes, self.total_bytes) {
            parts.push(format!(
                "{} / {}",
                super::common::bytes(downloaded),
                super::common::bytes(total)
            ));
        }
        if let Some(speed) = self.speed_bps.filter(|speed| *speed > 0.0) {
            parts.push(format_speed(speed));
        }
        if self.phase == Phase::Downloading {
            parts.push(super::common::eta(self.eta_seconds));
        }
        parts.join(" · ")
    }

    /// Validates the URL field and, when it is a YouTube link, enters the downloading
    /// stage and returns the normalized URL and mode for the worker. An invalid URL
    /// keeps the setup stage and records the reason in [`Self::error`].
    pub fn try_start(&mut self) -> Option<(String, Mode)> {
        match validate_youtube_url(&self.url.text) {
            Ok(url) => {
                self.phase = Phase::Downloading;
                self.error = None;
                self.progress = None;
                self.stage = Stage::FetchingInfo;
                self.message = Stage::FetchingInfo.label().to_owned();
                self.speed_bps = None;
                self.eta_seconds = None;
                self.downloaded_bytes = None;
                self.total_bytes = None;
                Some((url, self.mode))
            }
            Err(reason) => {
                self.phase = Phase::Setup;
                self.error = Some(reason);
                None
            }
        }
    }

    /// Records download progress from the worker.
    pub fn tick(&mut self, ratio: Option<f64>, message: impl Into<String>) {
        if self.phase == Phase::Downloading {
            self.progress = ratio.map(|value| value.clamp(0.0, 1.0));
            let message = message.into();
            if !message.is_empty() {
                self.message = message;
            }
        }
    }

    /// Records one structured worker update. The ratio never moves backwards
    /// within a download, so a second stream starting at 0% (video mode
    /// downloads video and audio as separate files) cannot make the bar jump
    /// back even if an update arrives out of order.
    pub fn tick_progress(&mut self, update: &ProgressUpdate) {
        if self.phase != Phase::Downloading {
            return;
        }
        self.stage = update.stage;
        if !update.message.is_empty() {
            self.message.clone_from(&update.message);
        }
        if let Some(ratio) = update.ratio {
            let ratio = ratio.clamp(0.0, 1.0);
            self.progress = Some(match self.progress {
                Some(previous) => previous.max(ratio),
                None => ratio,
            });
        }
        if update.speed_bps.is_some() {
            self.speed_bps = update.speed_bps;
        }
        if update.eta_seconds.is_some() {
            self.eta_seconds = update.eta_seconds;
        }
        if update.downloaded_bytes.is_some() {
            self.downloaded_bytes = update.downloaded_bytes;
        }
        if update.total_bytes.is_some() {
            self.total_bytes = update.total_bytes;
        }
    }

    /// Marks the download finished (the app closes the card right after).
    pub fn complete(&mut self) {
        self.phase = Phase::Done;
        self.progress = Some(1.0);
        self.stage = Stage::Importing;
        self.speed_bps = None;
        self.eta_seconds = None;
        self.error = None;
    }

    /// Fails the download with a user-readable reason. The URL and mode are
    /// kept so the floating card's retry (and the dialog's) can restart the
    /// same download without re-pasting.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.phase = Phase::Error;
        self.speed_bps = None;
        self.eta_seconds = None;
    }

    /// Applies local UI messages. The app handles [`Msg::Import`] itself (it spawns the
    /// worker); in standalone tests this mirrors that via [`Self::try_start`].
    pub fn apply(&mut self, msg: Msg) {
        match msg {
            Msg::SelectMode(mode) => {
                if self.phase == Phase::Setup || self.phase == Phase::Error {
                    self.mode = mode;
                    self.error = None;
                }
            }
            Msg::Import => {
                let _ = self.try_start();
            }
            Msg::Cancel | Msg::Dismiss => self.reset(),
        }
    }

    fn title(&self) -> &'static str {
        match self.phase {
            Phase::Setup => "Import from YouTube",
            Phase::Downloading => "Importing from YouTube",
            Phase::Done => "YouTube import ready",
            Phase::Error => "YouTube import failed",
        }
    }
}

/// User intent from the YouTube card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Msg {
    /// Start the download with the current URL and mode.
    Import,
    /// Close the card (or cancel the running download).
    Cancel,
    /// Dismiss the floating card after a failure, back to a clean setup.
    Dismiss,
    /// Pick the video or audio mode tile.
    SelectMode(Mode),
}

/// The `yt-dlp` program resolved from `PATH`.
#[must_use]
pub fn yt_dlp_program() -> &'static str {
    "yt-dlp"
}

const YOUTUBE_HOSTS: &[&str] = &[
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
    "www.youtu.be",
];

fn valid_video_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
}

fn invalid_link() -> String {
    "That does not look like a YouTube video link. Paste a youtube.com/watch, \
     youtube.com/shorts or youtu.be link and try again."
        .to_owned()
}

/// Validates a pasted YouTube URL and returns the normalized form to hand to `yt-dlp`.
///
/// Accepts `youtube.com/watch?v=…` (including `www.`, `m.` and `music.` hosts),
/// `youtube.com/shorts/…`, `youtube.com/live/…`, `youtube.com/embed/…` and `youtu.be/…`,
/// with or without an `http(s)://` scheme. Anything else — another host, a playlist or
/// channel page, credentials in the authority, whitespace, or a leading `-` that could be
/// mistaken for a flag — is rejected with one actionable sentence.
pub fn validate_youtube_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(
            "Paste a YouTube link first — for example https://www.youtube.com/watch?v=… ."
                .to_owned(),
        );
    }
    if trimmed.starts_with('-')
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(invalid_link());
    }
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let rest = match without_fragment.split_once("://") {
        Some((scheme, rest)) => {
            if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
                return Err(invalid_link());
            }
            rest
        }
        None => without_fragment,
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return Err(invalid_link());
    }
    let host = authority.to_ascii_lowercase();
    if !YOUTUBE_HOSTS.contains(&host.as_str()) {
        return Err(invalid_link());
    }
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    let with_query = |normalized: String| match query {
        Some(query) if !query.is_empty() => format!("{normalized}?{query}"),
        _ => normalized,
    };
    if host == "youtu.be" || host == "www.youtu.be" {
        let id = path.trim_matches('/');
        if !valid_video_id(id) || id.contains('/') {
            return Err(invalid_link());
        }
        return Ok(with_query(format!("https://youtu.be/{id}")));
    }
    if path == "/watch" {
        let video_id = query.unwrap_or("").split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "v").then_some(value)
        });
        return match video_id {
            Some(id) if valid_video_id(id) => Ok(with_query(format!("https://{host}/watch"))),
            _ => Err(invalid_link()),
        };
    }
    for prefix in ["/shorts/", "/live/", "/embed/"] {
        if let Some(id) = path.strip_prefix(prefix) {
            let id = id.trim_matches('/');
            if valid_video_id(id) && !id.contains('/') {
                return Ok(with_query(format!("https://{host}{prefix}{id}")));
            }
            return Err(invalid_link());
        }
    }
    Err(invalid_link())
}

/// The `yt-dlp` output template inside `output_dir` (title capped at 80 chars).
#[must_use]
pub fn output_template(output_dir: &Path) -> String {
    output_dir
        .join("%(title).80s.%(ext)s")
        .to_string_lossy()
        .into_owned()
}

/// `--progress-template` value for download progress (see [`build_yt_dlp_args`]).
///
/// Every update is one `EZYT|…` line terminated by `--newline`, so a plain
/// line reader on the piped stdout sees real percentage/speed/ETA values at
/// `yt-dlp`'s own cadence instead of `\r`-overwritten console redraws. The
/// filename is the *last* field so titles containing `|` cannot shift the
/// numeric columns (the parser splits with `splitn`).
pub const PROGRESS_TEMPLATE: &str = "download:EZYT|%(progress.status)s|\
%(progress.downloaded_bytes)s|%(progress.total_bytes)s|\
%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|\
%(progress.filename)s";

/// The exact `yt-dlp` arguments (program excluded) for `mode`, downloading into
/// `output_dir` and printing the final filepath for the caller to pick up.
#[must_use]
pub fn build_yt_dlp_args(url: &str, output_dir: &Path, mode: Mode) -> Vec<String> {
    let template = output_template(output_dir);
    let mut args: Vec<String> = match mode {
        Mode::Video => vec![
            "-f".to_owned(),
            "bv*+ba/b".to_owned(),
            "--merge-output-format".to_owned(),
            "mp4".to_owned(),
        ],
        Mode::Audio => vec![
            "-f".to_owned(),
            "bestaudio/best".to_owned(),
            "-x".to_owned(),
            "--audio-format".to_owned(),
            "m4a".to_owned(),
            "--audio-quality".to_owned(),
            "0".to_owned(),
        ],
    };
    args.extend(
        [
            "--no-playlist",
            "--no-part",
            "--newline",
            "--progress-template",
            PROGRESS_TEMPLATE,
            "-o",
            &template,
            "--print",
            "after_move:filepath",
            url,
        ]
        .into_iter()
        .map(ToOwned::to_owned),
    );
    args
}

/// The download percentage in a `yt-dlp` progress line, as a `0..=1` ratio.
#[must_use]
pub fn parse_download_percent(line: &str) -> Option<f64> {
    parse_progress_line(line).ratio
}

/// A short human status for one `yt-dlp` output line.
#[must_use]
pub fn progress_message(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(stage) = stage_hint(trimmed) {
        return stage.label().to_owned();
    }
    if trimmed.contains("[download]") {
        return Stage::Downloading.label().to_owned();
    }
    if trimmed.chars().count() > 90 {
        trimmed.chars().take(89).collect::<String>() + "…"
    } else {
        trimmed.to_owned()
    }
}

/// Formats a download speed for humans: `850 KiB/s`, `1.2 MiB/s`.
#[must_use]
pub fn format_speed(bytes_per_sec: f64) -> String {
    let value = bytes_per_sec.max(0.0);
    const KIB: f64 = 1024.0;
    if value < KIB {
        format!("{value:.0} B/s")
    } else if value < KIB * KIB {
        format!("{:.0} KiB/s", value / KIB)
    } else if value < KIB * KIB * KIB {
        format!("{:.1} MiB/s", value / (KIB * KIB))
    } else {
        format!("{:.2} GiB/s", value / (KIB * KIB * KIB))
    }
}

/// What one raw `yt-dlp` output line tells us, before segment aggregation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawProgressLine {
    /// This stream's completed fraction, when the line carries one.
    pub ratio: Option<f64>,
    /// Stream filename for `--progress-template` lines and
    /// `[download] Destination:` lines; identifies segment boundaries.
    pub filename: Option<String>,
    /// `true` for a `[download] Destination:` line starting a new stream.
    pub is_destination: bool,
    /// `true` when the stream finished (template `finished` status, or a
    /// `100%` line).
    pub finished: bool,
    /// Download speed in bytes per second.
    pub speed_bps: Option<f64>,
    /// `yt-dlp`'s own ETA for *this* stream, in seconds.
    pub eta_seconds: Option<f64>,
    /// Bytes downloaded in this stream.
    pub downloaded_bytes: Option<u64>,
    /// Total bytes of this stream (exact or estimated).
    pub total_bytes: Option<u64>,
    /// Stage hint from `[Merger]`/`[ExtractAudio]`/`[youtube]`-style lines.
    pub stage: Option<Stage>,
}

fn stage_hint(line: &str) -> Option<Stage> {
    if line.contains("[Merger]") || line.contains("Merging formats") {
        Some(Stage::Merging)
    } else if line.contains("[ExtractAudio]") {
        Some(Stage::ExtractingAudio)
    } else if line.contains("[youtube]")
        || line.contains("[info]")
        || line.contains("Downloading webpage")
        || line.contains("Downloading video info")
        || line.contains("Fetching video info")
    {
        Some(Stage::FetchingInfo)
    } else {
        None
    }
}

fn parse_number_or_none(field: &str) -> Option<f64> {
    let field = field.trim();
    if field.is_empty() || field == "NA" || field == "None" {
        return None;
    }
    field.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn parse_bytes_or_none(field: &str) -> Option<u64> {
    parse_number_or_none(field).map(|value| value.max(0.0) as u64)
}

/// Parses a `yt-dlp` size token (`10.00MiB`, `512KiB`, `1.5GiB`, `123B`).
fn parse_size_bytes(token: &str) -> Option<u64> {
    let token = token.trim().trim_end_matches(',');
    // Longest suffixes first so `KiB` wins over `B`.
    for (suffix, scale) in [
        ("TiB", 1024_f64.powi(4)),
        ("GiB", 1024_f64.powi(3)),
        ("MiB", 1024_f64.powi(2)),
        ("KiB", 1024.0),
        ("TB", 1000_f64.powi(4)),
        ("GB", 1000_f64.powi(3)),
        ("MB", 1000_f64.powi(2)),
        ("KB", 1000.0),
        ("B", 1.0),
    ] {
        if let Some(number) = token.strip_suffix(suffix) {
            return number
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .map(|value| (value * scale).max(0.0) as u64);
        }
    }
    token
        .parse::<u64>()
        .ok()
        .or_else(|| token.parse::<f64>().ok().map(|value| value.max(0.0) as u64))
}

/// Parses a `yt-dlp` clock (`00:01:23`, `01:23`, `45`) into seconds.
fn parse_clock_seconds(token: &str) -> Option<f64> {
    let token = token.trim().trim_end_matches(',');
    if token.is_empty() {
        return None;
    }
    let mut total = 0.0_f64;
    for part in token.split(':') {
        let value: f64 = part.parse().ok()?;
        total = total * 60.0 + value;
    }
    Some(total).filter(|value| value.is_finite())
}

/// Parses one `yt-dlp` output line: a `--progress-template` update, a default
/// `[download] 45.2% of ~ 10.00MiB at 1.00MiB/s ETA 00:05` line, a
/// `[download] Destination:` line, or a post-processing marker. Lines with no
/// progress payload return an all-`None` value with at most a stage hint.
#[must_use]
pub fn parse_progress_line(line: &str) -> RawProgressLine {
    let trimmed = line.trim();
    let mut raw = RawProgressLine {
        stage: stage_hint(trimmed),
        ..RawProgressLine::default()
    };
    // Accept both the bare template output and the `download:`-prefixed
    // form, so parsing does not depend on how yt-dlp renders the type prefix.
    let template_rest = trimmed
        .strip_prefix("download:EZYT|")
        .or_else(|| trimmed.strip_prefix("EZYT|"));
    if let Some(rest) = template_rest {
        // status|downloaded|total|total_estimate|speed|eta|filename
        let mut fields = rest.splitn(7, '|');
        let status = fields.next().unwrap_or("").trim();
        raw.downloaded_bytes = fields.next().and_then(parse_bytes_or_none);
        let total = fields.next().and_then(parse_bytes_or_none);
        let estimate = fields.next().and_then(parse_bytes_or_none);
        raw.total_bytes = total.or(estimate);
        raw.speed_bps = fields.next().and_then(parse_number_or_none);
        raw.eta_seconds = fields.next().and_then(parse_number_or_none);
        let filename = fields.next().unwrap_or("").trim();
        raw.filename = (!filename.is_empty() && filename != "NA").then(|| filename.to_owned());
        raw.finished = status.eq_ignore_ascii_case("finished");
        raw.ratio = match (raw.downloaded_bytes, raw.total_bytes) {
            (Some(downloaded), Some(total)) if total > 0 => {
                Some((downloaded as f64 / total as f64).clamp(0.0, 1.0))
            }
            _ if raw.finished => Some(1.0),
            _ => None,
        };
        return raw;
    }
    if let Some(destination) = trimmed
        .strip_prefix("[download] Destination:")
        .map(str::trim)
    {
        raw.is_destination = true;
        raw.filename = (!destination.is_empty()).then(|| destination.to_owned());
        return raw;
    }
    // Default console progress: `[download]  45.2% of ~ 10.00MiB at 1.00MiB/s ETA 00:05`.
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        if let Some(number) = token.strip_suffix('%')
            && let Ok(percent) = number.parse::<f64>()
        {
            raw.ratio = Some((percent / 100.0).clamp(0.0, 1.0));
            raw.finished = raw.ratio.is_some_and(|ratio| ratio >= 0.999);
        }
        if *token == "of" || *token == "~" {
            if let Some(size) = tokens.get(index + 1) {
                raw.total_bytes = parse_size_bytes(size);
            } else if *token == "of"
                && let Some(size) = tokens.get(index + 2)
            {
                raw.total_bytes = parse_size_bytes(size);
            }
        }
        if *token == "at"
            && let Some(speed) = tokens.get(index + 1)
        {
            raw.speed_bps = speed
                .strip_suffix("/s")
                .and_then(parse_size_bytes)
                .map(|bytes| bytes as f64)
                .or_else(|| speed.parse::<f64>().ok());
        }
        if *token == "ETA"
            && let Some(eta) = tokens.get(index + 1)
        {
            raw.eta_seconds = parse_clock_seconds(eta);
        }
    }
    if let (Some(ratio), Some(total)) = (raw.ratio, raw.total_bytes) {
        raw.downloaded_bytes = Some((ratio * total as f64).round() as u64);
    }
    raw
}

/// Aggregates raw `yt-dlp` lines into one monotonic overall update.
///
/// Video mode downloads a video stream and an audio stream as two files, so
/// the per-stream percentage resets once; this tracker maps the streams onto
/// the first `0..0.9` of the bar (segment *i* of the expected count) and the
/// merging/importing tail onto `0.9..1.0`, so the bar and its ETA never run
/// backwards. Pure and clock-free, so the headless tests drive it directly.
#[derive(Debug)]
pub struct YoutubeProgressTracker {
    mode: Mode,
    current_file: Option<String>,
    /// Distinct streams finished so far (filenames, or `#index` fallbacks).
    finished: Vec<String>,
    /// Last overall ratio emitted, for the monotonic guarantee.
    last_ratio: f64,
    /// Per-stream `(downloaded, total)` for the byte totals and ETA estimate.
    streams: HashMap<String, (u64, Option<u64>)>,
}

impl YoutubeProgressTracker {
    /// A tracker for one download in `mode`.
    #[must_use]
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            current_file: None,
            finished: Vec::new(),
            last_ratio: 0.0,
            streams: HashMap::new(),
        }
    }

    fn expected_segments(&self) -> f64 {
        match self.mode {
            Mode::Video => 2.0,
            Mode::Audio => 1.0,
        }
    }

    fn segment_key(&self, raw: &RawProgressLine) -> String {
        if let Some(filename) = &raw.filename {
            return filename.clone();
        }
        // Default-console lines carry no filename; attribute them to the
        // stream the Destination line (or the segment count) points at.
        self.current_file
            .clone()
            .unwrap_or_else(|| format!("#{}", self.finished.len()))
    }

    fn downloading_stage(&self) -> Stage {
        match self.mode {
            Mode::Audio => Stage::DownloadingAudio,
            Mode::Video => match self.finished.len() {
                0 => Stage::DownloadingVideo,
                1 => Stage::DownloadingAudio,
                _ => Stage::Downloading,
            },
        }
    }

    /// Folds one output line into the current overall update.
    pub fn observe(&mut self, line: &str) -> ProgressUpdate {
        let raw = parse_progress_line(line);
        let mut update = ProgressUpdate::new(Stage::FetchingInfo);

        match raw.stage {
            Some(Stage::Merging | Stage::ExtractingAudio) => {
                // Post-processing: no stream is downloading any more, so
                // return here instead of falling through to the download
                // accounting below (which would relabel this as
                // "Downloading…" and lose the stage).
                if let Some(current) = self.current_file.clone()
                    && !self.finished.contains(&current)
                {
                    self.finished.push(current);
                }
                update.stage = raw.stage.unwrap_or(Stage::Merging);
                update.message = update.stage.label().to_owned();
                update.ratio = Some(self.last_ratio.max(0.9));
                self.last_ratio = self.last_ratio.max(0.9);
                self.fill_byte_totals(&mut update);
                return update;
            }
            Some(Stage::FetchingInfo) if self.current_file.is_none() => {
                update.stage = Stage::FetchingInfo;
                update.ratio = Some(self.last_ratio).filter(|ratio| *ratio > 0.0);
                return update;
            }
            _ => {}
        }

        if raw.is_destination {
            let key = self.segment_key(&raw);
            if self.current_file.as_deref() != Some(key.as_str()) {
                if let Some(previous) = self.current_file.clone()
                    && previous != key
                    && !self.finished.contains(&previous)
                {
                    self.finished.push(previous);
                }
                self.current_file = Some(key);
            }
            update.stage = self.downloading_stage();
            update.message = update.stage.label().to_owned();
            update.ratio = Some(self.last_ratio).filter(|ratio| *ratio > 0.0);
            self.fill_byte_totals(&mut update);
            return update;
        }

        if raw.ratio.is_none() && raw.downloaded_bytes.is_none() && raw.stage.is_none() {
            // Unrecognised chatter: keep the last known overall state.
            update.stage = if self.current_file.is_some() {
                self.downloading_stage()
            } else {
                Stage::FetchingInfo
            };
            update.message = update.stage.label().to_owned();
            update.ratio = Some(self.last_ratio).filter(|ratio| *ratio > 0.0);
            self.fill_byte_totals(&mut update);
            return update;
        }

        // A progress-bearing line for some stream (possibly a new one the
        // template named before any Destination line was printed).
        let key = self.segment_key(&raw);
        if self.current_file.as_deref() != Some(key.as_str()) {
            if let Some(previous) = self.current_file.clone()
                && previous != key
                && !self.finished.contains(&previous)
            {
                self.finished.push(previous);
            }
            self.current_file = Some(key.clone());
        }
        let entry = self.streams.entry(key.clone()).or_insert((0, None));
        if let Some(downloaded) = raw.downloaded_bytes {
            entry.0 = downloaded;
        } else if let (Some(ratio), Some(total)) = (raw.ratio, entry.1.or(raw.total_bytes)) {
            entry.0 = (ratio * total as f64).round() as u64;
        }
        if let Some(total) = raw.total_bytes {
            entry.1 = Some(total);
        }
        let current_finished = raw.finished || raw.ratio.is_some_and(|ratio| ratio >= 0.999);
        let already_finished = self.finished.contains(&key);
        if current_finished && !already_finished {
            self.finished.push(key.clone());
        }

        // Overall ratio: completed streams plus this stream's fraction over
        // the expected stream count, scaled into 0..0.9, never backwards.
        let completed_before = self
            .finished
            .iter()
            .filter(|name| name.as_str() != key.as_str())
            .count() as f64;
        let segment = raw.ratio.unwrap_or(0.0);
        let effective = if already_finished || current_finished {
            completed_before + 1.0
        } else {
            completed_before + segment
        };
        let mut overall = (effective / self.expected_segments() * 0.9).clamp(0.0, 0.9);
        if self.finished.len() as f64 >= self.expected_segments()
            && (already_finished || current_finished)
        {
            overall = overall.max(0.9);
        }
        overall = overall.max(self.last_ratio);
        if overall > self.last_ratio {
            self.last_ratio = overall;
        }
        update.stage = self.downloading_stage();
        update.message = update.stage.label().to_owned();
        update.ratio = Some(overall);
        update.speed_bps = raw.speed_bps;
        update.eta_seconds = self.overall_eta(&raw, completed_before, segment);
        self.fill_byte_totals(&mut update);
        update
    }

    fn fill_byte_totals(&self, update: &mut ProgressUpdate) {
        if self.streams.is_empty() {
            return;
        }
        let downloaded: u64 = self.streams.values().map(|(done, _)| *done).sum();
        update.downloaded_bytes = Some(downloaded);
        if self.streams.values().all(|(_, total)| total.is_some()) {
            update.total_bytes = self
                .streams
                .values()
                .filter_map(|(_, total)| *total)
                .reduce(|acc, total| acc + total);
        }
    }

    /// Whole-download ETA: this stream's remaining bytes (plus later streams
    /// at the average stream size seen) divided by the live speed. Falls back
    /// to `yt-dlp`'s per-stream ETA scaled by the segments still to come.
    fn overall_eta(
        &self,
        raw: &RawProgressLine,
        completed_before: f64,
        segment_ratio: f64,
    ) -> Option<f64> {
        let segments_after = (self.expected_segments() - completed_before - 1.0).max(0.0);
        if let (Some(speed), Some(total)) = (raw.speed_bps.filter(|s| *s > 0.0), raw.total_bytes) {
            let downloaded = raw
                .downloaded_bytes
                .unwrap_or((segment_ratio * total as f64) as u64);
            let remaining_now = total.saturating_sub(downloaded) as f64;
            let known_totals: Vec<f64> = self
                .streams
                .values()
                .filter_map(|(_, total)| *total)
                .map(|total| total as f64)
                .collect();
            let average = if known_totals.is_empty() {
                total as f64
            } else {
                known_totals.iter().sum::<f64>() / known_totals.len() as f64
            };
            let remaining = remaining_now + average * segments_after;
            return Some((remaining / speed).max(0.0));
        }
        raw.eta_seconds.map(|eta| {
            let remaining_fraction = (1.0 - segment_ratio).clamp(0.05, 1.0);
            eta * (1.0 + segments_after / remaining_fraction)
        })
    }
}

/// Renders the card. `None` while closed. `edit` resolves the editable URL field.
pub fn view<S: 'static>(
    state: &YoutubeState,
    close: fn(&mut S),
    edit: fn(&mut S) -> &mut TextEdit,
    on: impl Fn(&mut S, Msg) + Clone + 'static,
) -> Option<El> {
    if !state.open {
        return None;
    }
    let body = match state.phase {
        Phase::Setup => setup_body::<S>(state, edit, &on),
        Phase::Downloading => downloading_body(state),
        Phase::Done => {
            common::note("Downloaded. The file is in your media bin and on the timeline.")
        }
        Phase::Error => common::alert(
            state
                .error
                .clone()
                .unwrap_or_else(|| String::from("The download could not be finished.")),
            palette().danger,
        ),
    };
    ui::dialog(
        true,
        state.title(),
        520.0,
        body,
        Some(footer(state, close, &on)),
        close,
    )
}

fn setup_body<S: 'static>(
    state: &YoutubeState,
    edit: fn(&mut S) -> &mut TextEdit,
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let p = palette();
    let video = on.clone();
    let audio = on.clone();
    let mut body = col()
        .w_full()
        .gap(10.0)
        .child(common::field(
            "YouTube URL",
            el().h(30.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.field)
                .border(1.0, p.line)
                .items_center()
                .child(
                    rune::text_input(&state.url, TextStyle::new(11.5, 450.0))
                        .key("youtube/url")
                        .label("YouTube URL")
                        .grow(1.0)
                        .single_line()
                        .placeholder("https://www.youtube.com/watch?v=…", p.ghost)
                        .on_edit(edit),
                ),
        ))
        .child(
            text(
                "Supports youtube.com/watch, youtu.be and youtube.com/shorts links. \
                  The download runs locally with yt-dlp; nothing is uploaded.",
            )
            .font(TextStyle::new(10.0, 430.0))
            .color(p.faint)
            .wrap(),
        )
        .child(
            row()
                .key("youtube/mode")
                .role("radiogroup")
                .label("Download mode")
                .w_full()
                .gap(8.0)
                .child(common::option_tile(
                    "youtube/mode/video".to_owned(),
                    Mode::Video.tile_title(),
                    Mode::Video.tile_subtitle(),
                    state.mode == Mode::Video,
                    true,
                    move |s| video(s, Msg::SelectMode(Mode::Video)),
                ))
                .child(common::option_tile(
                    "youtube/mode/audio".to_owned(),
                    Mode::Audio.tile_title(),
                    Mode::Audio.tile_subtitle(),
                    state.mode == Mode::Audio,
                    true,
                    move |s| audio(s, Msg::SelectMode(Mode::Audio)),
                )),
        );
    if let Some(error) = &state.error {
        body = body.child(common::alert(error.clone(), p.danger));
    }
    body
}

fn downloading_body(state: &YoutubeState) -> El {
    let p = palette();
    let mut body = col().w_full().gap(12.0).child(
        row()
            .key("youtube/status")
            .gap(8.0)
            .items_center()
            .child(common::dot(p.steel))
            .child(
                text(state.message.clone())
                    .font(TextStyle::new(11.5, 500.0))
                    .color(p.ink)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            ),
    );
    if let Some(ratio) = state.progress {
        body = body.child(common::progress_bar(
            "youtube/progress",
            "YouTube download progress",
            ratio,
        ));
        let detail = state.detail_line();
        if !detail.is_empty() {
            body = body.child(
                text(detail)
                    .font(TextStyle::new(10.5, 430.0).mono())
                    .color(p.faint)
                    .truncate(),
            );
        }
    } else {
        body = body.child(common::note(
            "yt-dlp is downloading at the best available quality. Long videos can take a while.",
        ));
    }
    body.child(common::note(
        "Keep the app open. Cancelling stops the download and removes the partial file.",
    ))
}

/// The non-modal progress card shown while a download runs (and after a
/// failure, so its retry stays reachable). Unpinned: the shell stacks it at
/// the bottom-right above the timeline, under the toasts. `None` when no
/// download is active.
///
/// Shown as soon as the user submits the URL — the modal closes at that
/// moment (see the app's `Msg::Import` handler) so editing can continue
/// while `yt-dlp` works in the background.
pub fn floating_view<S: 'static>(
    state: &YoutubeState,
    on: impl Fn(&mut S, Msg) + Clone + 'static,
) -> Option<El> {
    if !state.floating_visible() {
        return None;
    }
    let p = palette();
    let failures = state.phase == Phase::Error;
    let tone = if failures { p.danger } else { p.steel };
    let cancel = on.clone();
    let retry = on.clone();
    let dismiss = on.clone();

    let mut card = col()
        .key("youtube/floating")
        .role("status")
        .label(if failures {
            "YouTube import failed"
        } else {
            "Importing from YouTube"
        })
        .w(320.0)
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(p.overlay)
        .border(1.0, tone.alpha(0.35))
        .shadow(8.0, 24.0, p.scrim)
        .motion(crate::theme::motion::OVERLAY)
        .transition(Transition::scale(0.97))
        .transition_motion(
            rune::Curve::tween(0.24, rune::Easing::EASE_OUT),
            rune::Curve::tween(0.14, rune::Easing::EASE_IN),
        )
        .child(
            row()
                .w_full()
                .gap(7.0)
                .items_center()
                .child(rune::icon(&crate::icons::Youtube, 14.0).color(tone))
                .child(
                    text(if failures {
                        "YouTube import failed".to_owned()
                    } else {
                        state.message.clone()
                    })
                    .font(TextStyle::new(11.5, 560.0))
                    .color(p.ink)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
                ),
        );

    if failures {
        card = card.child(
            text(
                state
                    .error
                    .clone()
                    .unwrap_or_else(|| String::from("The download could not be finished.")),
            )
            .font(TextStyle::new(10.5, 430.0))
            .color(p.muted)
            .wrap(),
        );
    } else if let Some(ratio) = state.progress {
        card = card.child(common::progress_bar(
            "youtube/floating-progress",
            "YouTube download progress",
            ratio,
        ));
        let detail = state.detail_line();
        if !detail.is_empty() {
            card = card.child(
                text(detail)
                    .font(TextStyle::new(10.5, 430.0).mono())
                    .color(p.faint)
                    .truncate(),
            );
        }
    } else {
        card = card.child(
            text("Starting yt-dlp…")
                .font(TextStyle::new(10.5, 430.0))
                .color(p.faint)
                .wrap(),
        );
    }

    let actions = if failures {
        row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(keyed(
                "youtube/floating-dismiss",
                ui::button("Dismiss", Variant::Ghost, Size::Sm, move |s| {
                    dismiss(s, Msg::Dismiss)
                }),
            ))
            .child(el().grow(1.0))
            .child(keyed(
                "youtube/floating-retry",
                ui::button_with_icon(
                    &crate::icons::Download,
                    "Try again",
                    Variant::Primary,
                    Size::Sm,
                    move |s| retry(s, Msg::Import),
                ),
            ))
    } else {
        row().w_full().items_center().gap(8.0).child(keyed(
            "youtube/floating-cancel",
            ui::button("Cancel download", Variant::Danger, Size::Sm, move |s| {
                cancel(s, Msg::Cancel)
            }),
        ))
    };
    Some(card.child(actions))
}

fn footer<S: 'static>(
    state: &YoutubeState,
    close: fn(&mut S),
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let import = on.clone();
    let cancel = on.clone();
    let retry = on.clone();
    match state.phase {
        Phase::Setup => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(ui::button("Cancel", Variant::Ghost, Size::Sm, close))
            .child(el().grow(1.0))
            .child(keyed(
                "youtube/import",
                ui::button_with_icon(
                    &crate::icons::Download,
                    "Import",
                    Variant::Primary,
                    Size::Sm,
                    move |s| import(s, Msg::Import),
                ),
            )),
        Phase::Downloading => row().w_full().items_center().gap(8.0).child(keyed(
            "youtube/cancel",
            ui::button("Cancel download", Variant::Danger, Size::Sm, move |s| {
                cancel(s, Msg::Cancel)
            }),
        )),
        Phase::Done => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(el().grow(1.0))
            .child(ui::button_with_icon(
                &crate::icons::Check,
                "Close",
                Variant::Primary,
                Size::Sm,
                close,
            )),
        Phase::Error => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(ui::button("Close", Variant::Ghost, Size::Sm, close))
            .child(el().grow(1.0))
            .child(keyed(
                "youtube/retry",
                ui::button_with_icon(
                    &crate::icons::Download,
                    "Try again",
                    Variant::Primary,
                    Size::Sm,
                    move |s| retry(s, Msg::Import),
                ),
            )),
    }
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, Runtime, el};

    use super::*;

    struct Harness {
        youtube: YoutubeState,
    }

    fn close(state: &mut Harness) {
        state.youtube.open = false;
    }

    fn edit(state: &mut Harness) -> &mut TextEdit {
        &mut state.youtube.url
    }

    fn view(state: &Harness, _cx: &mut Cx<Harness>) -> El {
        let mut root = el().w_full().h_full().fill(palette().canvas);
        if let Some(dialog) = super::view(&state.youtube, close, edit, |s, msg| match msg {
            Msg::Import => {
                let _ = s.youtube.try_start();
            }
            other => s.youtube.apply(other),
        }) {
            root = root.child(dialog);
        }
        if let Some(card) = super::floating_view(&state.youtube, |s: &mut Harness, msg| match msg {
            Msg::Import => {
                let _ = s.youtube.try_start();
            }
            other => s.youtube.apply(other),
        }) {
            root = root.child(card);
        }
        root
    }

    fn runtime() -> Runtime<Harness> {
        let mut youtube = YoutubeState::new();
        youtube.open();
        let mut rt = Runtime::new(
            Harness { youtube },
            view,
            (900.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    fn tap(rt: &mut Runtime<Harness>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is laid out"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
    }

    #[test]
    fn valid_links_are_normalized() {
        for (input, expected) in [
            (
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
            (
                "youtube.com/watch?v=dQw4w9WgXcQ&t=42s",
                "https://youtube.com/watch?v=dQw4w9WgXcQ&t=42s",
            ),
            (
                "https://m.youtube.com/watch?app=desktop&v=abc-123_X",
                "https://m.youtube.com/watch?app=desktop&v=abc-123_X",
            ),
            (
                "https://youtu.be/dQw4w9WgXcQ",
                "https://youtu.be/dQw4w9WgXcQ",
            ),
            (
                "youtu.be/dQw4w9WgXcQ?t=9",
                "https://youtu.be/dQw4w9WgXcQ?t=9",
            ),
            (
                "https://www.youtube.com/shorts/dQw4w9WgXcQ",
                "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            ),
            (
                "  https://music.youtube.com/watch?v=dQw4w9WgXcQ  ",
                "https://music.youtube.com/watch?v=dQw4w9WgXcQ",
            ),
        ] {
            assert_eq!(
                validate_youtube_url(input).as_deref(),
                Ok(expected),
                "{input:?} normalizes"
            );
        }
    }

    #[test]
    fn invalid_links_are_rejected_with_guidance() {
        for input in [
            "",
            "   ",
            "not a url",
            "https://vimeo.com/12345",
            "https://www.youtube.com/watch",
            "https://www.youtube.com/watch?v=",
            "https://www.youtube.com/watch?list=PL123",
            "https://www.youtube.com/@channel",
            "https://www.youtube.com/shorts/",
            "https://youtu.be/",
            "https://youtu.be/a b",
            "javascript:alert(1)",
            "ftp://youtu.be/dQw4w9WgXcQ",
            "--help",
            "-f",
            "https://user@youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com:8080/watch?v=dQw4w9WgXcQ",
        ] {
            let error = validate_youtube_url(input)
                .err()
                .unwrap_or_else(|| panic!("{input:?} must be rejected"));
            assert!(!error.is_empty(), "{input:?} explains the rejection");
        }
    }

    #[test]
    fn yt_dlp_args_match_the_documented_commands() {
        let dir = Path::new("/tmp/ezdit-test");
        // Join the filename the same way `output_template` does so the expected separator
        // follows the host OS (`\` on Windows, `/` elsewhere).
        let template = dir.join("%(title).80s.%(ext)s").display().to_string();
        assert_eq!(
            build_yt_dlp_args("https://youtu.be/abc", dir, Mode::Video),
            vec![
                "-f",
                "bv*+ba/b",
                "--merge-output-format",
                "mp4",
                "--no-playlist",
                "--no-part",
                "--newline",
                "--progress-template",
                PROGRESS_TEMPLATE,
                "-o",
                template.as_str(),
                "--print",
                "after_move:filepath",
                "https://youtu.be/abc",
            ]
        );
        assert_eq!(
            build_yt_dlp_args("https://youtu.be/abc", dir, Mode::Audio),
            vec![
                "-f",
                "bestaudio/best",
                "-x",
                "--audio-format",
                "m4a",
                "--audio-quality",
                "0",
                "--no-playlist",
                "--no-part",
                "--newline",
                "--progress-template",
                PROGRESS_TEMPLATE,
                "-o",
                template.as_str(),
                "--print",
                "after_move:filepath",
                "https://youtu.be/abc",
            ]
        );
        assert_eq!(yt_dlp_program(), "yt-dlp");
    }

    #[test]
    fn progress_lines_parse() {
        assert_eq!(
            parse_download_percent("[download]  45.2% of ~ 10.00MiB at 1.00MiB/s"),
            Some(0.452)
        );
        assert_eq!(parse_download_percent("[download] Destination: x"), None);
        assert_eq!(parse_download_percent("100%"), Some(1.0));
        assert_eq!(
            progress_message("[Merger] Merging formats into \"x.mp4\""),
            "Merging video and audio…"
        );
        assert_eq!(
            progress_message("[ExtractAudio] Destination: x.m4a"),
            "Extracting audio…"
        );

        // Default console line: ratio, total, speed and ETA all parse.
        let raw = parse_progress_line("[download]  45.2% of ~ 10.00MiB at 1.00MiB/s ETA 00:05");
        assert_eq!(raw.ratio, Some(0.452));
        assert_eq!(raw.total_bytes, Some(10_485_760));
        assert_eq!(raw.downloaded_bytes, Some(4_739_564));
        assert_eq!(raw.speed_bps, Some(1_048_576.0));
        assert_eq!(raw.eta_seconds, Some(5.0));

        // --progress-template line (filename last, may itself contain `|`).
        let raw = parse_progress_line(
            "EZYT|downloading|5242880|10485760|NA|1048576.0|5|/tmp/My | Video.f248.mp4",
        );
        assert_eq!(raw.ratio, Some(0.5));
        assert_eq!(raw.downloaded_bytes, Some(5_242_880));
        assert_eq!(raw.total_bytes, Some(10_485_760));
        assert_eq!(raw.speed_bps, Some(1_048_576.0));
        assert_eq!(raw.eta_seconds, Some(5.0));
        assert_eq!(raw.filename.as_deref(), Some("/tmp/My | Video.f248.mp4"));
        assert!(!raw.finished);

        let raw = parse_progress_line("EZYT|finished|10485760|10485760|NA|NA|NA|/tmp/x.mp4");
        assert!(raw.finished);
        assert_eq!(raw.ratio, Some(1.0));

        // Destination and stage lines.
        let raw = parse_progress_line("[download] Destination: /tmp/x.f248.mp4");
        assert!(raw.is_destination);
        assert_eq!(raw.filename.as_deref(), Some("/tmp/x.f248.mp4"));
        assert_eq!(
            progress_message("[youtube] abc: Downloading webpage"),
            "Fetching info…"
        );
        assert_eq!(format_speed(512.0), "512 B/s");
        assert_eq!(format_speed(1_048_576.0), "1.0 MiB/s");
    }

    #[test]
    fn tracker_aggregates_segments_monotonically() {
        let mut tracker = YoutubeProgressTracker::new(Mode::Video);
        let info = tracker.observe("[youtube] abc: Downloading webpage");
        assert_eq!(info.stage, Stage::FetchingInfo);
        assert_eq!(info.ratio, None);

        tracker.observe("[download] Destination: /tmp/x.f248.mp4");
        let half_video =
            tracker.observe("EZYT|downloading|5242880|10485760|NA|1048576.0|5|/tmp/x.f248.mp4");
        assert_eq!(half_video.stage, Stage::DownloadingVideo);
        // First of two expected streams at 50% -> 22.5% overall (of 0..0.9).
        assert_eq!(half_video.ratio, Some(0.225));
        assert_eq!(half_video.downloaded_bytes, Some(5_242_880));
        assert_eq!(half_video.total_bytes, Some(10_485_760));
        // ETA covers this stream plus the next at the same average size/speed:
        // 5 MiB left now + 10 MiB later at 1 MiB/s = 15 s.
        assert_eq!(half_video.eta_seconds, Some(15.0));

        tracker.observe("EZYT|finished|10485760|10485760|NA|NA|NA|/tmp/x.f248.mp4");
        tracker.observe("[download] Destination: /tmp/x.f251.m4a");
        let half_audio =
            tracker.observe("EZYT|downloading|1048576|2097152|NA|1048576.0|1|/tmp/x.f251.m4a");
        assert_eq!(half_audio.stage, Stage::DownloadingAudio);
        // Second stream at 50%: (1 + 0.5) / 2 * 0.9 = 67.5%, never backwards.
        assert_eq!(half_audio.ratio, Some(0.675));

        let merging = tracker.observe("[Merger] Merging formats into \"/tmp/x.mp4\"");
        assert_eq!(merging.stage, Stage::Merging);
        assert_eq!(merging.ratio, Some(0.9));

        // Audio mode is a single segment spanning the whole 0..0.9 range.
        let mut audio = YoutubeProgressTracker::new(Mode::Audio);
        let update = audio.observe("EZYT|downloading|5242880|10485760|NA|1048576.0|5|/tmp/x.m4a");
        assert_eq!(update.stage, Stage::DownloadingAudio);
        assert_eq!(update.ratio, Some(0.45));
        assert_eq!(update.eta_seconds, Some(5.0));
        let extracting = audio.observe("[ExtractAudio] Destination: /tmp/x.m4a");
        assert_eq!(extracting.stage, Stage::ExtractingAudio);
        assert_eq!(extracting.ratio, Some(0.9));
    }

    #[test]
    fn emit_decisions_coalesce_small_steps() {
        let mut base = ProgressUpdate::new(Stage::DownloadingVideo);
        base.ratio = Some(0.5);
        let mut stepped = base.clone();
        stepped.ratio = Some(0.504);
        // 0.4% step just after the last send: held back.
        assert!(!should_emit_progress(&base, &stepped, 0.01));
        // Same step after 250 ms: goes out as a heartbeat.
        assert!(should_emit_progress(&base, &stepped, 0.3));
        // Half-percent step: immediate.
        stepped.ratio = Some(0.506);
        assert!(should_emit_progress(&base, &stepped, 0.1));
        // Stage change: immediate regardless of timing.
        let mut merging = base.clone();
        merging.stage = Stage::Merging;
        merging.message = Stage::Merging.label().to_owned();
        assert!(should_emit_progress(&base, &merging, 0.0));
        // Identical update: never.
        assert!(!should_emit_progress(&base, &base.clone(), 10.0));
    }

    #[test]
    fn setup_shows_url_mode_tiles_and_import() {
        let rt = runtime();
        for key in [
            "dialog/Import from YouTube",
            "youtube/url",
            "youtube/mode",
            "youtube/mode/video",
            "youtube/mode/audio",
            "youtube/import",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
    }

    #[test]
    fn invalid_import_stays_in_setup_with_an_alert() {
        let mut rt = runtime();
        tap(&mut rt, "youtube/import");
        assert_eq!(rt.state.youtube.phase, Phase::Setup);
        assert!(rt.state.youtube.error.is_some());
        assert!(rt.find("youtube/import").is_some(), "still in setup");
    }

    #[test]
    fn valid_import_starts_and_cancel_resets() {
        let mut rt = runtime();
        tap(&mut rt, "youtube/mode/audio");
        assert_eq!(rt.state.youtube.mode, Mode::Audio);
        rt.update(|s, _| {
            s.youtube.url = TextEdit::new("https://youtu.be/dQw4w9WgXcQ");
        });
        rt.frame(0.1);
        tap(&mut rt, "youtube/import");
        assert_eq!(rt.state.youtube.phase, Phase::Downloading);
        assert!(rt.find("youtube/status").is_some());
        assert!(rt.find("youtube/cancel").is_some());

        rt.update(|s, _| s.youtube.tick(Some(0.5), "Downloading…"));
        rt.frame(0.1);
        assert!(rt.find("youtube/progress").is_some());

        tap(&mut rt, "youtube/cancel");
        assert_eq!(rt.state.youtube.phase, Phase::Setup);
        assert_eq!(
            rt.state.youtube.mode,
            Mode::Video,
            "reset restores defaults"
        );
    }

    #[test]
    fn floating_card_shows_progress_and_dismisses_errors() {
        let mut rt = runtime();
        // While downloading (the app closes the modal at this point), the
        // floating card carries the bar, detail line and cancel.
        rt.update(|s, _| {
            s.youtube.url = TextEdit::new("https://youtu.be/dQw4w9WgXcQ");
            let _ = s.youtube.try_start();
            // The app closes the modal on submit; the card floats behind it.
            s.youtube.open = false;
            s.youtube.tick_progress(&ProgressUpdate {
                ratio: Some(0.45),
                stage: Stage::DownloadingAudio,
                message: Stage::DownloadingAudio.label().to_owned(),
                speed_bps: Some(1_048_576.0),
                eta_seconds: Some(5.0),
                downloaded_bytes: Some(5_242_880),
                total_bytes: Some(10_485_760),
            });
        });
        rt.frame(0.1);
        assert!(
            rt.find("youtube/floating").is_some(),
            "floating card mounts"
        );
        assert!(rt.find("youtube/floating-progress").is_some());
        assert!(rt.find("youtube/floating-cancel").is_some());
        assert_eq!(
            rt.state.youtube.detail_line(),
            "5.0 MB / 10.0 MB · 1.0 MiB/s · 5s left"
        );

        // A later, smaller ratio never moves the bar backwards.
        rt.update(|s, _| {
            s.youtube.tick_progress(&ProgressUpdate {
                ratio: Some(0.1),
                stage: Stage::DownloadingAudio,
                message: Stage::DownloadingAudio.label().to_owned(),
                speed_bps: None,
                eta_seconds: None,
                downloaded_bytes: None,
                total_bytes: None,
            });
        });
        assert_eq!(rt.state.youtube.progress, Some(0.45));

        // Failure keeps the card (and its retry) after the toast would fade;
        // dismissing returns to a clean setup with no card.
        rt.update(|s, _| s.youtube.fail("yt-dlp is not installed."));
        rt.frame(0.1);
        assert!(rt.find("youtube/floating-retry").is_some());
        assert!(rt.find("youtube/floating-dismiss").is_some());
        tap(&mut rt, "youtube/floating-dismiss");
        assert_eq!(rt.state.youtube.phase, Phase::Setup);
        assert!(rt.find("youtube/floating").is_none(), "card is gone");
    }

    #[test]
    fn tracker_maps_two_streams_onto_monotonic_overall_progress() {
        let mut tracker = YoutubeProgressTracker::new(Mode::Video);

        let fetching = tracker.observe("[youtube] Downloading webpage");
        assert_eq!(fetching.stage, Stage::FetchingInfo);
        assert_eq!(fetching.message, Stage::FetchingInfo.label());

        // First (video) stream at 50%: half of one of two segments, in 0..0.9.
        let video_half = tracker.observe("EZYT|downloading|500|1000|1000|1000|5|/tmp/v.f137.mp4");
        assert_eq!(video_half.stage, Stage::DownloadingVideo);
        assert_eq!(video_half.message, Stage::DownloadingVideo.label());
        assert_eq!(video_half.ratio, Some(0.225));
        assert_eq!(video_half.speed_bps, Some(1000.0));
        // Remaining: 500 B of this stream + one more stream at the average
        // size (1000 B), at 1000 B/s.
        assert_eq!(video_half.eta_seconds, Some(1.5));

        let video_done = tracker.observe("EZYT|finished|1000|1000|1000|NA|NA|/tmp/v.f137.mp4");
        assert_eq!(video_done.ratio, Some(0.45));

        // Second (audio) stream at 50%, via the `download:`-prefixed form.
        let audio_half =
            tracker.observe("download:EZYT|downloading|250|500|500|2000|2|/tmp/v.f251.m4a");
        assert_eq!(audio_half.stage, Stage::DownloadingAudio);
        assert_eq!(audio_half.message, Stage::DownloadingAudio.label());
        assert_eq!(audio_half.ratio, Some(0.675));
        assert_eq!(audio_half.downloaded_bytes, Some(1250));
        assert_eq!(audio_half.total_bytes, Some(1500));

        let merging = tracker.observe("[Merger] Merging formats into \"/tmp/v.mp4\"");
        assert_eq!(merging.stage, Stage::Merging);
        assert_eq!(merging.message, Stage::Merging.label());
        assert_eq!(merging.ratio, Some(0.9));
    }

    #[test]
    fn tracker_reports_extracting_audio_and_default_console_lines() {
        let mut tracker = YoutubeProgressTracker::new(Mode::Audio);
        let line = tracker.observe("[download]  45.2% of ~ 10.00MiB at 1.00MiB/s ETA 00:05");
        assert_eq!(line.stage, Stage::DownloadingAudio);
        assert_eq!(line.message, Stage::DownloadingAudio.label());
        assert_eq!(line.speed_bps, Some(1024.0 * 1024.0));
        assert!(
            (line.ratio.unwrap_or(0.0) - 0.4068).abs() < 1e-9,
            "ratio {:?}",
            line.ratio
        );

        let extracting = tracker.observe("[ExtractAudio] Destination: /tmp/x.m4a");
        assert_eq!(extracting.stage, Stage::ExtractingAudio);
        assert_eq!(extracting.message, Stage::ExtractingAudio.label());
        assert_eq!(extracting.ratio, Some(0.9));
    }

    fn floating_view_fn(state: &Harness, _cx: &mut Cx<Harness>) -> El {
        let mut root = el().w_full().h_full().fill(palette().canvas);
        if let Some(card) = super::floating_view(&state.youtube, |s: &mut Harness, msg: Msg| {
            s.youtube.apply(msg);
        }) {
            root = root.child(card);
        }
        root
    }

    fn floating_runtime() -> Runtime<Harness> {
        let mut youtube = YoutubeState::new();
        youtube.url = TextEdit::new("https://youtu.be/dQw4w9WgXcQ");
        assert!(youtube.try_start().is_some());
        // As in the app: submitting closes the modal, the card floats on.
        youtube.open = false;
        let mut rt = Runtime::new(
            Harness { youtube },
            floating_view_fn,
            (900.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    #[test]
    fn floating_card_shows_progress_and_cancels() {
        let mut rt = floating_runtime();
        assert!(rt.find("youtube/floating").is_some(), "card is laid out");
        assert!(
            rt.find("youtube/floating-cancel").is_some(),
            "cancel is laid out"
        );

        rt.update(|s, _| {
            s.youtube.tick_progress(&ProgressUpdate {
                ratio: Some(0.45),
                stage: Stage::DownloadingVideo,
                message: Stage::DownloadingVideo.label().to_owned(),
                speed_bps: Some(2.0 * 1024.0 * 1024.0),
                eta_seconds: Some(9.0),
                downloaded_bytes: Some(450),
                total_bytes: Some(1000),
            });
        });
        rt.frame(0.1);
        assert!(
            rt.find("youtube/floating-progress").is_some(),
            "progress bar is laid out"
        );
        assert_eq!(rt.state.youtube.progress, Some(0.45));

        tap(&mut rt, "youtube/floating-cancel");
        assert_eq!(rt.state.youtube.phase, Phase::Setup);
        assert!(rt.find("youtube/floating").is_none(), "card is gone");
    }

    #[test]
    fn floating_card_shows_failure_retry_and_dismiss() {
        let mut rt = floating_runtime();
        rt.update(|s, _| s.youtube.fail("yt-dlp is not installed."));
        rt.frame(0.1);
        assert!(rt.find("youtube/floating-retry").is_some());
        assert!(rt.find("youtube/floating-dismiss").is_some());

        tap(&mut rt, "youtube/floating-dismiss");
        assert_eq!(rt.state.youtube.phase, Phase::Setup);
        assert!(rt.find("youtube/floating").is_none(), "card is gone");
    }

    #[test]
    fn failure_shows_retry_and_error() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.youtube.url = TextEdit::new("https://youtu.be/dQw4w9WgXcQ");
            let _ = s.youtube.try_start();
        });
        rt.frame(0.1);
        rt.update(|s, _| s.youtube.fail("yt-dlp is not installed."));
        rt.frame(0.1);
        assert_eq!(rt.state.youtube.phase, Phase::Error);
        assert!(rt.find("youtube/retry").is_some());
        assert!(rt.find("dialog/YouTube import failed").is_some());
    }
}
