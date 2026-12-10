//! Integration with the external [Hex](https://anoma.ly/hex) transcription app.
//!
//! Hex ships a small CLI (`hex`) that can transcribe audio and video files without opening its
//! window, touching History or pasting text. This module locates the binary, reads its versioned
//! JSON replies and turns the result into ScreenFast [`CaptionWord`] timings.
//!
//! Hex 3.7.0 returns plain transcript text with no timings. When timings are missing, words are
//! aligned to speech intervals detected on the mixed audio so captions follow the speaker instead
//! of being spread uniformly over the clip. Newer Hex builds that report word or segment timings
//! are used directly.
//!
//! # What `hex transcribe` does (and does not) process — Hex 3.7.0, inspected on-device
//!
//! `hex transcribe --help` promises: "Nothing is pasted, saved to History, or **processed**."
//! Empirically that is the raw path: the selected model transcribes the file, but Hex's Output
//! steps are skipped — there is no Global-mode replacement pass, no spoken-formatting /
//! spoken-symbol pass and no filler-word removal in the reply. Hex's own settings say the same
//! thing from the other side: `labs.api_processing` ("apps using the local API can ask for text
//! with Global mode's replacements … applied (`process=global`)") is off by default, and the
//! signature / dictation-style labs are explicitly "left alone" in raw, printed and API output.
//! Whether the model itself gets a vocabulary bias prompt depends on the model (`hex model list`
//! reports `"vocabulary": "bias"` for Fluid Speech Pro), but the "sounds like" → term swaps in
//! `hex vocabulary list` are a dictation step, not part of the raw reply.
//!
//! ScreenFast therefore mirrors the readable parts of the dictation pipeline itself, gated on
//! the settings Hex reports: vocabulary swaps ([`HexTextPipeline::vocabulary`], unless
//! `vocabulary_boost` is `off`), Global-mode replacements
//! (`dictation_processing.default_mode`), spoken formatting (`labs.spoken_formatting`), spoken
//! symbols (`labs.spoken_symbols`) and filler cleanup (`labs.filler_words` /
//! `clean_up_what_i_say`). Reading those settings needs the running daemon (control commands
//! never launch Hex), so the fetch is best-effort: with Hex stopped, transcription still works
//! and simply returns the raw model text.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use ezdit_model::CaptionWord;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::transcript::is_speech_word;
use crate::vad::detect_speech;
use crate::{SpeechRange, Transcript, VadOptions};

/// Environment variable that overrides the detected Hex binary. Mainly for tests and power users.
pub const HEX_ENV: &str = "EZDIT_HEX_BIN";

/// Official Hex download page. `pacman -Qi hex-bin` reports the project homepage
/// (`https://github.com/anomalyco/hex`); this is the user-facing site the Hex app itself links to.
pub const HEX_DOWNLOAD_URL: &str = "https://anoma.ly/hex";

/// Exit code Hex uses for `hex status` when the background daemon is not running.
///
/// Transcription still works in that state, so it is not treated as an error.
pub const HEX_STOPPED_EXIT_CODE: i32 = 3;

/// Shortest word timing written during alignment.
const MIN_WORD_DURATION: f64 = 0.02;

/// How often a running Hex process is polled for completion or cancellation.
const CANCEL_POLL: Duration = Duration::from_millis(40);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The model Hex currently has selected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HexModel {
    /// Stable model id, e.g. `fluid_speech_pro`.
    pub id: String,
    /// Display name, e.g. `Fluid Speech Pro`.
    pub name: String,
    /// Model language, usually `auto`.
    pub language: Option<String>,
    /// Whether the model weights are installed locally.
    pub installed: bool,
    /// Inference backend kind, e.g. `vulkan` or `metal`.
    pub backend: Option<String>,
    /// GPU or device Hex selected for the backend.
    pub device: Option<String>,
}

/// A snapshot of the Hex installation reported by `hex status --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HexStatus {
    /// Absolute path to the `hex` executable that answered.
    pub binary: PathBuf,
    /// App version, e.g. `3.7.0`.
    pub app_version: Option<String>,
    /// Whether the background daemon is running. Transcription works either way.
    pub running: bool,
    /// The selected model, when Hex reported one.
    pub model: Option<HexModel>,
    /// Number of custom-vocabulary terms, when a probe read them (needs the running daemon).
    #[serde(default)]
    pub vocabulary_count: Option<usize>,
    /// Labs features Hex reports as on, e.g. `spoken-formatting`. Empty when stopped/unknown.
    #[serde(default)]
    pub labs: Vec<String>,
}

impl HexStatus {
    /// The one-line label shown in the captions dialog.
    ///
    /// For example: `Hex 3.7.0 · Fluid Speech Pro (Vulkan)`.
    #[must_use]
    pub fn summary(&self) -> String {
        let version = self
            .app_version
            .as_deref()
            .map_or_else(|| String::from("Hex"), |version| format!("Hex {version}"));
        match (&self.model, self.running) {
            (Some(model), _) => {
                let backend = model
                    .backend
                    .as_deref()
                    .map_or_else(String::new, |backend| format!(" ({})", capitalize(backend)));
                format!("{version} · {}{backend}", model.name)
            }
            (None, true) => format!("{version} · no model selected"),
            (None, false) => format!("{version} installed · daemon stopped"),
        }
    }

    /// A sentence explaining the current state and what, if anything, to fix.
    #[must_use]
    pub fn detail(&self) -> String {
        if !self.running {
            return String::from(
                "Hex is installed but its background daemon is stopped. Start Hex to load your \
                 vocabulary and formatting. Transcription still works in the meantime, with \
                 the raw model text.",
            );
        }
        let Some(model) = &self.model else {
            return String::from("Hex is running; choose a transcription model in Hex settings.");
        };
        if !model.installed {
            return format!(
                "{} needs to be installed once in Hex → Settings → Model.",
                model.name
            );
        }
        let base = match model.device.as_deref() {
            Some(device) => format!("Model ready on {device}."),
            None => String::from("Model ready."),
        };
        match self.pipeline_detail() {
            Some(pipeline) => format!("{base} {pipeline}"),
            None => base,
        }
    }

    /// One sentence on which parts of Hex's dictation pipeline ScreenFast will mirror.
    ///
    /// `None` until a probe has read the running daemon's labs / vocabulary.
    #[must_use]
    pub fn pipeline_detail(&self) -> Option<String> {
        if !self.running {
            return Some(String::from(
                "Start Hex and your vocabulary and spoken formatting will be applied.",
            ));
        }
        let mut parts: Vec<String> = Vec::new();
        if let Some(count) = self.vocabulary_count {
            parts.push(format!(
                "{count} vocabulary term{}",
                if count == 1 { "" } else { "s" }
            ));
        }
        let mut features: Vec<&str> = Vec::new();
        for (lab, label) in [
            ("spoken-formatting", "spoken formatting"),
            ("spoken-symbols", "spoken symbols"),
            ("filler-words", "filler cleanup"),
        ] {
            if self.labs.iter().any(|active| active == lab) {
                features.push(label);
            }
        }
        if !features.is_empty() {
            parts.push(features.join(", "));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("Your Hex pipeline applies: {}.", parts.join(" · ")))
        }
    }

    /// Whether Hex can accept a transcription request.
    ///
    /// A stopped daemon still transcribes (raw model text); the full pipeline needs Hex
    /// running. Only a model that Hex reports as missing blocks generation.
    #[must_use]
    pub fn can_transcribe(&self) -> bool {
        self.model.as_ref().is_none_or(|model| model.installed)
    }
}

/// One timestamped segment returned by a newer Hex build.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HexSegment {
    /// Segment text.
    pub text: String,
    /// Start in seconds.
    pub start: f64,
    /// End in seconds.
    pub end: f64,
    /// Word timings inside the segment, when Hex reported them.
    #[serde(default)]
    pub words: Vec<CaptionWord>,
}

/// The parsed reply from `hex transcribe --json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HexTranscript {
    /// The full transcript text.
    pub text: String,
    /// Detected language, when Hex reports it.
    pub language: Option<String>,
    /// Model id or display name, when Hex reports it.
    pub model: Option<String>,
    /// Audio duration in seconds, when Hex reports it.
    pub duration: Option<f64>,
    /// Timestamped segments, when Hex reports them.
    #[serde(default)]
    pub segments: Vec<HexSegment>,
    /// Word timings, when Hex reports them (or after [`Self::with_speech_alignment`]).
    #[serde(default)]
    pub words: Vec<CaptionWord>,
}

