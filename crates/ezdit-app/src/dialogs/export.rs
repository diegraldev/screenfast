//! The export dialog: presets, encoder choice from probed capabilities, output path, progress.
//!
//! The card is presentational. The app owns encoding: it spawns the export worker on
//! [`Msg::Start`], feeds [`ExportState::tick`] / [`ExportState::complete`] / [`ExportState::fail`],
//! and answers [`Msg::Reveal`] / [`Msg::ChooseOutput`] with the platform file APIs. Keeping the
//! transition helpers here means the headless tests exercise exactly the states the worker drives.

use rune::edit::TextEdit;
use rune::tok::TextStyle;
use rune::{El, col, el, row, text};

use crate::theme::palette;
use crate::ui::{self, Size, Variant};

use super::common;
use super::common::keyed;

/// A capture preset: aspect, resolution and frame rate travel together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Preset {
    /// 1920×1080, 16:9, 60 fps. The demo default.
    #[default]
    Web,
    /// 1080×1920, 9:16, 60 fps for social crops.
    Vertical,
    /// 1080×1080, 1:1, 60 fps square crop for feeds.
    Square,
    /// 1280×720, 16:9, 30 fps smaller/faster HD.
    Hd720,
    /// 3840×2160, 16:9, 30 fps for archival masters.
    Archive,
    /// Animated GIF capped at 720p / 15 fps for READMEs and social posts.
    Gif,
}

impl Preset {
    /// Every preset, in display order (rendered three per row).
    pub const ALL: [Self; 6] = [
        Self::Web,
        Self::Vertical,
        Self::Square,
        Self::Hd720,
        Self::Archive,
        Self::Gif,
    ];

    /// Short title on the tile.
    pub fn label(self) -> &'static str {
        match self {
            Self::Web => "1080p",
            Self::Vertical => "Vertical",
            Self::Square => "Square",
            Self::Hd720 => "720p",
            Self::Archive => "4K",
            Self::Gif => "GIF",
        }
    }

    /// Tile subtitle.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Web => "16:9 · 60 fps",
            Self::Vertical => "9:16 · 60 fps",
            Self::Square => "1:1 · 60 fps",
            Self::Hd720 => "16:9 · 30 fps",
            Self::Archive => "16:9 · 30 fps",
            Self::Gif => "≤720p · 15 fps · loop",
        }
    }

    /// Output dimensions.
    pub fn size(self) -> (u32, u32) {
        match self {
            Self::Web => (1920, 1080),
            Self::Vertical => (1080, 1920),
            Self::Square => (1080, 1080),
            Self::Hd720 => (1280, 720),
            Self::Archive => (3840, 2160),
            Self::Gif => (1280, 720),
        }
    }

    /// Output frame rate.
    pub fn fps(self) -> u32 {
        match self {
            Self::Web | Self::Vertical | Self::Square => 60,
            Self::Hd720 | Self::Archive => 30,
            Self::Gif => 15,
        }
    }

    /// True for the animated-GIF preset.
    #[must_use]
    pub fn is_gif(self) -> bool {
        self == Self::Gif
    }

    /// File extension this preset writes (the file name follows the preset).
    #[must_use]
    pub fn extension(self) -> &'static str {
        if self.is_gif() { "gif" } else { "mp4" }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Vertical => "vertical",
            Self::Square => "square",
            Self::Hd720 => "720p",
            Self::Archive => "archive",
            Self::Gif => "gif",
        }
    }
}

/// Encoder choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Codec {
    /// H.264 / AVC: broadest player support and usually hardware-accelerated.
    #[default]
    H264,
    /// H.265 / HEVC: smaller files, narrower hardware support.
    Hevc,
    /// AV1: smallest files, newest hardware and players.
    Av1,
    /// Animated GIF: not an encoder tile — it is chosen by the GIF preset and
    /// reported back in [`Summary`] for GIF exports.
    Gif,
}

impl Codec {
    /// Every video codec tile, best-compatibility first. GIF has no tile; the
    /// GIF preset selects it.
    pub const ALL: [Self; 3] = [Self::H264, Self::Hevc, Self::Av1];

    /// Display label.
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
            Self::Gif => "GIF",
        }
    }

    /// Lowercase name for result rows.
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
            Self::Gif => "gif",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
            Self::Gif => "gif",
        }
    }
}

/// Encoders the probe found usable on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Whether a hardware or software H.264 encoder is available.
    pub h264: bool,
    /// Whether HEVC is available.
    pub hevc: bool,
    /// Whether AV1 is available.
    pub av1: bool,
    /// Whether the native GIF encoder is available (present in any FFmpeg build).
    pub gif: bool,
    /// Human-readable hardware badge for the section header, e.g.
    /// `"Hardware · NVENC"` or `"Software"`.
    pub encoder_badge: &'static str,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            h264: true,
            hevc: false,
            av1: false,
            gif: true,
            encoder_badge: "Software",
        }
    }
}

