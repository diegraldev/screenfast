//! Import a YouTube video or its audio track as project media.
//!
//! This module is presentational plus pure helpers: [`validate_youtube_url`] and
//! [`build_yt_dlp_args`] are shared by the dialog, the background worker in
//! [`crate::work`] and the `screenfast media youtube` CLI command, so all three build
//! exactly the same `yt-dlp` invocation. The download itself never runs here — the app
//! spawns it on a worker thread from [`Msg::Import`] and drives [`YoutubeState::tick`],
//! [`YoutubeState::complete`] and [`YoutubeState::fail`] from the worker events.

use std::path::Path;

use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, col, el, row, text};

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
                self.message = String::from("Downloading…");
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

    /// Marks the download finished (the app closes the card right after).
    pub fn complete(&mut self) {
        self.phase = Phase::Done;
        self.progress = Some(1.0);
        self.error = None;
    }

    /// Fails the download with a user-readable reason.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.phase = Phase::Error;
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
            Msg::Cancel => self.reset(),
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
    for token in line.split_whitespace() {
        if let Some(number) = token.strip_suffix('%')
            && let Ok(percent) = number.parse::<f64>()
        {
            return Some((percent / 100.0).clamp(0.0, 1.0));
        }
    }
    None
}

/// A short human status for one `yt-dlp` output line.
#[must_use]
pub fn progress_message(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.contains("[Merger]") || trimmed.contains("Merging formats") {
        return "Merging video and audio…".to_owned();
    }
    if trimmed.contains("[ExtractAudio]") {
        return "Extracting audio…".to_owned();
    }
    if trimmed.contains("[download]") {
        return "Downloading…".to_owned();
    }
    if trimmed.chars().count() > 90 {
        trimmed.chars().take(89).collect::<String>() + "…"
    } else {
        trimmed.to_owned()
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
                    .truncate(),
            ),
    );
    if let Some(ratio) = state.progress {
        body = body.child(common::progress_bar(
            "youtube/progress",
            "YouTube download progress",
            ratio,
        ));
    } else {
        body = body.child(common::note(
            "yt-dlp is downloading at the best available quality. Long videos can take a while.",
        ));
    }
    body.child(common::note(
        "Keep the app open. Cancelling stops the download and removes the partial file.",
    ))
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