impl HexTranscript {
    /// Fills missing word timings from speech activity in the source audio.
    ///
    /// Words and segment timings from Hex win. Plain text is mapped onto the detected speech
    /// intervals by character weight, so pauses stay silent and blocks follow the speaker.
    #[must_use]
    pub fn with_speech_alignment(mut self, samples: &[f32], sample_rate: u32) -> Self {
        let audio_duration = if sample_rate > 0 {
            samples.len() as f64 / f64::from(sample_rate)
        } else {
            0.0
        };
        if self.words.is_empty() {
            let speech = detect_speech(samples, sample_rate, &VadOptions::default());
            self.words = align_words_to_speech(&self.text, &speech, audio_duration);
        }
        if self.duration.is_none() && audio_duration > 0.0 {
            self.duration = Some(audio_duration);
        }
        self
    }

    /// Mirrors Hex's readable dictation pipeline (vocabulary, Global replacements, spoken
    /// formatting/symbols, filler cleanup) onto the raw transcript.
    ///
    /// Plain-text replies (Hex 3.7.0) are rewritten before speech alignment, so aligned words
    /// come from the processed text. Timed words keep their timings; multi-word matches merge.
    #[must_use]
    pub fn with_text_pipeline(mut self, pipeline: &HexTextPipeline) -> Self {
        if pipeline.is_empty() {
            return self;
        }
        self.text = apply_text_pipeline(&self.text, pipeline);
        if !self.words.is_empty() {
            self.words = apply_pipeline_to_words(std::mem::take(&mut self.words), pipeline);
        }
        for segment in &mut self.segments {
            segment.text = apply_text_pipeline(&segment.text, pipeline);
            if !segment.words.is_empty() {
                let words = std::mem::take(&mut segment.words);
                segment.words = apply_pipeline_to_words(words, pipeline);
            }
        }
        self
    }

    /// Converts the reply into ezdit's shared [`Transcript`] shape.
    #[must_use]
    pub fn into_transcript(self, fallback_duration: f64) -> Transcript {
        Transcript {
            text: self.text,
            words: self.words,
            language: self.language,
            model: self.model.unwrap_or_else(|| String::from("hex")),
            duration: self.duration.unwrap_or(fallback_duration),
        }
    }
}

/// One custom-vocabulary term from `hex vocabulary list --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HexVocabularyEntry {
    /// The term to write, e.g. `deepseek`.
    pub term: String,
    /// Spellings the model might hear instead, e.g. `deep six`.
    #[serde(default)]
    pub sounds_like: Vec<String>,
}

/// One Global-mode replacement (`matched_phrase` → `output`) from Hex settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HexTextReplacement {
    /// Phrase to find, matched case-insensitively at word boundaries.
    pub matched_phrase: String,
    /// Text written in its place.
    pub output: String,
}

/// The readable parts of Hex's dictation pipeline, as reported by the running Hex.
///
/// `hex transcribe` returns raw model text (see the module docs), so ScreenFast applies this
/// pipeline itself. Every flag mirrors the Hex setting of the same name; when Hex is stopped
/// the settings cannot be read and transcription falls back to the raw text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HexTextPipeline {
    /// Custom vocabulary (`hex vocabulary list`), applied unless `vocabulary_enabled` is off.
    pub vocabulary: Vec<HexVocabularyEntry>,
    /// Whether vocabulary swaps are on (`vocabulary_boost != "off"`).
    pub vocabulary_enabled: bool,
    /// Global-mode replacements from `dictation_processing.default_mode`.
    pub replacements: Vec<HexTextReplacement>,
    /// `labs.spoken_formatting`: "new line" / quotes become real characters.
    pub spoken_formatting: bool,
    /// `labs.spoken_symbols`: spoken "comma", "hashtag", … become symbols.
    pub spoken_symbols: bool,
    /// `labs.filler_words` or `clean_up_what_i_say`: "um"/"uh" are removed.
    pub filler_words: bool,
}

impl HexTextPipeline {
    /// Whether any rule is active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        (!self.vocabulary_enabled || self.vocabulary.is_empty())
            && self.replacements.is_empty()
            && !self.spoken_formatting
            && !self.spoken_symbols
            && !self.filler_words
    }

    /// Number of vocabulary terms that will be applied.
    #[must_use]
    pub fn vocabulary_count(&self) -> usize {
        if self.vocabulary_enabled {
            self.vocabulary.len()
        } else {
            0
        }
    }
}

/// Applies `pipeline` to one piece of transcript text.
///
/// Order mirrors Hex's dictation steps: vocabulary swaps first (they fix mis-hearings), then
/// Global-mode replacements, then filler removal and the spoken-symbol/formatting passes.
/// Phrase matching is case-insensitive at word boundaries; a capitalised match capitalises a
/// lower-case replacement, so sentence starts keep their capital.
#[must_use]
pub fn apply_text_pipeline(text: &str, pipeline: &HexTextPipeline) -> String {
    if pipeline.is_empty() {
        return text.to_owned();
    }
    let mut output = text.to_owned();
    if pipeline.vocabulary_enabled {
        for entry in sorted_phrases(&pipeline.vocabulary) {
            output = replace_phrase_ci(&output, &entry.0, &entry.1);
        }
    }
    for replacement in sorted_replacements(&pipeline.replacements) {
        output = replace_phrase_ci(&output, &replacement.0, &replacement.1);
    }
    if pipeline.filler_words || pipeline.spoken_symbols || pipeline.spoken_formatting {
        output = apply_token_pipeline(&output, pipeline);
    }
    output.trim().to_owned()
}

