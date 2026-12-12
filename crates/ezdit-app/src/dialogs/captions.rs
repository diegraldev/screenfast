//! Caption generation: audio summary, Hex status, language, progress and result.
//!
//! Transcription runs outside the UI thread. The app answers [`Msg::Refresh`] and
//! [`Msg::Generate`] and drives [`CaptionsState::working`], [`CaptionsState::complete`] and
//! [`CaptionsState::fail`]; those helpers are what the tests move through so the visual states
//! match the worker's real transitions.

use ezdit_ml::{HexError, HexStatus};
use rune::tok::TextStyle;
use rune::{El, col, el, row, text};

use crate::theme::palette;
use crate::ui::{self, Size, Variant};

use super::common;
use super::common::keyed;

/// Languages offered in the picker. `auto` lets Hex decide.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("auto", "Auto detect"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("pt", "Portuguese"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("zh", "Chinese"),
    ("ko", "Korean"),
];

/// Audible material on the timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioSummary {
    /// Number of audible clips.
    pub clips: usize,
    /// Total duration in seconds.
    pub duration: f64,
}

/// Which stage the card is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    /// Configure the language and generate.
    #[default]
    Setup,
    /// Audio is being mixed and transcribed.
    Working,
    /// Captions were added to the timeline.
    Done,
    /// A stage failed.
    Error,
}

/// The result of probing Hex for the captions dialog.
pub type HexProbe = std::result::Result<HexStatus, HexError>;

/// A finished transcription.
#[derive(Clone, Debug, PartialEq)]
pub struct Result {
    /// Captions added.
    pub count: usize,
    /// Word timings written.
    pub words: usize,
    /// Audio duration transcribed.
    pub duration: f64,
    /// Detected language label.
    pub language: String,
    /// Non-fatal warnings.
    pub warnings: Vec<String>,
}

/// Everything the captions card reads.
pub struct CaptionsState {
    /// Whether the card is mounted.
    pub open: bool,
    /// Current stage.
    pub phase: Phase,
    /// Index into [`LANGUAGES`].
    pub language: usize,
    /// Whether the language listbox is open.
    pub language_open: bool,
    /// Whether the Advanced disclosure (language picker) is expanded.
    pub advanced_open: bool,
    /// Hex connection snapshot; `None` while checking.
    pub status: Option<HexProbe>,
    /// Last transcription error.
    pub error: Option<String>,
    /// Audible clips on the timeline; `None` when there is nothing to transcribe.
    pub summary: Option<AudioSummary>,
    /// Existing captions on the project.
    pub existing: usize,
    /// Live generation progress.
    pub progress: f64,
    /// Current worker step.
    pub message: String,
    /// Result once done.
    pub result: Option<Result>,
}

impl CaptionsState {
    /// A card for `summary`, with `existing` captions already on the project.
    pub fn new(summary: Option<AudioSummary>, existing: usize, status: Option<HexProbe>) -> Self {
        Self {
            open: false,
            phase: Phase::Setup,
            language: 0,
            language_open: false,
            advanced_open: false,
            status,
            error: None,
            summary,
            existing,
            progress: 0.0,
            message: String::from("Mixing timeline audio"),
            result: None,
        }
    }

    /// Opens the card on a clean setup form and asks for a fresh Hex probe.
    pub fn open(&mut self) {
        self.open = true;
        self.status = None;
        self.reset();
    }

    /// Returns to setup.
    pub fn reset(&mut self) {
        self.phase = Phase::Setup;
        self.error = None;
        self.progress = 0.0;
        self.message = String::from("Mixing timeline audio");
        self.result = None;
        self.language_open = false;
        self.advanced_open = false;
    }

    /// Whether Hex can accept a transcription request right now.
    pub fn ready(&self) -> bool {
        match &self.status {
            Some(Ok(status)) => status.can_transcribe(),
            _ => false,
        }
    }