impl Capabilities {
    /// Whether `codec` can be encoded here.
    pub fn supports(self, codec: Codec) -> bool {
        match codec {
            Codec::H264 => self.h264,
            Codec::Hevc => self.hevc,
            Codec::Av1 => self.av1,
            Codec::Gif => self.gif,
        }
    }

    /// The hardware badge shown next to the Encoder heading, e.g.
    /// `"Hardware · NVENC"` or `"Software"`.
    #[must_use]
    pub fn badge(self) -> &'static str {
        self.encoder_badge
    }

    /// The codec to start on: H.264 when present, otherwise the first supported one.
    pub fn preferred(self) -> Codec {
        Codec::ALL
            .into_iter()
            .find(|codec| self.supports(*codec))
            .unwrap_or(Codec::H264)
    }

    /// How many codecs are available, for the section hint.
    pub fn count(self) -> usize {
        Codec::ALL
            .into_iter()
            .filter(|codec| self.supports(*codec))
            .count()
    }
}

/// Size/bitrate trade-off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Quality {
    /// Smallest file.
    Compact,
    /// The everyday default.
    #[default]
    Balanced,
    /// Highest bitrate.
    Best,
}

impl Quality {
    /// Every quality, in display order.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Balanced, Self::Best];

    /// Display label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Balanced => "Balanced",
            Self::Best => "Best",
        }
    }

    /// One-line explanation under the segmented control.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Compact => "Smaller files for chat and reviews.",
            Self::Balanced => "Sharp text and cursor detail at a sensible size.",
            Self::Best => "Highest bitrate for archival and 4K masters.",
        }
    }

    /// Target video bitrate in bits per second, tuned for screen content.
    ///
    /// Screen recordings keep sharp text through the mid-range; these are bits per pixel per
    /// frame, multiplied by the preset frame rate.
    fn bitrate(self, pixels: u32, fps: u32) -> u64 {
        let per_hundred = match self {
            Self::Compact => 6,
            Self::Balanced => 11,
            Self::Best => 18,
        };
        u64::from(pixels) * u64::from(fps) * per_hundred / 100
    }
}

/// Which body/footer the card shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    /// Configure before starting.
    #[default]
    Setup,
    /// The worker is encoding.
    Exporting,
    /// The file is ready.
    Done,
    /// The worker stopped with an error.
    Error,
}

/// The export worker's current stage, shown as the exporting body's title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    /// Probing codecs and preparing.
    #[default]
    Preparing,
    /// Mixing the audio track.
    Audio,
    /// Rendering and encoding video frames.
    Video,
    /// Muxing and moving the file into place.
    Finalizing,
    /// Finished.
    Done,
}

impl Stage {
    /// Human label for the progress header.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Preparing => "Preparing export",
            Self::Audio => "Mixing audio",
            Self::Video => "Rendering video",
            Self::Finalizing => "Finalising file",
            Self::Done => "Export complete",
        }
    }
}

/// Progress reported by the export worker.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Progress {
    /// Whole-export completed fraction, `0..=1` (weighted across stages:
    /// audio is a small early slice, video frames the bulk, finalising the
    /// tail — see `ezdit_export`'s overall-percent mapping).
    pub ratio: f64,
    /// Estimated seconds remaining; `None` while estimating.
    pub eta: Option<f64>,
    /// Frames written so far.
    pub done_frames: u64,
    /// Total frames in the export; `0` until the worker reports it.
    pub total_frames: u64,
    /// Smoothed encode rate in frames per second (video stage only).
    pub fps: f64,
    /// Worker stage for the current update.
    pub stage: Stage,
}

/// A finished export.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// File name on disk.
    pub filename: String,
    /// File size.
    pub bytes: u64,
    /// Frames encoded.
    pub frames: u64,
    /// Encoder used.
    pub codec: Codec,
    /// Wall-clock render time.
    pub millis: u64,
    /// Non-fatal messages from the muxer or encoder.
    pub warnings: Vec<String>,
}

/// Everything the export card reads.
pub struct ExportState {
    /// Whether the card is mounted.
    pub open: bool,
    /// Current phase.
    pub phase: Phase,
    /// Selected preset.
    pub preset: Preset,
    /// Selected quality.
    pub quality: Quality,
    /// Selected codec.
    pub codec: Codec,
    /// Probed encoder support.
    pub capabilities: Capabilities,
    /// Editable file name.
    pub filename: TextEdit,
    /// Directory the export is written to.
    pub output_dir: String,
    /// Timeline duration, in seconds.
    pub duration: f64,
    /// Live worker progress.
    pub progress: Progress,
    /// Result once done.
    pub result: Option<Summary>,
    /// Last error, already user-readable.
    pub error: Option<String>,
    /// Whether the project has captions (the `.srt` sidecar toggle is only
    /// shown, enabled, when this is true). Set by the app when opening the card.
    pub has_captions: bool,
    /// Whether to also write a `<stem>.srt` sidecar next to the video.
    pub export_captions: bool,
    /// Whether the Advanced disclosure (codec, quality, folder) is expanded.
    pub advanced_open: bool,
}