fn sorted_phrases(entries: &[HexVocabularyEntry]) -> Vec<(String, String)> {
    let mut phrases: Vec<(String, String)> = entries
        .iter()
        .flat_map(|entry| {
            entry
                .sounds_like
                .iter()
                .filter(|sounds| !sounds.trim().is_empty())
                .filter(|sounds| !sounds.eq_ignore_ascii_case(&entry.term))
                .map(|sounds| (sounds.trim().to_owned(), entry.term.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    phrases.sort_by_key(|left| std::cmp::Reverse(left.0.len()));
    phrases
}

fn sorted_replacements(replacements: &[HexTextReplacement]) -> Vec<(String, String)> {
    let mut phrases: Vec<(String, String)> = replacements
        .iter()
        .filter(|replacement| !replacement.matched_phrase.trim().is_empty())
        .map(|replacement| {
            (
                replacement.matched_phrase.trim().to_owned(),
                replacement.output.clone(),
            )
        })
        .collect();
    phrases.sort_by_key(|left| std::cmp::Reverse(left.0.len()));
    phrases
}

/// Case-insensitive (ASCII) phrase replacement at word boundaries.
fn replace_phrase_ci(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let haystack = text.as_bytes();
    let needle_lower = needle.to_ascii_lowercase();
    let needle_bytes = needle_lower.as_bytes();
    if needle_bytes.is_empty() || needle_bytes.len() > haystack.len() {
        return text.to_owned();
    }
    let lower: Vec<u8> = haystack.iter().map(u8::to_ascii_lowercase).collect();
    let is_word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0_usize;
    let mut index = 0_usize;
    while index + needle_bytes.len() <= lower.len() {
        let before_ok = index == 0 || !is_word_byte(haystack[index - 1]);
        let after = index + needle_bytes.len();
        let after_ok = after >= haystack.len() || !is_word_byte(haystack[after]);
        if lower[index..after] == *needle_bytes && before_ok && after_ok {
            output.push_str(&text[cursor..index]);
            let matched = &text[index..after];
            output.push_str(&adapt_capitalisation(matched, replacement));
            cursor = after;
            index = after;
        } else {
            index += 1;
        }
    }
    output.push_str(&text[cursor..]);
    output
}

fn adapt_capitalisation(matched: &str, replacement: &str) -> String {
    let matched_capital = matched.chars().any(|c| c.is_alphabetic())
        && matched
            .chars()
            .find(|c| c.is_alphabetic())
            .is_some_and(|c| c.is_uppercase());
    let mut chars = replacement.chars();
    match (matched_capital, chars.next()) {
        (true, Some(first)) if first.is_lowercase() => {
            first.to_uppercase().collect::<String>() + chars.as_str()
        }
        _ => replacement.to_owned(),
    }
}

fn token_core(token: &str) -> String {
    token
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
        .to_lowercase()
}

const FILLER_WORDS: &[&str] = &["um", "uh", "uhh", "umm", "uhm", "er", "erm", "hmm"];

fn spoken_symbol(core: &str) -> Option<&'static str> {
    match core {
        "comma" => Some(","),
        "colon" => Some(":"),
        "semicolon" => Some(";"),
        "period" | "fullstop" => Some("."),
        "hyphen" => Some("-"),
        "underscore" => Some("_"),
        _ => None,
    }
}

/// Token pass for filler removal, spoken symbols and spoken formatting.
fn apply_token_pipeline(text: &str, pipeline: &HexTextPipeline) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let cores: Vec<String> = tokens.iter().map(|token| token_core(token)).collect();
    let mut output = String::new();
    let mut needs_space = false;
    let mut no_space_next = false;
    let mut pending_prefix = "";

    let push_word = |output: &mut String,
                     needs_space: &mut bool,
                     no_space_next: &mut bool,
                     prefix: &str,
                     word: &str| {
        if *needs_space && !output.is_empty() && !output.ends_with('\n') && !*no_space_next {
            output.push(' ');
        }
        output.push_str(prefix);
        output.push_str(word);
        *needs_space = true;
        *no_space_next = false;
    };
    let attach = |output: &mut String, needs_space: &mut bool, symbol: &str| {
        output.push_str(symbol);
        *needs_space = true;
    };

    let mut index = 0_usize;
    while index < tokens.len() {
        let core = cores[index].as_str();
        let next = cores.get(index + 1).map(String::as_str).unwrap_or_default();

        // Two-word spoken commands first, so "new paragraph" is not read as "new" + "paragraph".
        if pipeline.spoken_formatting {
            match (core, next) {
                ("new", "paragraph") => {
                    output.push_str("\n\n");
                    needs_space = false;
                    no_space_next = false;
                    index += 2;
                    continue;
                }
                ("new", "line") => {
                    output.push('\n');
                    needs_space = false;
                    no_space_next = false;
                    index += 2;
                    continue;
                }
                ("open", "quote" | "quotes") => {
                    if needs_space && !output.is_empty() && !output.ends_with('\n') {
                        output.push(' ');
                    }
                    output.push('"');
                    needs_space = false;
                    index += 2;
                    continue;
                }
                ("close", "quote" | "quotes") => {
                    output.push('"');
                    needs_space = true;
                    index += 2;
                    continue;
                }
                _ => {}
            }
        }
        if pipeline.spoken_symbols {
            let pair_symbol = match (core, next) {
                ("question", "mark") => Some("?"),
                ("exclamation", "mark" | "point") => Some("!"),
                ("full", "stop") => Some("."),
                _ => None,
            };
            if let Some(symbol) = pair_symbol {
                attach(&mut output, &mut needs_space, symbol);
                index += 2;
                continue;
            }
        }

        if pipeline.filler_words && FILLER_WORDS.contains(&core) {
            index += 1;
            continue;
        }
        if pipeline.spoken_formatting && core == "newline" {
            output.push('\n');
            needs_space = false;
            no_space_next = false;
            index += 1;
            continue;
        }
        if pipeline.spoken_symbols {
            if core == "hashtag" {
                pending_prefix = "#";
                index += 1;
                continue;
            }
            if let Some(symbol) = spoken_symbol(core) {
                attach(&mut output, &mut needs_space, symbol);
                if core == "hyphen" || core == "underscore" {
                    no_space_next = true;
                }
                index += 1;
                continue;
            }
        }

        let prefix = std::mem::take(&mut pending_prefix);
        push_word(
            &mut output,
            &mut needs_space,
            &mut no_space_next,
            prefix,
            tokens[index],
        );
        index += 1;
    }
    output.trim().to_owned()
}

/// Applies the phrase/filler rules to timed words, keeping their timings.
///
/// Multi-word matches merge into one word spanning the matched range. Spoken
/// punctuation words attach to the previous word. Multi-word formatting and
/// prefix symbols (`hashtag`, new lines) only make sense in plain text — Hex
/// 3.7.0 returns plain text, so the timed path is for newer builds.
fn apply_pipeline_to_words(
    words: Vec<CaptionWord>,
    pipeline: &HexTextPipeline,
) -> Vec<CaptionWord> {
    let mut phrases: Vec<(Vec<String>, String)> = Vec::new();
    if pipeline.vocabulary_enabled {
        for (sounds, term) in sorted_phrases(&pipeline.vocabulary) {
            phrases.push((sounds.split_whitespace().map(token_core).collect(), term));
        }
    }
    for (matched, output) in sorted_replacements(&pipeline.replacements) {
        phrases.push((matched.split_whitespace().map(token_core).collect(), output));
    }
    phrases.sort_by_key(|(needle, _)| std::cmp::Reverse(needle.len()));

    let mut output: Vec<CaptionWord> = Vec::with_capacity(words.len());
    let mut index = 0_usize;
    while index < words.len() {
        let core = token_core(&words[index].text);
        if pipeline.filler_words && FILLER_WORDS.contains(&core.as_str()) {
            index += 1;
            continue;
        }
        if pipeline.spoken_symbols {
            let pair_symbol = if words.get(index + 1).is_some_and(|next_word| {
                matches!(
                    (core.as_str(), token_core(&next_word.text).as_str()),
                    ("question", "mark") | ("exclamation", "mark" | "point") | ("full", "stop")
                )
            }) {
                Some(
                    match (core.as_str(), token_core(&words[index + 1].text).as_str()) {
                        ("question", _) => "?",
                        ("exclamation", _) => "!",
                        _ => ".",
                    },
                )
            } else {
                None
            };
            if let Some(symbol) = pair_symbol {
                if let Some(previous) = output.last_mut() {
                    previous.text.push_str(symbol);
                }
                index += 2;
                continue;
            }
            if let Some(symbol) = spoken_symbol(&core)
                && (symbol == "," || symbol == ":" || symbol == ";" || symbol == ".")
            {
                if let Some(previous) = output.last_mut() {
                    previous.text.push_str(symbol);
                }
                index += 1;
                continue;
            }
        }

        let matched = phrases.iter().find(|(needle, _)| {
            !needle.is_empty()
                && index + needle.len() <= words.len()
                && needle
                    .iter()
                    .enumerate()
                    .all(|(offset, part)| token_core(&words[index + offset].text) == *part)
        });
        if let Some((needle, replacement)) = matched {
            let first = &words[index];
            let last = &words[index + needle.len() - 1];
            let suffix: String = last
                .text
                .chars()
                .rev()
                .take_while(|c| !c.is_alphanumeric() && *c != '\'')
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            output.push(CaptionWord {
                text: format!("{}{suffix}", adapt_capitalisation(&first.text, replacement)),
                start: first.start,
                end: last.end,
            });
            index += needle.len();
            continue;
        }

        output.push(words[index].clone());
        index += 1;
    }
    output
}

/// Hex integration errors. Every message is one actionable sentence for the UI.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum HexError {
    /// No `hex` executable was found on this machine.
    #[error(
        "ScreenFast uses Hex for local, GPU-accelerated transcription, and Hex isn't installed \
         yet. Download Hex 3.7 or later from https://anoma.ly/hex, open it once to install a \
         speech model, then press Check again."
    )]
    NotFound,

    /// The binary exists but could not be launched.
    #[error("Hex could not be started: {message}")]
    Launch {
        /// Underlying operating-system message.
        message: String,
    },

    /// Hex replied with JSON this client does not understand.
    #[error("Hex sent an unexpected reply: {message}")]
    Protocol {
        /// Underlying parsing or protocol message.
        message: String,
    },

    /// Hex rejected the transcription request.
    #[error("Hex could not transcribe this audio: {message}")]
    Transcribe {
        /// Message reported by Hex.
        message: String,
    },

    /// The user cancelled while Hex was running.
    #[error("Caption generation was cancelled.")]
    Cancelled,
}

/// A detected Hex installation. Cheap to clone and safe to share with workers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HexClient {
    binary: PathBuf,
    model: Option<String>,
}