    /// The selected language code (`auto` for detection).
    pub fn language_code(&self) -> &'static str {
        LANGUAGES
            .get(self.language)
            .map_or("auto", |language| language.0)
    }

    /// The selected language label.
    pub fn language_label(&self) -> &'static str {
        LANGUAGES
            .get(self.language)
            .map_or("Auto detect", |language| language.1)
    }

    /// Enters the transcription stage.
    pub fn working(&mut self) {
        self.phase = Phase::Working;
        self.progress = 0.0;
        self.message = String::from("Mixing timeline audio");
        self.error = None;
        self.result = None;
    }

    /// Records transcription progress.
    pub fn tick(&mut self, ratio: f64, message: impl Into<String>) {
        self.progress = ratio.clamp(0.0, 1.0);
        let message = message.into();
        if !message.is_empty() {
            self.message = message;
        }
    }

    /// Finishes with captions added to the project.
    pub fn complete(&mut self, result: Result) {
        self.phase = Phase::Done;
        self.progress = 1.0;
        self.result = Some(result);
    }

    /// Fails the current stage.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.phase = Phase::Error;
    }

    /// Applies local UI messages. The app handles probing and generation itself.
    pub fn apply(&mut self, msg: Msg) {
        match msg {
            Msg::ToggleAdvanced => self.advanced_open = !self.advanced_open,
            Msg::ToggleLanguage => self.language_open = !self.language_open,
            Msg::CloseLanguage => self.language_open = false,
            Msg::SelectLanguage(index) => {
                if index < LANGUAGES.len() {
                    self.language = index;
                }
                self.language_open = false;
            }
            Msg::GenerateAgain | Msg::Cancel => self.reset(),
            Msg::Refresh | Msg::StartHex => self.status = None,
            Msg::OpenHexDownload => {}
            Msg::Generate | Msg::Retry => self.working(),
        }
    }

    fn title(&self) -> &'static str {
        match self.phase {
            Phase::Setup => "Generate captions",
            Phase::Working => "Generating captions",
            Phase::Done => "Captions ready",
            Phase::Error => "Captions could not be generated",
        }
    }

    fn description(&self) -> Option<&'static str> {
        match self.phase {
            Phase::Setup => Some(
                "ScreenFast uses Hex for local, GPU-accelerated transcription on this device \
                 and lays word-level captions onto the track. Nothing is uploaded.",
            ),
            Phase::Working => Some("Mixing the audible clips, then asking Hex to transcribe them."),
            Phase::Done | Phase::Error => None,
        }
    }
}

/// User intent from the captions card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Msg {
    /// Open or close the language list.
    ToggleLanguage,
    /// Dismiss the language list.
    CloseLanguage,
    /// Expand or collapse the Advanced disclosure.
    ToggleAdvanced,
    /// Pick a language by index.
    SelectLanguage(usize),
    /// Probe Hex again after it was installed or configure it.
    Refresh,
    /// Start the installed Hex (`hex start`) and re-probe it.
    StartHex,
    /// Open Hex's official download page in the browser.
    OpenHexDownload,
    /// Transcribe the timeline with Hex.
    Generate,
    /// Abort the running stage.
    Cancel,
    /// Return to setup after success.
    GenerateAgain,
    /// Retry the failed stage.
    Retry,
}

/// Primary action label for the setup footer.
fn generate_label(state: &CaptionsState) -> &'static str {
    if state.existing > 0 {
        "Replace captions"
    } else {
        "Generate captions"
    }
}

/// Renders the card. `None` while closed.
///
/// `close_language` lets [`crate::ui::select`] dismiss its popup when the scrim is clicked.
pub fn view<S: 'static>(
    state: &CaptionsState,
    close: fn(&mut S),
    close_language: fn(&mut S),
    on: impl Fn(&mut S, Msg) + Clone + 'static,
) -> Option<El> {
    if !state.open {
        return None;
    }
    let body = match state.phase {
        Phase::Setup => setup_body(state, close_language, &on),
        Phase::Working => working_body(state),
        Phase::Done => done_body(state),
        Phase::Error => error_body(state, &on),
    };
    let mut content = col().w_full().gap(10.0);
    if let Some(description) = state.description() {
        content = content.child(
            text(description)
                .font(TextStyle::new(10.5, 430.0))
                .color(palette().faint)
                .wrap(),
        );
    }
    content = content.child(body);
    ui::dialog(
        true,
        state.title(),
        540.0,
        content,
        Some(footer(state, close, &on)),
        close,
    )
}