impl ExportState {
    /// Opens on the sensible defaults for `project_name` and `duration`.
    pub fn new(project_name: &str, duration: f64, capabilities: Capabilities) -> Self {
        Self {
            open: false,
            phase: Phase::Setup,
            preset: Preset::Web,
            quality: Quality::Balanced,
            codec: capabilities.preferred(),
            capabilities,
            filename: TextEdit::new(default_filename(project_name)),
            output_dir: String::from("~/Movies/ezdit"),
            duration: duration.max(0.0),
            progress: Progress::default(),
            result: None,
            error: None,
            has_captions: false,
            export_captions: true,
            advanced_open: false,
        }
    }

    /// Records whether the project has captions. The app calls this when opening
    /// the card; hiding the toggle (and unticking it) follows when there are none.
    pub fn set_has_captions(&mut self, has: bool) {
        self.has_captions = has;
        if !has {
            self.export_captions = false;
        }
    }

    /// True when the GIF preset is selected.
    #[must_use]
    pub fn is_gif(&self) -> bool {
        self.preset.is_gif()
    }

    /// `"GIF"` for the GIF preset, otherwise `"MP4"`.
    #[must_use]
    pub fn format_name(&self) -> &'static str {
        if self.is_gif() { "GIF" } else { "MP4" }
    }

    /// Whether an `.srt` sidecar should be written: captions exist, the toggle
    /// is on, and the output is a video container (GIF has no caption track).
    #[must_use]
    pub fn wants_subtitles(&self) -> bool {
        self.has_captions && self.export_captions && !self.is_gif()
    }

    /// Opens the card and re-arms the setup phase.
    pub fn open(&mut self) {
        self.open = true;
        self.reset();
    }

    /// Returns to an untouched setup form.
    pub fn reset(&mut self) {
        self.phase = Phase::Setup;
        self.progress = Progress::default();
        self.result = None;
        self.error = None;
        self.advanced_open = false;
    }

    /// Output dimensions for the current preset.
    pub fn size(&self) -> (u32, u32) {
        self.preset.size()
    }

    /// Frame count for the current preset at the timeline duration.
    pub fn frames(&self) -> u64 {
        (self.duration * f64::from(self.preset.fps())).round() as u64
    }

    /// Rough file size estimate.
    pub fn estimate_bytes(&self) -> u64 {
        let (w, h) = self.size();
        let bits = self.quality.bitrate(w * h, self.preset.fps());
        (bits as f64 * self.duration / 8.0) as u64
    }

    /// The full output path shown in the card.
    pub fn output_path(&self) -> String {
        format!(
            "{}/{}",
            self.output_dir.trim_end_matches('/'),
            self.filename.text.trim()
        )
    }

    /// Applies a local UI message. The app handles [`Msg::Start`], [`Msg::Reveal`] and
    /// [`Msg::ChooseOutput`] itself (worker, file manager, native picker).
    pub fn apply(&mut self, msg: Msg) {
        match msg {
            Msg::SelectPreset(preset) => {
                self.preset = preset;
                if preset.is_gif() {
                    self.codec = Codec::Gif;
                } else if self.codec == Codec::Gif {
                    self.codec = self.capabilities.preferred();
                }
                // The file name follows the preset: `.gif` for GIF, `.mp4` otherwise.
                let name = with_extension(&self.filename.text.clone(), preset.extension());
                self.filename = TextEdit::new(name);
            }
            Msg::ToggleCaptions(on) => {
                if self.has_captions {
                    self.export_captions = on;
                }
            }
            Msg::ToggleAdvanced => self.advanced_open = !self.advanced_open,
            Msg::SelectQuality(quality) => self.quality = quality,
            Msg::SelectCodec(codec) => {
                if self.capabilities.supports(codec) {
                    self.codec = codec;
                }
            }
            Msg::Start | Msg::Retry => {
                self.phase = Phase::Exporting;
                self.progress = Progress::default();
                self.result = None;
                self.error = None;
            }
            Msg::Cancel => self.reset(),
            Msg::ExportAnother => self.reset(),
            Msg::Tick {
                ratio,
                eta,
                done,
                total,
                fps,
                stage,
            } => {
                self.progress = Progress {
                    // Never let a retry/fallback restart move the bar back.
                    ratio: self.progress.ratio.max(ratio.clamp(0.0, 1.0)),
                    eta,
                    done_frames: done,
                    total_frames: total,
                    fps,
                    stage: stage.unwrap_or(self.progress.stage),
                };
            }
            Msg::Complete(summary) => {
                self.progress.ratio = 1.0;
                self.result = Some(summary);
                self.phase = Phase::Done;
            }
            Msg::Fail(message) => {
                self.error = Some(message);
                self.phase = Phase::Error;
            }
            Msg::Reveal | Msg::ChooseOutput => {}
        }
    }

    fn title(&self) -> &'static str {
        match self.phase {
            Phase::Setup => "Export video",
            Phase::Exporting => "Exporting video",
            Phase::Done => "Export complete",
            Phase::Error => "Export failed",
        }
    }
}