impl HexClient {
    /// Wraps a known `hex` path without probing it.
    #[must_use]
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            model: None,
        }
    }

    /// Locates Hex on this machine.
    ///
    /// # Errors
    ///
    /// Returns [`HexError::NotFound`] when no executable exists on `PATH` or in the standard
    /// installation locations.
    pub fn detect() -> Result<Self, HexError> {
        detect_hex().map(Self::new).ok_or(HexError::NotFound)
    }

    /// Pins a model id for every request instead of using Hex's selected model.
    #[must_use]
    pub fn with_model(mut self, model: Option<impl Into<String>>) -> Self {
        self.model = model.map(Into::into);
        self
    }

    /// Path to the `hex` executable.
    #[must_use]
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Model id pinned on this client, if any.
    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// Reads `hex status --json`.
    ///
    /// # Errors
    ///
    /// Returns [`HexError::Launch`] when the binary cannot run and [`HexError::Protocol`] when its
    /// reply cannot be parsed. Exit code 3 is not an error: Hex is installed but stopped.
    pub fn status(&self) -> Result<HexStatus, HexError> {
        let output = Command::new(&self.binary)
            .args(["status", "--json"])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| HexError::Launch {
                message: format!("could not run {}: {error}", self.binary.display()),
            })?;
        parse_status(
            &String::from_utf8_lossy(&output.stdout),
            output.status.code().unwrap_or(-1),
            &self.binary,
        )
    }

    /// Like [`Self::status`], plus the custom-vocabulary count when Hex is running.
    ///
    /// Best-effort: a failed vocabulary read leaves the count unknown instead of failing.
    pub fn status_with_vocabulary(&self) -> Result<HexStatus, HexError> {
        let mut status = self.status()?;
        if status.running {
            status.vocabulary_count = self.vocabulary().ok().map(|entries| entries.len());
        }
        Ok(status)
    }

    /// Starts Hex (`hex start`) and waits until it answers.
    ///
    /// This is the one control command that launches Hex. Call it from a worker thread:
    /// first launch can take a few seconds while the model loads.
    ///
    /// # Errors
    ///
    /// Returns [`HexError::Launch`] when the binary cannot run and [`HexError::Protocol`]
    /// when Hex refuses to start.
    pub fn start(&self) -> Result<(), HexError> {
        let output = Command::new(&self.binary)
            .args(["start", "--json"])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| HexError::Launch {
                message: format!("could not run {}: {error}", self.binary.display()),
            })?;
        parse_start(
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
            output.status.code().unwrap_or(-1),
        )
    }

    /// Reads the custom vocabulary (`hex vocabulary list --json`).
    ///
    /// Needs the running daemon; a stopped Hex answers with exit code 3.
    ///
    /// # Errors
    ///
    /// Returns [`HexError::Launch`] / [`HexError::Protocol`] like [`Self::status`].
    pub fn vocabulary(&self) -> Result<Vec<HexVocabularyEntry>, HexError> {
        let output = Command::new(&self.binary)
            .args(["vocabulary", "list", "--json"])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| HexError::Launch {
                message: format!("could not run {}: {error}", self.binary.display()),
            })?;
        parse_vocabulary(
            &String::from_utf8_lossy(&output.stdout),
            output.status.code().unwrap_or(-1),
        )
    }

    /// Reads every persisted setting (`hex settings list --json`) as a key → value map.
    ///
    /// Needs the running daemon.
    ///
    /// # Errors
    ///
    /// Returns [`HexError::Launch`] when the binary cannot run and [`HexError::Protocol`]
    /// when Hex is stopped or its reply cannot be parsed.
    pub fn settings(&self) -> Result<std::collections::BTreeMap<String, Value>, HexError> {
        let output = Command::new(&self.binary)
            .args(["settings", "list", "--json"])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| HexError::Launch {
                message: format!("could not run {}: {error}", self.binary.display()),
            })?;
        parse_settings(
            &String::from_utf8_lossy(&output.stdout),
            output.status.code().unwrap_or(-1),
        )
    }

    /// Builds the text pipeline from Hex's current settings and vocabulary.
    ///
    /// Best-effort by design: when Hex is stopped (or an older build lacks a key) the
    /// affected rules stay off and transcription continues with the raw model text.
    #[must_use]
    pub fn text_pipeline(&self) -> HexTextPipeline {
        let vocabulary = self.vocabulary().unwrap_or_default();
        let settings = self.settings().unwrap_or_default();
        let boost_on = settings
            .get("vocabulary_boost")
            .and_then(Value::as_str)
            .is_none_or(|boost| boost != "off");
        pipeline_from_parts(vocabulary, boost_on, &settings)
    }

    /// Transcribes one audio or video file with `hex transcribe --json`.
    ///
    /// `language` and `model` are optional; `None` and `"auto"` let Hex use its saved settings.
    ///
    /// # Errors
    ///
    /// Returns [`HexError::Transcribe`] with Hex's own message when the request fails, and
    /// [`HexError::Launch`] when the binary cannot run.
    pub fn transcribe_file(
        &self,
        audio_path: impl AsRef<Path>,
        language: Option<&str>,
        model: Option<&str>,
    ) -> Result<HexTranscript, HexError> {
        self.transcribe_file_with_cancel(audio_path, language, model, None)
    }

    /// Transcribes one file, polling `cancel` and killing Hex when it fires.
    ///
    /// # Errors
    ///
    /// Same as [`Self::transcribe_file`], plus [`HexError::Cancelled`] when `cancel` is set.
    pub fn transcribe_file_with_cancel(
        &self,
        audio_path: impl AsRef<Path>,
        language: Option<&str>,
        model: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<HexTranscript, HexError> {
        let path = audio_path.as_ref();
        if !path.is_file() {
            return Err(HexError::Transcribe {
                message: format!("the audio file {} is missing.", path.display()),
            });
        }

        let mut command = Command::new(&self.binary);
        command.arg("transcribe").arg("--json");
        if let Some(language) = normalize_language(language) {
            command.arg("--language").arg(language);
        }
        let model = model
            .filter(|model| !model.is_empty())
            .or(self.model.as_deref());
        if let Some(model) = model {
            command.arg("--model").arg(model);
        }
        command.arg(path);

        let output = run_command(&mut command, cancel)?;
        let transcript = parse_transcribe(
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
            output.status.code().unwrap_or(-1),
        )?;
        // `hex transcribe` is the raw path (see module docs): mirror Hex's readable
        // dictation pipeline on top, best-effort. A stopped daemon simply yields raw text.
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(HexError::Cancelled);
        }
        let pipeline = self.text_pipeline();
        Ok(transcript.with_text_pipeline(&pipeline))
    }

    /// Writes 16 kHz mono samples to a temporary WAV and transcribes them.
    ///
    /// Hex's plain-text reply is aligned to speech activity in `samples`, so the returned words
    /// follow the speaker.
    ///
    /// # Errors
    ///
    /// Propagates [`Self::transcribe_file_with_cancel`] and reports empty audio as
    /// [`HexError::Transcribe`].
    pub fn transcribe_samples(
        &self,
        samples: &[f32],
        sample_rate: u32,
        language: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<HexTranscript, HexError> {
        if samples.is_empty() || sample_rate == 0 {
            return Err(HexError::Transcribe {
                message: String::from("there is no audio to send to Hex."),
            });
        }
        let audio = TempAudio::create(samples, sample_rate)?;
        let transcript = self.transcribe_file_with_cancel(audio.path(), language, None, cancel)?;
        Ok(transcript.with_speech_alignment(samples, sample_rate))
    }
}

/// Finds the `hex` executable on `PATH` and in the standard installation locations.
#[must_use]
pub fn detect_hex() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os(HEX_ENV) {
        let path = PathBuf::from(override_path);
        return is_executable(&path).then_some(path);
    }

    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&path).map(|directory| directory.join(executable_name())),
        );
    }
    candidates.extend(platform_candidates());
    first_executable(candidates)
}

fn first_executable(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|path| is_executable(path))
}

/// Reads the status of the installed Hex, if any.
///
/// # Errors
///
/// Returns [`HexError::NotFound`] when Hex is not installed and propagates [`HexClient::status`].
pub fn hex_status() -> Result<HexStatus, HexError> {
    HexClient::detect()?.status()
}

/// Reads Hex status enriched with the vocabulary count, when Hex is running.
///
/// # Errors
///
/// Returns [`HexError::NotFound`] when Hex is not installed and propagates the status probe.
pub fn hex_status_with_pipeline() -> Result<HexStatus, HexError> {
    HexClient::detect()?.status_with_vocabulary()
}

/// Starts the detected Hex (`hex start`) and waits until it answers.
///
/// # Errors
///
/// Returns [`HexError::NotFound`] when Hex is not installed and propagates [`HexClient::start`].
pub fn start_hex() -> Result<(), HexError> {
    HexClient::detect()?.start()
}

/// Transcribes one file with the detected Hex installation.
///
/// # Errors
///
/// Returns [`HexError::NotFound`] when Hex is not installed and propagates
/// [`HexClient::transcribe_file`].
pub fn transcribe_file(
    audio_path: impl AsRef<Path>,
    language: Option<&str>,
    model: Option<&str>,
) -> Result<HexTranscript, HexError> {
    HexClient::detect()?.transcribe_file(audio_path, language, model)
}