fn summary_card(state: &CaptionsState) -> El {
    let p = palette();
    let (title, detail) = match state.summary {
        Some(summary) => (
            format!(
                "{} audible clip{} · {}",
                summary.clips,
                if summary.clips == 1 { "" } else { "s" },
                common::clock(summary.duration)
            ),
            String::from("The full timeline is mixed to 16 kHz mono before transcription."),
        ),
        None => (
            String::from("No audible audio on the timeline"),
            String::from(
                "Import a recording with a microphone or system audio, add a voiceover, or unmute \
                 the audio track.",
            ),
        ),
    };
    let mut card = row()
        .w_full()
        .items_center()
        .gap(10.0)
        .padding(10.0)
        .radius(6.0)
        .fill(p.surface)
        .border(1.0, p.line)
        .child(
            el().size(34.0, 34.0)
                .radius(6.0)
                .fill(p.panel)
                .border(1.0, p.line_strong)
                .items_center()
                .justify_center()
                .child(rune::icon(&crate::icons::Music, 15.0).color(p.muted)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(title)
                        .font(TextStyle::new(11.5, 500.0))
                        .color(p.ink)
                        .truncate(),
                )
                .child(
                    text(detail)
                        .font(TextStyle::new(10.0, 430.0))
                        .color(p.faint)
                        .wrap(),
                ),
        );
    if state.existing > 0 {
        card = card.child(ui::badge(format!("{} existing", state.existing), p.warning));
    }
    card
}

fn hex_status_card(state: &CaptionsState) -> El {
    let p = palette();
    let (badge, tone, title, detail) = match &state.status {
        None => (
            "Checking",
            p.faint,
            String::from("Hex"),
            String::from("Looking for the Hex app on PATH…"),
        ),
        Some(Err(HexError::NotFound)) => (
            "Not found",
            p.danger,
            String::from("ScreenFast transcribes with Hex"),
            String::from(
                "ScreenFast uses Hex for local, GPU-accelerated transcription, and Hex isn't \
                 installed yet. Download Hex, open it once to install a speech model, then \
                 press Check again.",
            ),
        ),
        Some(Err(error)) => (
            "Unavailable",
            p.warning,
            String::from("Hex"),
            error.to_string(),
        ),
        Some(Ok(status)) => {
            let badge = if !status.running {
                "Stopped"
            } else if status.can_transcribe() {
                "Connected"
            } else {
                "Model missing"
            };
            let tone = if !status.can_transcribe() {
                p.warning
            } else if status.running {
                p.success
            } else {
                p.info
            };
            (badge, tone, status.summary(), status.detail())
        }
    };

    row()
        .key("hex/status")
        .role("group")
        .label("Hex status")
        .w_full()
        .items_center()
        .gap(10.0)
        .padding(10.0)
        .radius(6.0)
        .fill(p.surface)
        .border(1.0, p.line)
        .child(
            el().size(34.0, 34.0)
                .radius(6.0)
                .fill(p.panel)
                .border(1.0, p.line_strong)
                .items_center()
                .justify_center()
                .child(rune::icon(&crate::icons::Sparkles, 15.0).color(p.muted)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(
                            text(title)
                                .font(TextStyle::new(11.5, 520.0))
                                .color(p.ink)
                                .truncate(),
                        )
                        .child(ui::badge(badge, tone)),
                )
                .child(
                    text(detail)
                        .font(TextStyle::new(10.0, 430.0))
                        .color(p.faint)
                        .wrap(),
                ),
        )
}

/// Whether the Hex card needs a recovery action (download / start / re-check).
fn hex_needs_action(state: &CaptionsState) -> bool {
    match &state.status {
        None => true,
        Some(Err(_)) => true,
        Some(Ok(status)) => !status.running || !status.can_transcribe(),
    }
}

/// The recovery actions under the Hex card: download when missing, open when stopped.
fn hex_actions<S: 'static>(
    state: &CaptionsState,
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let refresh = on.clone();
    let start = on.clone();
    let download = on.clone();
    let mut actions = row().w_full().items_center().gap(8.0);
    match &state.status {
        Some(Err(HexError::NotFound)) => {
            actions = actions.child(keyed(
                "captions/hex-download",
                ui::button_with_icon(
                    &crate::icons::Download,
                    "Download Hex",
                    Variant::Primary,
                    Size::Sm,
                    move |s| download(s, Msg::OpenHexDownload),
                ),
            ));
        }
        Some(Ok(status)) if !status.running || !status.can_transcribe() => {
            actions = actions.child(keyed(
                "captions/hex-start",
                ui::button_with_icon(
                    &crate::icons::Play,
                    "Open Hex",
                    Variant::Primary,
                    Size::Sm,
                    move |s| start(s, Msg::StartHex),
                ),
            ));
        }
        _ => {}
    }
    actions = actions.child(keyed(
        "captions/hex-refresh",
        ui::button("Check again", Variant::Ghost, Size::Sm, move |s| {
            refresh(s, Msg::Refresh)
        }),
    ));
    actions
}