/// User intent from the export card.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// Pick a preset.
    SelectPreset(Preset),
    /// Pick a quality.
    SelectQuality(Quality),
    /// Expand or collapse the Advanced disclosure.
    ToggleAdvanced,
    /// Toggle the `.srt` captions sidecar (ignored when the project has no captions).
    ToggleCaptions(bool),
    /// Pick an encoder; ignored when the probe did not find it.
    SelectCodec(Codec),
    /// Start encoding the current settings.
    Start,
    /// Abort the worker; the project is untouched.
    Cancel,
    /// Native "choose folder" dialog.
    ChooseOutput,
    /// Show the finished file in the OS file manager.
    Reveal,
    /// Return to the setup form after a success.
    ExportAnother,
    /// Retry after a failure.
    Retry,
    /// Worker progress.
    Tick {
        /// Whole-export completed fraction.
        ratio: f64,
        /// Seconds remaining.
        eta: Option<f64>,
        /// Frames written.
        done: u64,
        /// Total frames in the export.
        total: u64,
        /// Smoothed encode rate, frames per second.
        fps: f64,
        /// Worker stage.
        stage: Option<Stage>,
    },
    /// Worker success.
    Complete(Summary),
    /// Worker failure.
    Fail(String),
}

/// Turns a project name into a safe `.mp4` file name.
pub fn default_filename(project_name: &str) -> String {
    let stem: String = project_name
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let stem = stem.trim_matches('-').to_ascii_lowercase();
    if stem.is_empty() {
        String::from("untitled.mp4")
    } else {
        format!("{stem}.mp4")
    }
}

/// Replaces a known video/GIF extension (case-insensitively) with `extension`.
fn with_extension(name: &str, extension: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    let stem = [".mp4", ".webm", ".mov", ".mkv", ".gif"]
        .iter()
        .find(|suffix| lower.ends_with(**suffix))
        .map_or(trimmed, |suffix| &trimmed[..trimmed.len() - suffix.len()])
        .trim_end();
    let stem = if stem.is_empty() { "untitled" } else { stem };
    format!("{stem}.{extension}")
}

/// Renders the card. `None` while closed.
///
/// `edit` resolves the editable file name; `on` receives every [`Msg`], `close` dismisses.
pub fn view<S: 'static>(
    state: &ExportState,
    close: fn(&mut S),
    edit: fn(&mut S) -> &mut TextEdit,
    on: impl Fn(&mut S, Msg) + Clone + 'static,
) -> Option<El> {
    if !state.open {
        return None;
    }
    let body = match state.phase {
        Phase::Setup => setup_body(state, edit, &on),
        Phase::Exporting => exporting_body(state),
        Phase::Done => done_body(state),
        Phase::Error => error_body(state),
    };
    let footer = footer(state, close, &on);
    ui::dialog(true, state.title(), 540.0, body, Some(footer), close)
}