/// Aligns plain transcript text to detected speech intervals.
///
/// Words are weighted by character count and mapped across the concatenated speech timeline, so
/// pauses stay silent and each word lands inside a spoken range. When `speech` is empty the words
/// are spread evenly across `audio_duration`.
#[must_use]
pub fn align_words_to_speech(
    text: &str,
    speech: &[SpeechRange],
    audio_duration: f64,
) -> Vec<CaptionWord> {
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|word| is_speech_word(word))
        .collect();
    if words.is_empty() {
        return Vec::new();
    }

    let mut spans = merge_spans(speech, audio_duration);
    if spans.is_empty() {
        let duration = if audio_duration > 0.0 {
            audio_duration
        } else {
            words.iter().map(|word| word_weight(word)).sum::<f64>() * 0.08
        };
        spans.push(SpeechRange {
            start: 0.0,
            end: duration.max(0.2),
        });
    }

    let total_speech: f64 = spans.iter().map(|span| span.end - span.start).sum();
    if total_speech <= 0.0 {
        return Vec::new();
    }

    let weights: Vec<f64> = words.iter().map(|word| word_weight(word)).collect();
    let total_weight: f64 = weights.iter().sum::<f64>().max(1.0);
    let mut output = Vec::with_capacity(words.len());
    let mut cumulative = 0.0_f64;
    let mut previous_end = 0.0_f64;

    for (word, weight) in words.iter().zip(&weights) {
        let start_position = cumulative / total_weight * total_speech;
        cumulative += weight;
        let end_position = cumulative / total_weight * total_speech;
        let midpoint = (start_position + end_position) / 2.0;

        let (raw_start, _) = locate(&spans, start_position);
        let (raw_end, _) = locate(&spans, end_position);
        let (_, span_index) = locate(&spans, midpoint);
        let span = spans[span_index];

        let start = raw_start.max(span.start).max(previous_end);
        let mut end = raw_end.min(span.end);
        if end - start < MIN_WORD_DURATION {
            end = (start + MIN_WORD_DURATION).min(span.end);
        }
        if end <= start {
            end = span.end;
            let start_adjusted = (end - MIN_WORD_DURATION).max(span.start).max(previous_end);
            if start_adjusted < end {
                output.push(CaptionWord {
                    text: (*word).to_owned(),
                    start: round_ms(start_adjusted),
                    end: round_ms(end),
                });
                previous_end = end;
                continue;
            }
        }
        output.push(CaptionWord {
            text: (*word).to_owned(),
            start: round_ms(start),
            end: round_ms(end),
        });
        previous_end = end;
    }

    output
}

fn normalize_language(language: Option<&str>) -> Option<&str> {
    match language {
        None | Some("") | Some("auto") => None,
        Some(code) => Some(code),
    }
}

fn executable_name() -> &'static str {
    if cfg!(windows) { "hex.exe" } else { "hex" }
}

fn platform_candidates() -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/usr/bin/hex"),
        PathBuf::from("/usr/local/bin/hex"),
        PathBuf::from("/opt/homebrew/bin/hex"),
        PathBuf::from("/Applications/Hex.app/Contents/MacOS/hex"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".local/bin/hex"));
    }
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            paths.push(PathBuf::from(local).join("Hex").join("hex.exe"));
        }
        if let Some(programs) = std::env::var_os("PROGRAMFILES") {
            paths.push(PathBuf::from(programs).join("Hex").join("hex.exe"));
        }
    }
    paths
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn parse_status(stdout: &str, exit_code: i32, binary: &Path) -> Result<HexStatus, HexError> {
    let value = serde_json::from_str::<Value>(stdout.trim()).ok();

    if exit_code == HEX_STOPPED_EXIT_CODE {
        return Ok(status_from_json(value.as_ref(), binary, false));
    }
    if exit_code != 0 {
        let message = value
            .as_ref()
            .and_then(|value| string_field(value, "message"))
            .or_else(|| non_empty(stdout))
            .unwrap_or_else(|| format!("Hex exited with code {exit_code}."));
        return Err(HexError::Protocol { message });
    }

    let Some(value) = value else {
        return Err(HexError::Protocol {
            message: String::from("`hex status --json` did not return JSON."),
        });
    };
    if value.get("status").and_then(Value::as_str) == Some("error") {
        return Err(HexError::Protocol {
            message: string_field(&value, "message")
                .unwrap_or_else(|| String::from("Hex reported an unknown status error.")),
        });
    }
    Ok(status_from_json(Some(&value), binary, true))
}

fn status_from_json(value: Option<&Value>, binary: &Path, running: bool) -> HexStatus {
    HexStatus {
        binary: binary.to_path_buf(),
        app_version: value.and_then(|value| string_field(value, "app_version")),
        running,
        model: value
            .and_then(|value| value.get("model"))
            .and_then(parse_model),
        vocabulary_count: None,
        labs: value
            .and_then(|value| value.get("labs"))
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |labs| {
                labs.iter()
                    .filter_map(|lab| lab.as_str().map(str::to_owned))
                    .collect()
            }),
    }
}

fn parse_start(stdout: &str, stderr: &str, exit_code: i32) -> Result<(), HexError> {
    let value = serde_json::from_str::<Value>(stdout.trim()).ok();
    if exit_code != 0 {
        let message = value
            .as_ref()
            .and_then(|value| string_field(value, "message"))
            .or_else(|| non_empty(stderr))
            .or_else(|| non_empty(stdout))
            .unwrap_or_else(|| format!("Hex exited with code {exit_code}."));
        return Err(HexError::Launch { message });
    }
    if value
        .as_ref()
        .and_then(|value| value.get("status"))
        .and_then(Value::as_str)
        == Some("error")
    {
        return Err(HexError::Launch {
            message: value
                .as_ref()
                .and_then(|value| string_field(value, "message"))
                .unwrap_or_else(|| String::from("Hex reported an unknown start error.")),
        });
    }
    Ok(())
}

fn parse_vocabulary(stdout: &str, exit_code: i32) -> Result<Vec<HexVocabularyEntry>, HexError> {
    let value = serde_json::from_str::<Value>(stdout.trim()).ok();
    if exit_code == HEX_STOPPED_EXIT_CODE {
        return Err(HexError::Protocol {
            message: String::from("Hex is not running, so its vocabulary cannot be read yet."),
        });
    }
    if exit_code != 0 {
        let message = value
            .as_ref()
            .and_then(|value| string_field(value, "message"))
            .or_else(|| non_empty(stdout))
            .unwrap_or_else(|| format!("Hex exited with code {exit_code}."));
        return Err(HexError::Protocol { message });
    }
    let Some(value) = value else {
        return Err(HexError::Protocol {
            message: String::from("`hex vocabulary list --json` did not return JSON."),
        });
    };
    if value.get("status").and_then(Value::as_str) == Some("error") {
        return Err(HexError::Protocol {
            message: string_field(&value, "message")
                .unwrap_or_else(|| String::from("Hex reported an unknown vocabulary error.")),
        });
    }
    let entries = value
        .get("entries")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let term = string_field(entry, "term")?;
                    let sounds_like = entry
                        .get("sounds_like")
                        .and_then(Value::as_array)
                        .map_or_else(Vec::new, |sounds| {
                            sounds
                                .iter()
                                .filter_map(|sound| sound.as_str().map(str::to_owned))
                                .collect()
                        });
                    Some(HexVocabularyEntry { term, sounds_like })
                })
                .collect()
        });
    Ok(entries)
}

fn parse_settings(
    stdout: &str,
    exit_code: i32,
) -> Result<std::collections::BTreeMap<String, Value>, HexError> {
    let value = serde_json::from_str::<Value>(stdout.trim()).ok();
    if exit_code == HEX_STOPPED_EXIT_CODE {
        return Err(HexError::Protocol {
            message: String::from("Hex is not running, so its settings cannot be read yet."),
        });
    }
    if exit_code != 0 {
        let message = value
            .as_ref()
            .and_then(|value| string_field(value, "message"))
            .or_else(|| non_empty(stdout))
            .unwrap_or_else(|| format!("Hex exited with code {exit_code}."));
        return Err(HexError::Protocol { message });
    }
    let Some(value) = value else {
        return Err(HexError::Protocol {
            message: String::from("`hex settings list --json` did not return JSON."),
        });
    };
    let mut settings = std::collections::BTreeMap::new();
    if let Some(entries) = value.get("settings").and_then(Value::as_array) {
        for entry in entries {
            if let (Some(key), Some(setting_value)) =
                (string_field(entry, "key"), entry.get("value"))
            {
                settings.insert(key, setting_value.clone());
            }
        }
    }
    Ok(settings)
}

fn pipeline_from_parts(
    vocabulary: Vec<HexVocabularyEntry>,
    vocabulary_enabled: bool,
    settings: &std::collections::BTreeMap<String, Value>,
) -> HexTextPipeline {
    let flag = |key: &str| settings.get(key).and_then(Value::as_bool).unwrap_or(false);
    let replacements = settings
        .get("dictation_processing.default_mode")
        .and_then(|mode| mode.get("replacements"))
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |replacements| {
            replacements
                .iter()
                .filter_map(|replacement| {
                    Some(HexTextReplacement {
                        matched_phrase: string_field(replacement, "matched_phrase")?,
                        output: string_field(replacement, "output")?,
                    })
                })
                .collect()
        });
    HexTextPipeline {
        vocabulary,
        vocabulary_enabled,
        replacements,
        spoken_formatting: flag("labs.spoken_formatting"),
        spoken_symbols: flag("labs.spoken_symbols"),
        filler_words: flag("labs.filler_words") || flag("clean_up_what_i_say"),
    }
}