fn setup_body<S: 'static>(
    state: &CaptionsState,
    close_language: fn(&mut S),
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let p = palette();
    let mut body = col().w_full().gap(10.0).child(summary_card(state));

    if state.summary.is_none() {
        return body.child(common::alert(
            "There is nothing to transcribe yet. A screen-only capture with no microphone has no \
             audio; record again with the mic on, or import a voiceover.",
            p.warning,
        ));
    }

    body = body.child(hex_status_card(state));
    if hex_needs_action(state) {
        body = body.child(hex_actions(state, on));
    }

    let options: Vec<&'static str> = LANGUAGES.iter().map(|language| language.1).collect();
    let toggle = on.clone();
    let select = on.clone();
    let language = ui::select(
        "captions/language",
        state.language_label(),
        &options,
        state.language_open,
        move |s| toggle(s, Msg::ToggleLanguage),
        move |s, index| select(s, Msg::SelectLanguage(index)),
        close_language,
    );

    // One-click by default (Auto detect): the language picker lives under Advanced.
    let advanced_toggle = on.clone();
    body = body.child(ui::section_header(
        "captions/advanced",
        "Advanced",
        state.advanced_open,
        move |s| advanced_toggle(s, Msg::ToggleAdvanced),
    ));
    if state.advanced_open {
        body = body.child(
            col()
                .w_full()
                .gap(4.0)
                .child(common::section("Spoken language"))
                .child(language)
                .child(
                    text(
                        "Auto detect works for most takes. Choose a language if the result mixes them.",
                    )
                    .font(TextStyle::new(10.0, 430.0))
                    .color(p.faint)
                    .wrap(),
                ),
        );
    }

    if state.existing > 0 {
        body = body.child(common::note(format!(
            "Generating replaces the {} existing caption{} on this project. You can undo it \
             afterwards.",
            state.existing,
            if state.existing == 1 { "" } else { "s" }
        )));
    }

    body
}

fn working_body(state: &CaptionsState) -> El {
    let p = palette();
    let percent = (state.progress * 100.0).round() as u32;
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
                    text(state.message.clone())
                        .font(TextStyle::new(11.5, 500.0))
                        .color(p.ink)
                        .truncate(),
                ),
        )
        .child(common::progress_bar(
            "captions/progress",
            "Caption generation progress",
            state.progress,
        ))
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text(common::eta(None))
                        .font(TextStyle::new(10.5, 430.0))
                        .color(p.faint),
                )
                .child(
                    text(format!("{percent}%"))
                        .font(TextStyle::new(10.5, 450.0).mono())
                        .color(p.faint),
                ),
        )
        .child(common::note(
            "Hex runs the selected speech model on this device. The audio is removed when the \
             transcription finishes.",
        ))
}

fn done_body(state: &CaptionsState) -> El {
    let p = palette();
    let Some(result) = &state.result else {
        return common::alert("The transcription finished without a result.", p.warning);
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
                    text(format!(
                        "{} caption{} on the timeline",
                        result.count,
                        if result.count == 1 { "" } else { "s" }
                    ))
                    .font(TextStyle::new(14.0, 540.0))
                    .color(p.ink),
                )
                .child(
                    text(
                        "Word timings are preserved. Double-click a caption block to edit the \
                         words, or change style in the inspector.",
                    )
                    .font(TextStyle::new(10.5, 430.0))
                    .color(p.muted)
                    .wrap(),
                ),
        )
        .child(common::stat_row(vec![
            common::stat("Language", result.language.clone()),
            common::stat("Audio", common::clock(result.duration)),
            common::stat("Words", result.words.to_string()),
        ]));
    for warning in &result.warnings {
        body = body.child(common::alert(warning.clone(), p.warning));
    }
    body
}

fn error_body<S: 'static>(
    state: &CaptionsState,
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let p = palette();
    let mut body = col().w_full().gap(10.0).child(common::alert(
        state
            .error
            .clone()
            .unwrap_or_else(|| String::from("The captions could not be generated.")),
        p.danger,
    ));
    if state.status.is_some() {
        body = body.child(hex_status_card(state));
        if hex_needs_action(state) {
            body = body.child(hex_actions(state, on));
        }
    }
    body.child(common::note(
        "Hex 3.7 or later must be installed with a transcription model. Open Hex once to finish \
         setup, then try again.",
    ))
}