fn setup_body<S: 'static>(
    state: &ExportState,
    edit: fn(&mut S) -> &mut TextEdit,
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let p = palette();
    let (width, height) = state.size();

    let mut presets = col().w_full().gap(6.0);
    for chunk in Preset::ALL.chunks(3) {
        let mut preset_row = row().w_full().gap(6.0);
        for &preset in chunk {
            let handler = on.clone();
            preset_row = preset_row.child(common::option_tile(
                format!("export/preset/{}", preset.id()),
                preset.label(),
                preset.hint(),
                preset == state.preset,
                true,
                move |s| handler(s, Msg::SelectPreset(preset)),
            ));
        }
        presets = presets.child(preset_row);
    }

    // Permanently-disabled codec tiles are hidden entirely: one-click export
    // only ever offers codecs this device can actually encode.
    let mut codecs = row().w_full().gap(6.0);
    let mut supported_codecs = 0usize;
    for codec in Codec::ALL {
        if !state.capabilities.supports(codec) {
            continue;
        }
        supported_codecs += 1;
        let handler = on.clone();
        codecs = codecs.child(common::option_tile(
            format!("export/codec/{}", codec.id()),
            codec.label(),
            "Available",
            codec == state.codec,
            true,
            move |s| handler(s, Msg::SelectCodec(codec)),
        ));
    }

    let quality_index = Quality::ALL
        .iter()
        .position(|quality| *quality == state.quality)
        .unwrap_or(1);
    let quality_handler = on.clone();
    let quality = ui::segmented(
        &["Compact", "Balanced", "Best"],
        quality_index,
        move |s, index| {
            if let Some(next) = Quality::ALL.get(index) {
                quality_handler(s, Msg::SelectQuality(*next));
            }
        },
    );

    let choose = on.clone();
    let reveal = on.clone();
    let path_row = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .h(30.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.field)
                .border(1.0, p.line)
                .items_center()
                .child(
                    text(state.output_path())
                        .font(TextStyle::new(11.0, 450.0).mono())
                        .color(p.muted)
                        .truncate(),
                ),
        )
        .child(keyed(
            "export/choose",
            ui::button("Choose…", Variant::Secondary, Size::Sm, move |s| {
                choose(s, Msg::ChooseOutput)
            }),
        ))
        .child(keyed(
            "export/reveal",
            ui::button_with_icon(
                &crate::icons::FolderOpen,
                "Reveal",
                Variant::Ghost,
                Size::Sm,
                move |s| reveal(s, Msg::Reveal),
            ),
        ));

    let filename = el()
        .h(30.0)
        .px(8.0)
        .radius(6.0)
        .fill(p.field)
        .border(1.0, p.line)
        .items_center()
        .child(
            rune::text_input(&state.filename, TextStyle::new(11.5, 450.0).mono())
                .key("export/filename")
                .label("File name")
                .grow(1.0)
                .single_line()
                .placeholder("untitled.mp4", p.ghost)
                .on_edit(edit),
        );

    // One-click by default: preset chips and the big Export button. Codec,
    // quality and folder live under Advanced.
    let mut body = col()
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(
                    el().size(44.0, 32.0)
                        .radius(4.0)
                        .fill(p.panel)
                        .border(1.0, p.line_strong)
                        .items_center()
                        .justify_center()
                        .child(rune::icon(&crate::icons::Film, 15.0).color(p.faint)),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(state.filename.text.trim())
                                .font(TextStyle::new(11.5, 500.0))
                                .color(p.ink)
                                .truncate(),
                        )
                        .child(
                            text(format!(
                                "{} · {}×{} · {} · {}",
                                common::clock(state.duration),
                                width,
                                height,
                                state.format_name(),
                                state.codec.label()
                            ))
                            .font(TextStyle::new(10.0, 430.0))
                            .color(p.faint)
                            .truncate(),
                        ),
                ),
        )
        .child(common::section("Preset"))
        .child(presets);

    let advanced_toggle = on.clone();
    body = body.child(ui::section_header(
        "export/advanced",
        "Advanced",
        state.advanced_open,
        move |s| advanced_toggle(s, Msg::ToggleAdvanced),
    ));
    if state.advanced_open {
        body = body.child(
            col()
                .w_full()
                .gap(12.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(common::section("Encoder"))
                        .child(
                            text(if state.is_gif() {
                                "Software · palette GIF".to_owned()
                            } else {
                                state.capabilities.badge().to_owned()
                            })
                            .font(TextStyle::new(9.5, 430.0))
                            .color(p.faint)
                            .truncate(),
                        ),
                )
                .child(if state.is_gif() {
                    common::note(
                        "Animated GIF: adaptive palette, Bayer dithering and an infinite loop. \
                         Capped at 720p and 15 fps, with no audio track.",
                    )
                } else if supported_codecs == 0 {
                    common::note("No video encoder available on this device.")
                } else {
                    codecs
                })
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .items_end()
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(6.0)
                                .child(common::section("Quality"))
                                .child(quality)
                                .child(
                                    text(state.quality.hint())
                                        .font(TextStyle::new(10.0, 430.0))
                                        .color(p.faint)
                                        .wrap(),
                                ),
                        )
                        .child(
                            col()
                                .w(120.0)
                                .gap(4.0)
                                .child(common::section("Estimated size"))
                                .child(
                                    text(format!("~{}", common::bytes(state.estimate_bytes())))
                                        .font(TextStyle::new(13.0, 500.0).mono())
                                        .color(p.ink)
                                        .truncate(),
                                ),
                        ),
                )
                .child(common::field("File name", filename))
                .child(common::field("Output folder", path_row))
                .child(common::stat_row(vec![
                    common::stat("Duration", common::clock(state.duration)),
                    common::stat("Frames", state.frames().to_string()),
                    common::stat("Resolution", format!("{width}×{height}")),
                    common::stat("Range", "SDR · Rec.709"),
                ]))
                .child(common::note(
                    "A deterministic offline render: every frame is composited at its exact \
                     timestamp. Cancelling leaves the project untouched.",
                )),
        );
    }
    body
}