fn parse_model(value: &Value) -> Option<HexModel> {
    let id = string_field(value, "id")?;
    let backend = value.get("backend");
    Some(HexModel {
        name: string_field(value, "name").unwrap_or_else(|| id.clone()),
        id,
        language: string_field(value, "language"),
        installed: value
            .get("installed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        backend: backend.and_then(|backend| string_field(backend, "kind")),
        device: backend.and_then(|backend| string_field(backend, "device")),
    })
}

fn parse_transcribe(stdout: &str, stderr: &str, exit_code: i32) -> Result<HexTranscript, HexError> {
    let parsed = serde_json::from_str::<Value>(stdout.trim()).ok();

    if exit_code != 0 {
        let message = parsed
            .as_ref()
            .and_then(|value| string_field(value, "message"))
            .or_else(|| non_empty(stderr))
            .or_else(|| non_empty(stdout))
            .unwrap_or_else(|| format!("Hex exited with code {exit_code}."));
        return Err(HexError::Transcribe { message });
    }

    let Some(value) = parsed else {
        return Err(HexError::Protocol {
            message: String::from("`hex transcribe --json` did not return JSON."),
        });
    };
    if value.get("status").and_then(Value::as_str) == Some("error") {
        return Err(HexError::Transcribe {
            message: string_field(&value, "message")
                .unwrap_or_else(|| String::from("Hex reported an unknown error.")),
        });
    }

    let mut words = value
        .get("words")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |words| parse_words(words));
    let segments = value
        .get("segments")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |segments| parse_segments(segments));

    if words.is_empty() {
        words = segments
            .iter()
            .flat_map(|segment| segment.words.iter().cloned())
            .collect();
    }

    let mut text = value
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if text.is_empty() {
        text = words
            .iter()
            .map(|word| word.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
    }
    if text.is_empty() && segments.is_empty() {
        return Err(HexError::Protocol {
            message: String::from("Hex returned a transcript without text."),
        });
    }

    Ok(HexTranscript {
        text,
        language: value
            .get("language")
            .and_then(Value::as_str)
            .map(str::to_owned),
        model: value.get("model").and_then(model_label),
        duration: value
            .get("duration")
            .or_else(|| value.get("audio_duration"))
            .and_then(Value::as_f64)
            .filter(|duration| duration.is_finite() && *duration > 0.0),
        segments,
        words,
    })
}

fn parse_segments(values: &[Value]) -> Vec<HexSegment> {
    values
        .iter()
        .filter_map(|value| {
            let text = string_field(value, "text")?;
            let (start, end) = timestamp_pair(value).unwrap_or((0.0, 0.0));
            let mut words = value
                .get("words")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |words| parse_words(words));
            if words.is_empty() && end > start && !text.is_empty() {
                words = distribute_words(&text, start, end);
            }
            Some(HexSegment {
                text,
                start,
                end,
                words,
            })
        })
        .collect()
}

fn parse_words(values: &[Value]) -> Vec<CaptionWord> {
    let mut words: Vec<CaptionWord> = values
        .iter()
        .filter_map(|value| {
            let text = string_field(value, "text")
                .or_else(|| string_field(value, "word"))?
                .trim()
                .to_owned();
            if !is_speech_word(&text) {
                return None;
            }
            let (start, end) = timestamp_pair(value)?;
            (end > start).then_some(CaptionWord { text, start, end })
        })
        .collect();
    words.sort_by(|left, right| left.start.total_cmp(&right.start));
    words
}

fn timestamp_pair(value: &Value) -> Option<(f64, f64)> {
    if let Some(timestamp) = value.get("timestamp").and_then(Value::as_array) {
        let start = timestamp.first().and_then(Value::as_f64)?;
        let end = timestamp.get(1).and_then(Value::as_f64)?;
        if start.is_finite() && end.is_finite() && end > start {
            return Some((start, end));
        }
    }
    let start = number_field(value, "start")
        .or_else(|| number_field(value, "start_time"))
        .or_else(|| number_field(value, "startTime"))?;
    let end = number_field(value, "end")
        .or_else(|| number_field(value, "end_time"))
        .or_else(|| number_field(value, "endTime"))?;
    if start.is_finite() && end.is_finite() && end > start {
        Some((start, end))
    } else {
        None
    }
}

fn distribute_words(text: &str, start: f64, end: f64) -> Vec<CaptionWord> {
    let tokens: Vec<&str> = text
        .split_whitespace()
        .filter(|word| is_speech_word(word))
        .collect();
    if tokens.is_empty() || end <= start {
        return Vec::new();
    }
    let weights: Vec<f64> = tokens.iter().map(|word| word_weight(word)).collect();
    let total: f64 = weights.iter().sum::<f64>().max(1.0);
    let span = end - start;
    let mut cumulative = 0.0_f64;
    let mut output = Vec::with_capacity(tokens.len());

    for (word, weight) in tokens.iter().zip(&weights) {
        let word_start = start + cumulative / total * span;
        cumulative += weight;
        let word_end = start + cumulative / total * span;
        output.push(CaptionWord {
            text: (*word).to_owned(),
            start: round_ms(word_start),
            end: round_ms(word_end.max(word_start + MIN_WORD_DURATION).min(end)),
        });
    }
    output
}

fn word_weight(word: &str) -> f64 {
    let letters = word
        .chars()
        .filter(|character| character.is_alphanumeric() || *character == '\'')
        .count();
    letters.max(1) as f64 + 1.0
}

fn merge_spans(speech: &[SpeechRange], audio_duration: f64) -> Vec<SpeechRange> {
    let mut spans: Vec<SpeechRange> = speech
        .iter()
        .copied()
        .filter(|span| span.start.is_finite() && span.end.is_finite() && span.end > span.start)
        .map(|span| SpeechRange {
            start: span.start.max(0.0),
            end: if audio_duration > 0.0 {
                span.end.min(audio_duration)
            } else {
                span.end
            },
        })
        .filter(|span| span.end > span.start)
        .collect();
    spans.sort_by(|left, right| left.start.total_cmp(&right.start));

    let mut merged: Vec<SpeechRange> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(previous) = merged.last_mut()
            && span.start <= previous.end
        {
            previous.end = previous.end.max(span.end);
            continue;
        }
        merged.push(span);
    }
    merged
}

fn locate(spans: &[SpeechRange], target: f64) -> (f64, usize) {
    let mut remaining = target.max(0.0);
    for (index, span) in spans.iter().enumerate() {
        let length = span.end - span.start;
        if remaining <= length {
            return (span.start + remaining.min(length), index);
        }
        remaining -= length;
    }
    match spans.last() {
        Some(span) => (span.end, spans.len().saturating_sub(1)),
        None => (0.0, 0),
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn number_field(value: &Value, key: &str) -> Option<f64> {
    value
        .get(key)
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn model_label(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| string_field(value, "name"))
        .or_else(|| string_field(value, "id"))
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn capitalize(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().collect::<String>() + characters.as_str(),
        None => String::new(),
    }
}

fn round_ms(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

struct CommandOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_command(
    command: &mut Command,
    cancel: Option<&AtomicBool>,
) -> Result<CommandOutput, HexError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| HexError::Launch {
            message: format!("could not start Hex: {error}"),
        })?;

    let stdout = spawn_reader(child.stdout.take());
    let stderr = spawn_reader(child.stderr.take());
    let status = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            join_reader(stdout);
            join_reader(stderr);
            return Err(HexError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(CANCEL_POLL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(HexError::Launch {
                    message: format!("could not wait for Hex: {error}"),
                });
            }
        }
    };

    Ok(CommandOutput {
        status,
        stdout: join_reader(stdout),
        stderr: join_reader(stderr),
    })
}

fn spawn_reader<R: Read + Send + 'static>(
    reader: Option<R>,
) -> Option<thread::JoinHandle<Vec<u8>>> {
    reader.map(|mut reader| {
        thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = reader.read_to_end(&mut buffer);
            buffer
        })
    })
}