fn footer<S: 'static>(
    state: &CaptionsState,
    close: fn(&mut S),
    on: &(impl Fn(&mut S, Msg) + Clone + 'static),
) -> El {
    let p = palette();
    let generate = on.clone();
    let cancel = on.clone();
    let again = on.clone();
    let retry = on.clone();
    match state.phase {
        Phase::Setup => {
            let mut row_el = row().w_full().items_center().gap(8.0).child(ui::button(
                if state.summary.is_some() {
                    "Cancel"
                } else {
                    "Close"
                },
                Variant::Ghost,
                Size::Sm,
                close,
            ));
            if state.summary.is_some() {
                // Recovery actions (Download Hex / Open Hex / Check again) live under the
                // Hex card; the footer only carries Generate when Hex can transcribe.
                row_el = row_el.child(el().grow(1.0));
                if state.ready() {
                    let label = generate_label(state);
                    row_el = row_el.child(keyed(
                        "captions/generate",
                        ui::button_with_icon(
                            &crate::icons::Sparkles,
                            label,
                            Variant::Primary,
                            Size::Sm,
                            move |s| generate(s, Msg::Generate),
                        ),
                    ));
                }
            }
            row_el
        }
        Phase::Working => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(common::dot(p.steel))
            .child(
                text("Running on this device · keep the app open")
                    .font(TextStyle::new(10.0, 430.0))
                    .color(p.faint)
                    .truncate(),
            )
            .child(el().grow(1.0))
            .child(keyed(
                "captions/cancel",
                ui::button(
                    "Cancel transcription",
                    Variant::Danger,
                    Size::Sm,
                    move |s| cancel(s, Msg::Cancel),
                ),
            )),
        Phase::Done => row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(keyed(
                "captions/again",
                ui::button("Generate again", Variant::Ghost, Size::Sm, move |s| {
                    again(s, Msg::GenerateAgain)
                }),
            ))
            .child(el().grow(1.0))
            .child(keyed(
                "captions/review",
                ui::button_with_icon(
                    &crate::icons::Check,
                    "Review captions",
                    Variant::Primary,
                    Size::Sm,
                    close,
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
                "captions/retry",
                ui::button_with_icon(
                    &crate::icons::Sparkles,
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
    use rune::{Cx, Env, Runtime, el};

    use super::*;

    struct Harness {
        captions: CaptionsState,
    }

    fn close(state: &mut Harness) {
        state.captions.open = false;
    }

    fn close_language(state: &mut Harness) {
        state.captions.apply(Msg::CloseLanguage);
    }

    fn view(state: &Harness, _cx: &mut Cx<Harness>) -> El {
        let mut root = el().w_full().h_full().fill(palette().canvas);
        if let Some(dialog) = super::view(&state.captions, close, close_language, |s, msg| {
            s.captions.apply(msg);
        }) {
            root = root.child(dialog);
        }
        root
    }

    fn hex_status() -> HexStatus {
        HexStatus {
            binary: std::path::PathBuf::from("/usr/bin/hex"),
            app_version: Some(String::from("3.7.0")),
            running: true,
            model: Some(ezdit_ml::HexModel {
                id: String::from("fluid_speech_pro"),
                name: String::from("Fluid Speech Pro"),
                language: Some(String::from("auto")),
                installed: true,
                backend: Some(String::from("vulkan")),
                device: Some(String::from("NVIDIA GeForce RTX 3070 Laptop GPU")),
            }),
            vocabulary_count: Some(2),
            labs: vec![
                String::from("spoken-formatting"),
                String::from("spoken-symbols"),
                String::from("filler-words"),
            ],
        }
    }

    fn runtime(summary: Option<AudioSummary>, status: Option<HexProbe>) -> Runtime<Harness> {
        let mut captions = CaptionsState::new(summary, 0, None);
        captions.open();
        captions.status = status;
        let mut rt = Runtime::new(
            Harness { captions },
            view,
            (900.0, 760.0),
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
    fn setup_shows_summary_hex_and_language() {
        let mut rt = runtime(
            Some(AudioSummary {
                clips: 3,
                duration: 62.0,
            }),
            Some(Ok(hex_status())),
        );
        for key in [
            "dialog/Generate captions",
            "hex/status",
            "captions/advanced",
            "captions/generate",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        // The language picker defaults to Auto and lives under Advanced.
        assert!(rt.find("captions/language").is_none());
        tap(&mut rt, "captions/advanced");
        assert!(rt.state.captions.advanced_open);
        assert!(rt.find("captions/language").is_some());
    }

    #[test]
    fn silent_timeline_offers_no_generate_action() {
        let rt = runtime(None, Some(Ok(hex_status())));
        assert!(rt.find("dialog/Generate captions").is_some());
        assert!(rt.find("captions/generate").is_none());
    }

    #[test]
    fn missing_hex_shows_an_install_notice_without_generate() {
        let rt = runtime(
            Some(AudioSummary {
                clips: 1,
                duration: 8.0,
            }),
            Some(Err(HexError::NotFound)),
        );
        assert!(rt.find("dialog/Generate captions").is_some());
        assert!(rt.find("hex/status").is_some());
        assert!(rt.find("captions/hex-download").is_some());
        assert!(rt.find("captions/hex-refresh").is_some());
        assert!(rt.find("captions/generate").is_none());
    }

    #[test]
    fn stopped_hex_offers_open_hex_and_rechecks_after_tap() {
        let mut stopped = hex_status();
        stopped.running = false;
        let mut rt = runtime(
            Some(AudioSummary {
                clips: 1,
                duration: 8.0,
            }),
            Some(Ok(stopped)),
        );
        assert!(rt.find("captions/hex-start").is_some());
        assert!(rt.find("captions/hex-refresh").is_some());
        tap(&mut rt, "captions/hex-start");
        assert!(rt.state.captions.status.is_none());
        assert!(rt.find("captions/hex-refresh").is_some());
        assert!(rt.find("captions/hex-start").is_none());
    }

    #[test]
    fn running_hex_needs_no_recovery_actions() {
        let rt = runtime(
            Some(AudioSummary {
                clips: 1,
                duration: 8.0,
            }),
            Some(Ok(hex_status())),
        );
        assert!(rt.find("captions/hex-start").is_none());
        assert!(rt.find("captions/hex-download").is_none());
        assert!(rt.find("captions/generate").is_some());
    }

    #[test]
    fn generate_moves_to_working_and_cancel_returns() {
        let mut rt = runtime(
            Some(AudioSummary {
                clips: 1,
                duration: 12.0,
            }),
            Some(Ok(hex_status())),
        );
        tap(&mut rt, "captions/generate");
        assert_eq!(rt.state.captions.phase, Phase::Working);
        assert!(rt.find("captions/progress").is_some());
        assert!(rt.find("captions/cancel").is_some());

        tap(&mut rt, "captions/cancel");
        assert_eq!(rt.state.captions.phase, Phase::Setup);
    }

    #[test]
    fn error_state_keeps_the_hex_card() {
        let mut rt = runtime(
            Some(AudioSummary {
                clips: 2,
                duration: 30.0,
            }),
            Some(Ok(hex_status())),
        );
        rt.update(|s, _| {
            s.captions.fail("Hex could not transcribe this audio.");
        });
        rt.frame(0.3);
        assert_eq!(rt.state.captions.phase, Phase::Error);
        assert!(rt.find("hex/status").is_some());
        assert!(rt.find("captions/retry").is_some());
    }

    #[test]
    fn refresh_returns_to_the_checking_state() {
        let mut rt = runtime(
            Some(AudioSummary {
                clips: 1,
                duration: 8.0,
            }),
            Some(Err(HexError::NotFound)),
        );
        tap(&mut rt, "captions/hex-refresh");
        assert!(rt.state.captions.status.is_none());
        assert!(!rt.state.captions.ready());
        assert!(rt.find("captions/hex-refresh").is_some());
    }

    #[test]
    fn done_state_reports_the_word_count() {
        let mut rt = runtime(
            Some(AudioSummary {
                clips: 1,
                duration: 8.0,
            }),
            Some(Ok(hex_status())),
        );
        rt.update(|s, _| {
            s.captions.complete(Result {
                count: 4,
                words: 31,
                duration: 8.0,
                language: String::from("English"),
                warnings: Vec::new(),
            });
        });
        rt.frame(0.2);
        assert!(rt.find("dialog/Captions ready").is_some());
        assert!(rt.find("captions/review").is_some());
        assert!(rt.find("captions/again").is_some());
    }

    #[test]
    fn language_picker_selects_and_closes() {
        let mut rt = runtime(
            Some(AudioSummary {
                clips: 1,
                duration: 8.0,
            }),
            Some(Ok(hex_status())),
        );
        tap(&mut rt, "captions/advanced");
        tap(&mut rt, "captions/language");
        assert!(rt.state.captions.language_open);
        assert!(rt.find("captions/language/menu").is_some());
        tap(&mut rt, "captions/language/option/2");
        assert_eq!(rt.state.captions.language, 2);
        assert!(!rt.state.captions.language_open);
    }
}