fn exporting_body(state: &ExportState) -> El {
    let p = palette();
    let frames = if state.progress.total_frames > 0 {
        state.progress.total_frames
    } else {
        state.frames().max(1)
    };
    let done = state.progress.done_frames.min(frames);
    let fps_text = if state.progress.stage == Stage::Video && state.progress.fps > 0.0 {
        format!("{:.0} fps", state.progress.fps)
    } else {
        String::new()
    };
    col()
        .w_full()
        .gap(14.0)
        .padding(4.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(common::dot(p.steel))
                .child(
                    text(format!(
                        "{} · Encoding {} · {}",
                        state.progress.stage.label(),
                        state.preset.label(),
                        state.codec.label()
                    ))
                    .font(TextStyle::new(11.5, 480.0))
                    .color(p.ink)
                    .truncate(),
                ),
        )
        .child(common::progress_bar(
            "export/progress",
            "Export progress",
            state.progress.ratio,
        ))
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text(common::eta(state.progress.eta))
                        .font(TextStyle::new(10.5, 430.0))
                        .color(p.faint),
                )
                .child(
                    text(fps_text)
                        .font(TextStyle::new(10.5, 450.0).mono())
                        .color(p.faint),
                )
                .child(
                    text(format!("{done} / {frames} frames"))
                        .font(TextStyle::new(10.5, 450.0).mono())
                        .color(p.faint),
                ),
        )
        .child(common::note(
            "Every frame is composited at its exact timestamp. Cancelling stops the worker and \
             leaves the project untouched.",
        ))
}

fn done_body(state: &ExportState) -> El {
    let p = palette();
    let (width, height) = state.size();
    let Some(result) = &state.result else {
        return common::alert("The export finished without a result.", p.warning);
    };
    let mut body = col()
        .w_full()
        .gap(12.0)
        .child(
            col()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(6.0)
                .child(
                    el().size(40.0, 40.0)
                        .radius(20.0)
                        .fill(p.success_soft)
                        .border(1.0, p.success.alpha(0.35))
                        .items_center()
                        .justify_center()
                        .child(rune::icon(&crate::icons::Check, 18.0).color(p.success)),
                )
                .child(
                    text(result.filename.clone())
                        .font(TextStyle::new(14.0, 540.0))
                        .color(p.ink)
                        .truncate(),
                )
                .child(
                    text(format!(
                        "{} · {} frames · {}",
                        common::bytes(result.bytes),
                        result.frames,
                        result.codec.name().to_ascii_uppercase()
                    ))
                    .font(TextStyle::new(11.0, 430.0))
                    .color(p.muted),
                ),
        )
        .child(common::stat_row(vec![
            common::stat("Resolution", format!("{width}×{height}")),
            common::stat("Size", common::bytes(result.bytes)),
            common::stat(
                "Render time",
                format!("{:.1}s", result.millis as f64 / 1000.0),
            ),
            common::stat("Codec", result.codec.label()),
        ]));
    for warning in &result.warnings {
        body = body.child(common::alert(warning.clone(), p.warning));
    }
    body.child(common::note(
        "The file is on disk. Reveal opens the containing folder.",
    ))
}

fn error_body(state: &ExportState) -> El {
    let p = palette();
    col()
        .w_full()
        .gap(12.0)
        .child(common::alert(
            state
                .error
                .clone()
                .unwrap_or_else(|| String::from("The export could not be completed.")),
            p.danger,
        ))
        .child(common::note(
            "Try a smaller preset or H.264. If the encoder is unavailable, switch to software \
             encoding in Settings and export again.",
        ))
}