fn join_reader(handle: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

struct TempAudio {
    path: PathBuf,
}

impl TempAudio {
    fn create(samples: &[f32], sample_rate: u32) -> Result<Self, HexError> {
        let bytes = wav_bytes(samples, sample_rate)?;
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "ezdit-hex-{}-{counter}-{nanos}.wav",
            std::process::id()
        ));
        fs::write(&path, bytes).map_err(|error| HexError::Transcribe {
            message: format!("could not write the temporary audio file: {error}"),
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempAudio {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn wav_bytes(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, HexError> {
    if sample_rate == 0 {
        return Err(HexError::Transcribe {
            message: String::from("the mixdown has no sample rate."),
        });
    }
    let data_bytes = samples
        .len()
        .checked_mul(2)
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| HexError::Transcribe {
            message: String::from("the mixdown is too long for Hex."),
        })?;
    let riff_bytes = 36_u32.saturating_add(data_bytes);
    let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&riff_bytes.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes()); // PCM chunk size.
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM.
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // Mono.
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.saturating_mul(2).to_le_bytes()); // Byte rate.
    bytes.extend_from_slice(&2_u16.to_le_bytes()); // Block align.
    bytes.extend_from_slice(&16_u16.to_le_bytes()); // Bits per sample.
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        let clamped = f64::from(sample.clamp(-1.0, 1.0));
        let pcm = (clamped * f64::from(i16::MAX)).round() as i16;
        bytes.extend_from_slice(&pcm.to_le_bytes());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const RUNNING_STATUS: &str = r#"{
      "version": 6,
      "status": "status",
      "app_version": "3.7.0",
      "pid": 1469,
      "listener": { "running": true, "status": "Enabled" },
      "model": {
        "id": "fluid_speech_pro",
        "name": "Fluid Speech Pro",
        "language": "auto",
        "installed": true,
        "backend": {
          "kind": "vulkan",
          "device": "NVIDIA GeForce RTX 3070 Laptop GPU"
        }
      }
    }"#;

    fn binary() -> PathBuf {
        PathBuf::from("/usr/bin/hex")
    }

    #[test]
    fn running_status_is_parsed() {
        let status = parse_status(RUNNING_STATUS, 0, &binary()).expect("status");
        assert_eq!(status.app_version.as_deref(), Some("3.7.0"));
        assert!(status.running);
        let model = status.model.as_ref().expect("model");
        assert_eq!(model.id, "fluid_speech_pro");
        assert_eq!(model.name, "Fluid Speech Pro");
        assert_eq!(model.backend.as_deref(), Some("vulkan"));
        assert_eq!(
            model.device.as_deref(),
            Some("NVIDIA GeForce RTX 3070 Laptop GPU")
        );
        assert!(model.installed);
        assert_eq!(status.summary(), "Hex 3.7.0 · Fluid Speech Pro (Vulkan)");
        assert!(status.detail().contains("RTX 3070"));
        assert!(status.can_transcribe());
    }

    #[test]
    fn stopped_daemon_with_exit_three_is_still_installed() {
        let status = parse_status("", HEX_STOPPED_EXIT_CODE, &binary()).expect("status");
        assert!(!status.running);
        assert!(status.app_version.is_none());
        assert!(status.model.is_none());
        assert_eq!(status.summary(), "Hex installed · daemon stopped");
        assert!(status.detail().contains("Transcription still works"));
        assert!(status.can_transcribe());

        let json = parse_status(
            r#"{"version":6,"status":"error","code":"not-running","message":"not running","app_version":"3.7.0"}"#,
            HEX_STOPPED_EXIT_CODE,
            &binary(),
        )
        .expect("status");
        assert!(!json.running);
        assert_eq!(json.app_version.as_deref(), Some("3.7.0"));
    }

    #[test]
    fn unknown_status_exit_is_an_actionable_error() {
        let error = parse_status("", 1, &binary()).unwrap_err();
        assert!(matches!(error, HexError::Protocol { .. }));
        assert!(error.to_string().contains("unexpected reply"));
    }

    #[test]
    fn missing_binary_reports_launch_failure() {
        let client = HexClient::new("/definitely/not/hex");
        let error = client.status().unwrap_err();
        assert!(matches!(error, HexError::Launch { .. }));
        assert!(error.to_string().contains("could not be started"));
    }

    #[test]
    fn plain_text_transcript_has_no_timings() {
        let transcript = parse_transcribe(
            r#"{"version":6,"status":"transcript","text":"So I just tried Hex."}"#,
            "",
            0,
        )
        .expect("transcript");
        assert_eq!(transcript.text, "So I just tried Hex.");
        assert!(transcript.words.is_empty());
        assert!(transcript.segments.is_empty());
        assert!(transcript.duration.is_none());
    }

    #[test]
    fn word_timings_are_used_directly() {
        let transcript = parse_transcribe(
            r#"{
              "version": 6,
              "status": "transcript",
              "text": "Hello there.",
              "language": "en",
              "model": "fluid_speech_pro",
              "duration": 2.4,
              "words": [
                {"text": "Hello", "start": 0.2, "end": 0.5},
                {"text": "there.", "start": 0.55, "end": 0.9}
              ]
            }"#,
            "",
            0,
        )
        .expect("transcript");
        assert_eq!(transcript.words.len(), 2);
        assert_eq!(transcript.words[0].text, "Hello");
        assert_eq!(transcript.words[0].start, 0.2);
        assert_eq!(transcript.words[1].end, 0.9);
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.model.as_deref(), Some("fluid_speech_pro"));
        assert_eq!(transcript.duration, Some(2.4));
    }

    #[test]
    fn segment_timings_are_distributed_into_words() {
        let transcript = parse_transcribe(
            r#"{
              "version": 6,
              "status": "transcript",
              "text": "Hello there.",
              "segments": [
                {"text": "Hello there.", "start": 1.0, "end": 2.0}
              ]
            }"#,
            "",
            0,
        )
        .expect("transcript");
        assert_eq!(transcript.segments.len(), 1);
        assert_eq!(transcript.words.len(), 2);
        assert_eq!(transcript.words[0].start, 1.0);
        assert_eq!(transcript.words[1].end, 2.0);
        assert!(transcript.words[1].start > transcript.words[0].start);
    }

    #[test]
    fn transcribe_errors_use_hex_message() {
        let error = parse_transcribe(
            r#"{"version":6,"status":"error","code":"failed","message":"couldn't read clip: No such file"}"#,
            "",
            1,
        )
        .unwrap_err();
        assert!(matches!(error, HexError::Transcribe { .. }));
        assert!(error.to_string().contains("couldn't read clip"));
    }

    #[test]
    fn plain_text_is_aligned_to_speech_intervals() {
        let speech = vec![
            SpeechRange {
                start: 0.5,
                end: 1.0,
            },
            SpeechRange {
                start: 2.0,
                end: 2.6,
            },
        ];
        let words = align_words_to_speech("Hello there. General Kenobi.", &speech, 3.0);
        assert_eq!(words.len(), 4);

        for word in &words {
            assert!(word.end > word.start, "{word:?}");
            assert!(
                speech
                    .iter()
                    .any(|span| word.start >= span.start - 1e-6 && word.end <= span.end + 1e-6),
                "{word:?} should sit inside a speech interval"
            );
        }
        let there = &words[1];
        let general = &words[2];
        assert!(
            general.start - there.end >= 0.9,
            "the pause between phrases must survive: {there:?} {general:?}"
        );
        assert!(
            words
                .windows(2)
                .all(|pair| pair[1].start >= pair[0].end - 1e-6)
        );
    }

    #[test]
    fn alignment_falls_back_to_the_audio_duration() {
        let words = align_words_to_speech("one two three four", &[], 4.0);
        assert_eq!(words.len(), 4);
        assert!((words[0].start - 0.0).abs() < 1e-6);
        assert!((words[3].end - 4.0).abs() < 1e-6);
        for word in &words {
            assert!(word.end > word.start);
        }
    }

    #[test]
    fn alignment_filters_empty_text() {
        assert!(align_words_to_speech("   ", &[], 1.0).is_empty());
    }

    #[test]
    fn plain_reply_is_aligned_with_audio_samples() {
        let transcript = parse_transcribe(
            r#"{"version":6,"status":"transcript","text":"Hello there from Hex."}"#,
            "",
            0,
        )
        .expect("transcript");
        let samples = vec![0.0_f32; 16_000 * 2];
        let aligned = transcript.with_speech_alignment(&samples, 16_000);
        assert_eq!(aligned.words.len(), 4);
        assert_eq!(aligned.duration, Some(2.0));
        assert!(aligned.words.iter().all(|word| word.end > word.start));
    }

    #[test]
    fn transcript_converts_to_the_shared_shape() {
        let transcript = parse_transcribe(
            r#"{"version":6,"status":"transcript","text":"Hello","language":"en"}"#,
            "",
            0,
        )
        .expect("transcript")
        .with_speech_alignment(&vec![0.0_f32; 16_000], 16_000);
        let shared = transcript.into_transcript(1.0);
        assert_eq!(shared.text, "Hello");
        assert_eq!(shared.language.as_deref(), Some("en"));
        assert_eq!(shared.model, "hex");
        assert_eq!(shared.duration, 1.0);
        assert_eq!(shared.words.len(), 1);
    }

    #[test]
    fn wav_bytes_are_pcm16_mono() {
        let bytes = wav_bytes(&[0.0, 0.5, -0.5], 16_000).expect("wav");
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(bytes.len(), 44 + 6);
        assert_eq!(u16::from_le_bytes([bytes[20], bytes[21]]), 1);
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 1);
        assert_eq!(
            u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
            16_000
        );
        assert_eq!(
            u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            6
        );
    }

    fn sample_pipeline() -> HexTextPipeline {
        HexTextPipeline {
            vocabulary: vec![
                HexVocabularyEntry {
                    term: String::from("deepseek"),
                    sounds_like: vec![
                        String::from("deep six"),
                        String::from("dep sick"),
                        String::from("dipsick"),
                    ],
                },
                HexVocabularyEntry {
                    term: String::from("t3"),
                    sounds_like: vec![String::from("the three"), String::from("d3")],
                },
            ],
            vocabulary_enabled: true,
            replacements: vec![HexTextReplacement {
                matched_phrase: String::from("excalibur"),
                output: String::from("Excalidraw"),
            }],
            spoken_formatting: true,
            spoken_symbols: true,
            filler_words: true,
        }
    }

    #[test]
    fn vocabulary_and_replacements_swap_mishearings() {
        let pipeline = sample_pipeline();
        assert_eq!(
            apply_text_pipeline("I asked deep six about the three and excalibur.", &pipeline),
            "I asked deepseek about t3 and Excalidraw."
        );
        // Longest sounds-like wins and sentence-start capitalisation is kept.
        assert_eq!(
            apply_text_pipeline("Deep six is fast.", &pipeline),
            "Deepseek is fast."
        );
        // Word boundaries: no swap inside a longer word.
        assert_eq!(
            apply_text_pipeline("pressthe threefold path", &pipeline),
            "pressthe threefold path"
        );
    }

    #[test]
    fn vocabulary_is_skipped_when_boost_is_off() {
        let mut pipeline = sample_pipeline();
        pipeline.vocabulary_enabled = false;
        assert_eq!(apply_text_pipeline("deep six", &pipeline), "deep six");
    }

    #[test]
    fn filler_symbols_and_formatting_are_applied() {
        let pipeline = sample_pipeline();
        assert_eq!(
            apply_text_pipeline("um hello comma world new line hashtag t3", &pipeline),
            "hello, world\n#t3"
        );
        assert_eq!(
            apply_text_pipeline("open quote hello there close quote", &pipeline),
            "\"hello there\""
        );
        assert_eq!(
            apply_text_pipeline(
                "is that true question mark yes exclamation point",
                &pipeline
            ),
            "is that true? yes!"
        );
        assert_eq!(
            apply_text_pipeline("first part new paragraph second part", &pipeline),
            "first part\n\nsecond part"
        );
    }

    #[test]
    fn disabled_token_rules_leave_text_alone() {
        let mut pipeline = sample_pipeline();
        pipeline.filler_words = false;
        pipeline.spoken_symbols = false;
        pipeline.spoken_formatting = false;
        assert_eq!(
            apply_text_pipeline("um hello comma world", &pipeline),
            "um hello comma world"
        );
    }

    #[test]
    fn timed_words_merge_phrase_matches_and_drop_fillers() {
        let pipeline = sample_pipeline();
        let transcript = HexTranscript {
            text: String::from("um deep six rocks"),
            language: None,
            model: None,
            duration: None,
            segments: Vec::new(),
            words: vec![
                CaptionWord {
                    text: String::from("um"),
                    start: 0.0,
                    end: 0.1,
                },
                CaptionWord {
                    text: String::from("deep"),
                    start: 0.2,
                    end: 0.4,
                },
                CaptionWord {
                    text: String::from("six"),
                    start: 0.4,
                    end: 0.6,
                },
                CaptionWord {
                    text: String::from("rocks"),
                    start: 0.7,
                    end: 1.0,
                },
            ],
        }
        .with_text_pipeline(&pipeline);
        assert_eq!(transcript.text, "deepseek rocks");
        assert_eq!(transcript.words.len(), 2);
        assert_eq!(transcript.words[0].text, "deepseek");
        assert_eq!(transcript.words[0].start, 0.2);
        assert_eq!(transcript.words[0].end, 0.6);
    }

    #[test]
    fn status_labs_and_pipeline_detail_are_reported() {
        let mut status = parse_status(RUNNING_STATUS, 0, &binary()).expect("status");
        status.labs = vec![
            String::from("spoken-formatting"),
            String::from("filler-words"),
        ];
        status.vocabulary_count = Some(2);
        let detail = status.detail();
        assert!(detail.contains("2 vocabulary terms"), "{detail}");
        assert!(detail.contains("spoken formatting"), "{detail}");
        assert!(detail.contains("filler cleanup"), "{detail}");
    }

    #[test]
    fn vocabulary_settings_and_start_replies_parse() {
        let entries = parse_vocabulary(
            r#"{"version":6,"status":"vocabulary","entries":[{"term":"deepseek","sounds_like":["deep six"]}]}"#,
            0,
        )
        .expect("vocabulary");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].term, "deepseek");
        assert_eq!(entries[0].sounds_like, vec![String::from("deep six")]);

        let stopped = parse_vocabulary("", HEX_STOPPED_EXIT_CODE).unwrap_err();
        assert!(matches!(stopped, HexError::Protocol { .. }));

        let settings = parse_settings(
            r#"{"version":6,"status":"settings","settings":[{"key":"labs.filler_words","value":true},{"key":"vocabulary_boost","value":"normal"},{"key":"dictation_processing.default_mode","value":{"replacements":[{"matched_phrase":"excalibur","output":"Excalidraw"}]}}]}"#,
            0,
        )
        .expect("settings");
        let vocabulary = vec![HexVocabularyEntry {
            term: String::from("t3"),
            sounds_like: vec![String::from("the three")],
        }];
        let pipeline = pipeline_from_parts(vocabulary, true, &settings);
        assert!(pipeline.filler_words);
        assert_eq!(pipeline.replacements.len(), 1);
        assert_eq!(pipeline.replacements[0].output, "Excalidraw");

        parse_start(
            r#"{"version":6,"status":"done","message":"Hex is already running"}"#,
            "",
            0,
        )
        .expect("start");
        let error = parse_start("", "", 1).unwrap_err();
        assert!(matches!(error, HexError::Launch { .. }));
    }

    #[test]
    fn detection_skips_directories_and_missing_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hex");
        fs::write(&path, b"#!/bin/sh\n").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        assert_eq!(first_executable(vec![dir.path().to_path_buf()]), None);
        assert_eq!(
            first_executable(vec![dir.path().join("missing"), path.clone()]),
            Some(path)
        );
    }

    #[cfg(unix)]
    #[test]
    fn fake_binary_status_and_transcribe_round_trip() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let binary = dir.path().join("hex");
        fs::write(
            &binary,
            format!(
                "#!/bin/sh\ncase \"$1\" in\nstatus) cat <<'JSON'\n{RUNNING_STATUS}\nJSON\n;;\ntranscribe) echo '{{\"version\":6,\"status\":\"transcript\",\"text\":\"Hello from Hex.\"}}' ;;\n*) exit 2 ;;\nesac\n"
            ),
        )
        .expect("write fake");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("chmod");

        let client = HexClient::new(&binary);
        let status = client.status().expect("status");
        assert_eq!(status.app_version.as_deref(), Some("3.7.0"));

        let audio = dir.path().join("audio.wav");
        fs::write(&audio, b"RIFF").expect("audio");
        let transcript = client
            .transcribe_file(&audio, Some("en"), None)
            .expect("transcribe");
        assert_eq!(transcript.text, "Hello from Hex.");
    }

    #[cfg(unix)]
    #[test]
    fn fake_binary_exit_three_marks_hex_stopped() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let binary = dir.path().join("hex");
        fs::write(&binary, "#!/bin/sh\nexit 3\n").expect("write");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("chmod");

        let status = HexClient::new(&binary).status().expect("status");
        assert!(!status.running);
        assert_eq!(status.summary(), "Hex installed · daemon stopped");
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_kills_the_hex_process() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        let dir = tempfile::tempdir().expect("tempdir");
        let binary = dir.path().join("hex");
        fs::write(&binary, "#!/bin/sh\nsleep 30\n").expect("write");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("chmod");
        let audio = dir.path().join("audio.wav");
        fs::write(&audio, b"RIFF").expect("audio");

        let cancel = Arc::new(AtomicBool::new(true));
        let error = HexClient::new(&binary)
            .transcribe_file_with_cancel(&audio, None, None, Some(&cancel))
            .unwrap_err();
        assert!(matches!(error, HexError::Cancelled));
    }
}