fn footer<S: 'static>(
    state: &ExportState,
    close: fn(&mut S),
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let p = palette();
    let start = on.clone();
    let cancel = on.clone();
    let again = on.clone();
    let reveal = on.clone();
    let retry = on.clone();
    let start_label = if state.is_gif() {
        "Export GIF"
    } else {
        "Export MP4"
    };
    match state.phase {
        Phase::Setup => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(
                text(format!("{} · deterministic render", state.format_name()))
                    .font(TextStyle::new(10.0, 430.0))
                    .color(p.faint)
                    .truncate(),
            )
            .child(el().grow(1.0))
            .child(ui::button("Cancel", Variant::Ghost, Size::Sm, move |s| {
                close(s)
            }))
            .child(keyed(
                "export/start",
                ui::button_with_icon(
                    &crate::icons::Download,
                    start_label,
                    Variant::Primary,
                    Size::Lg,
                    move |s| start(s, Msg::Start),
                ),
            )),
        Phase::Exporting => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(common::dot(p.steel))
            .child(
                text("Rendering offline · cancelling keeps the project untouched")
                    .font(TextStyle::new(10.0, 430.0))
                    .color(p.faint)
                    .truncate(),
            )
            .child(el().grow(1.0))
            .child(keyed(
                "export/cancel",
                ui::button("Cancel export", Variant::Danger, Size::Sm, move |s| {
                    cancel(s, Msg::Cancel)
                }),
            )),
        Phase::Done => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(keyed(
                "export/again",
                ui::button("Export another", Variant::Ghost, Size::Sm, move |s| {
                    again(s, Msg::ExportAnother)
                }),
            ))
            .child(el().grow(1.0))
            .child(ui::button("Done", Variant::Ghost, Size::Sm, move |s| {
                close(s)
            }))
            .child(keyed(
                "export/show",
                ui::button_with_icon(
                    &crate::icons::FolderOpen,
                    "Reveal",
                    Variant::Primary,
                    Size::Sm,
                    move |s| reveal(s, Msg::Reveal),
                ),
            )),
        Phase::Error => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(ui::button("Close", Variant::Ghost, Size::Sm, move |s| {
                close(s)
            }))
            .child(el().grow(1.0))
            .child(keyed(
                "export/retry",
                ui::button_with_icon(
                    &crate::icons::Undo,
                    "Try again",
                    Variant::Primary,
                    Size::Sm,
                    move |s| retry(s, Msg::Retry),
                ),
            )),
    }
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime, el};

    use super::*;

    struct Harness {
        export: ExportState,
        click: Option<Msg>,
    }

    fn close(state: &mut Harness) {
        state.export.open = false;
    }

    fn edit(state: &mut Harness) -> &mut TextEdit {
        &mut state.export.filename
    }

    fn view(state: &Harness, _cx: &mut Cx<Harness>) -> El {
        let mut root = el().w_full().h_full().fill(palette().canvas);
        if let Some(dialog) = super::view(&state.export, close, edit, |s, msg| {
            s.export.apply(msg.clone());
            s.click = Some(msg);
        }) {
            root = root.child(dialog);
        }
        root
    }

    fn runtime() -> Runtime<Harness> {
        let export = ExportState::new(
            "Demo Project",
            62.0,
            Capabilities {
                h264: true,
                hevc: true,
                av1: false,
                gif: true,
                encoder_badge: "Hardware · NVENC",
            },
        );
        let mut state = Harness {
            export,
            click: None,
        };
        state.export.open();
        let mut rt = Runtime::new(state, view, (900.0, 700.0), Env::new(true, 1.0));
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
    fn default_filename_is_safe() {
        assert_eq!(default_filename("My Demo #1"), "my-demo--1.mp4");
        assert_eq!(default_filename("   "), "untitled.mp4");
    }

    #[test]
    fn size_estimate_stays_in_a_believable_range() {
        let state = ExportState::new(
            "Demo",
            62.0,
            Capabilities {
                h264: true,
                hevc: true,
                av1: false,
                gif: true,
                encoder_badge: "Hardware · NVENC",
            },
        );
        let bytes = state.estimate_bytes();
        // ~14 Mbps at 1080p60 balanced: 62 s is roughly 100 MB.
        assert!(
            (50_000_000..400_000_000).contains(&bytes),
            "estimate is {bytes} bytes"
        );
    }

    #[test]
    fn capabilities_pick_the_best_available_codec() {
        assert_eq!(Capabilities::default().preferred(), Codec::H264);
        let hevc_only = Capabilities {
            h264: false,
            hevc: true,
            av1: false,
            gif: true,
            encoder_badge: "Software",
        };
        assert_eq!(hevc_only.preferred(), Codec::Hevc);
        assert!(hevc_only.supports(Codec::Gif));
        let none = Capabilities {
            h264: false,
            hevc: false,
            av1: false,
            gif: false,
            encoder_badge: "Software",
        };
        assert_eq!(none.preferred(), Codec::H264);
        assert!(!none.supports(Codec::Gif));
        assert_eq!(none.badge(), "Software");
        assert_eq!(
            Capabilities {
                encoder_badge: "Hardware · NVENC",
                ..Capabilities::default()
            }
            .badge(),
            "Hardware · NVENC"
        );
    }

    #[test]
    fn setup_renders_presets_and_unavailable_codecs_are_inert() {
        let mut rt = runtime();
        for key in [
            "dialog/Export video",
            "export/preset/web",
            "export/preset/vertical",
            "export/preset/square",
            "export/preset/720p",
            "export/preset/archive",
            "export/preset/gif",
            "export/start",
            "export/advanced",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        // One-click by default: codec, quality and folder sit under Advanced,
        // and codecs this device cannot encode are not rendered at all.
        assert!(rt.find("export/codec/h264").is_none());
        assert!(rt.find("export/filename").is_none());
        tap(&mut rt, "export/advanced");
        assert!(rt.state.export.advanced_open);
        for key in [
            "export/codec/h264",
            "export/codec/hevc",
            "export/filename",
            "export/choose",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        assert!(
            rt.find("export/codec/av1").is_none(),
            "unsupported codecs are hidden, not rendered disabled"
        );

        tap(&mut rt, "export/preset/vertical");
        assert_eq!(rt.state.export.preset, Preset::Vertical);
        assert_eq!(rt.state.export.size(), (1080, 1920));

        tap(&mut rt, "export/preset/square");
        assert_eq!(rt.state.export.size(), (1080, 1080));
        tap(&mut rt, "export/preset/720p");
        assert_eq!(rt.state.export.size(), (1280, 720));

        tap(&mut rt, "export/codec/hevc");
        assert_eq!(rt.state.export.codec, Codec::Hevc);

        // The GIF preset selects the GIF codec and renames the file to `.gif`;
        // going back to a video preset restores H.264 + `.mp4`.
        tap(&mut rt, "export/preset/gif");
        assert_eq!(rt.state.export.preset, Preset::Gif);
        assert!(rt.state.export.is_gif());
        assert_eq!(rt.state.export.codec, Codec::Gif);
        assert_eq!(rt.state.export.size(), (1280, 720));
        assert_eq!(rt.state.export.preset.fps(), 15);
        assert!(
            rt.state.export.filename.text.ends_with(".gif"),
            "{}",
            rt.state.export.filename.text
        );
        tap(&mut rt, "export/preset/web");
        assert_eq!(rt.state.export.codec, Codec::H264);
        assert!(
            rt.state.export.filename.text.ends_with(".mp4"),
            "{}",
            rt.state.export.filename.text
        );
    }

    #[test]
    fn export_dialog_has_no_srt_sidecar_toggle() {
        let mut rt = runtime();
        assert!(rt.find("export/captions").is_none());

        rt.update(|s, _| s.export.set_has_captions(true));
        rt.frame(0.2);
        tap(&mut rt, "export/advanced");
        assert!(
            rt.find("export/captions").is_none(),
            "captions are burned into video; no .srt sidecar toggle is offered"
        );
        assert!(rt.find("toggle/Export captions (.srt)").is_none());
    }

    #[test]
    fn start_progress_cancel_and_completion_flow() {
        let mut rt = runtime();
        tap(&mut rt, "export/start");
        assert_eq!(rt.state.export.phase, Phase::Exporting);
        assert!(rt.find("export/progress").is_some());
        assert!(rt.find("export/cancel").is_some());

        rt.update(|s, _| {
            s.export.apply(Msg::Tick {
                ratio: 0.4,
                eta: Some(12.0),
                done: 1488,
                total: 3720,
                fps: 124.0,
                stage: Some(Stage::Video),
            });
        });
        rt.frame(0.3);
        assert!((rt.state.export.progress.ratio - 0.4).abs() < f64::EPSILON);

        tap(&mut rt, "export/cancel");
        assert_eq!(rt.state.export.phase, Phase::Setup);
        assert!(rt.find("dialog/Export video").is_some());
    }

    #[test]
    fn done_and_error_states_show_their_actions() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.export.apply(Msg::Complete(Summary {
                filename: String::from("demo.mp4"),
                bytes: 42_000_000,
                frames: 3720,
                codec: Codec::H264,
                millis: 8200,
                warnings: Vec::new(),
            }));
        });
        rt.frame(0.2);
        assert!(rt.find("dialog/Export complete").is_some());
        assert!(rt.find("export/again").is_some());
        assert!(rt.find("export/show").is_some());

        rt.update(|s, _| {
            s.export
                .apply(Msg::Fail(String::from("The GPU encoder disappeared.")));
        });
        rt.frame(0.3);
        assert!(rt.find("dialog/Export failed").is_some());
        assert!(rt.find("export/retry").is_some());
    }

    #[test]
    fn pressing_the_card_body_does_not_dismiss_the_scrim() {
        let mut rt = runtime();
        let (rect, _) = rt.presented("dialog/Export video").expect("card rect");
        // A point on the card's header, away from the close button.
        rt.pointer_down(rect[0] + 80.0, rect[1] + 18.0);
        rt.pointer_up(rect[0] + 80.0, rect[1] + 18.0);
        rt.frame(0.2);
        assert!(
            rt.state.export.open,
            "a card press must not reach the scrim"
        );
    }

    #[test]
    fn pressing_outside_the_card_dismisses() {
        let mut rt = runtime();
        rt.pointer_down(20.0, 20.0);
        rt.pointer_up(20.0, 20.0);
        rt.frame(0.2);
        assert!(!rt.state.export.open, "the scrim closes the dialog");
    }

    #[test]
    fn escape_closes_the_card() {
        let mut rt = runtime();
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.2);
        assert!(!rt.state.export.open);
    }

    /// Visual sanity check for the card. Run with:
    /// `cargo test -p ezdit-app export_dialog_png -- --ignored --nocapture`
    #[test]
    #[ignore = "writes a PNG for visual review"]
    fn export_dialog_png() {
        use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};

        let mut rt = runtime();
        let gpu = Gpu::headless();
        let (w, h) = (900u32, 760u32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, w, h);
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let rgba = target.read(&gpu.device);
        let path = std::path::Path::new("/tmp/opencode/export-dialog.png");
        write_png(path, w, h, &rgba).expect("png");
        assert!(std::fs::metadata(path).expect("png exists").len() > 8192);
    }
}
