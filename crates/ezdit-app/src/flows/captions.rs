//! Caption generation: mix the audible timeline, transcribe it with Hex and commit one track.
//!
//! The flow renders the audible span through the shared mixdown planner (the same levels preview
//! and export use), hands 16 kHz mono audio to the external Hex app off the UI thread and shifts
//! word timings back onto the timeline. The result is committed with
//! [`ezdit_model::ops::set_project_captions`] inside one store edit: a whole generation is exactly
//! one undo entry, and generating the same track again is a no-op.
//!
//! The transcriber is a trait so the shell can use Hex and tests can run without it.
//! [`CaptionOptions`] carries language and grouping overrides from the dialog.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ezdit_audio::{AudioError, AudioSource, MixdownOptions, plan_mixdown, render_mixdown};
use ezdit_ml::{CaptionLayoutOptions, HexClient, HexError, MlError, Transcript, layout_captions};
use ezdit_model::{Caption, CaptionWord, Store, ops};
use thiserror::Error;

/// Sample rate the caption mixdown uses.
pub const CAPTION_SAMPLE_RATE: u32 = 16_000;

/// One generation is one undo entry with this label.
pub const CAPTIONS_UNDO_LABEL: &str = "Generate captions";

/// Caption flow errors. Every message is a sentence the dialog can show.
#[derive(Debug, Error)]
pub enum CaptionsError {
    /// The project has no audible clips.
    #[error("There is no audio on the timeline to transcribe.")]
    NoAudio,

    /// Hex returned no usable words.
    #[error("No speech was detected, so no captions were added.")]
    NoSpeech,

    /// The user cancelled generation.
    #[error("Caption generation was cancelled.")]
    Cancelled,

    /// Audio mixing failed.
    #[error("{0}")]
    Audio(#[from] AudioError),

    /// The model or inference failed.
    #[error("{0}")]
    Ml(#[from] MlError),
}

/// A step the dialog can show while generation runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionPhase {
    /// Rendering the audible span to 16 kHz mono.
    Mixing,
    /// Hex is running inference.
    Transcribing,
    /// Grouping words into timeline captions.
    LayingOut,
    /// The captions are committed.
    Done,
}

impl CaptionPhase {
    /// A short status line for this step.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::Mixing => "Mixing timeline audio",
            Self::Transcribing => "Transcribing speech",
            Self::LayingOut => "Laying out captions",
            Self::Done => "Captions ready",
        }
    }
}

/// One progress update from [`generate`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionProgress {
    /// Current step.
    pub phase: CaptionPhase,
    /// Overall progress in `0..=1`.
    pub progress: f64,
}

/// User options from the captions dialog.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptionOptions {
    /// ISO language code, or `None` / `"auto"` to detect.
    pub language: Option<String>,
    /// Grouping and line-wrapping overrides.
    pub layout: CaptionLayoutOptions,
}

/// The transcription seam; the shell passes a detected [`HexClient`].
pub trait CaptionTranscriber {
    /// Transcribes 16 kHz mono samples.
    ///
    /// `cancel` is polled by the implementation and should yield [`MlError::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns [`MlError`] when Hex is missing, transcription fails or the call is cancelled.
    fn transcribe(
        &self,
        samples: &[f32],
        language: Option<&str>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Transcript, MlError>;
}

impl CaptionTranscriber for HexClient {
    fn transcribe(
        &self,
        samples: &[f32],
        language: Option<&str>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Transcript, MlError> {
        let duration = samples.len() as f64 / f64::from(CAPTION_SAMPLE_RATE);
        match self.transcribe_samples(samples, CAPTION_SAMPLE_RATE, language, Some(cancel)) {
            Ok(transcript) => Ok(transcript.into_transcript(duration)),
            Err(HexError::Cancelled) => Err(MlError::Cancelled),
            Err(error) => Err(MlError::Inference {
                message: error.to_string(),
            }),
        }
    }
}

/// A finished generation, before or after it is committed.
#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedCaptions {
    /// Timeline captions, sorted by start time.
    pub captions: Vec<Caption>,
    /// The raw transcript, for the dialog's language and word count.
    pub transcript: Transcript,
    /// Timeline time the mixed span started at; word timings were shifted by it.
    pub offset: f64,
    /// Rendered audio duration in seconds.
    pub duration: f64,
    /// Rate the audio was mixed at.
    pub sample_rate: u32,
}

impl GeneratedCaptions {
    /// Number of word timings written across every caption.
    #[must_use]
    pub fn words(&self) -> usize {
        self.captions
            .iter()
            .map(|caption| caption.words.len())
            .sum()
    }
}

/// The audible span of a project: first clip start to the timeline end.
#[must_use]
pub fn audible_span(project: &ezdit_model::Project) -> Option<(f64, f64)> {
    let window = plan_mixdown(project);
    let start = window
        .segments
        .iter()
        .map(|segment| segment.timeline_start)
        .fold(f64::INFINITY, f64::min);
    if !start.is_finite() {
        return None;
    }
    let end = project.duration().max(start);
    (end > start).then_some((start, end))
}

/// Mixes the audible span, transcribes it and lays out timeline captions.
///
/// Nothing is written to the document; call [`apply_to_store`] or [`generate_and_apply`] to commit
/// the result as one undo entry.
///
/// # Errors
///
/// Returns [`CaptionsError::NoAudio`] for an empty timeline, [`CaptionsError::NoSpeech`] when the
/// transcript has no usable words, and the transcriber/audio error otherwise.
pub fn generate(
    project: &ezdit_model::Project,
    audio: &dyn AudioSource,
    transcriber: &dyn CaptionTranscriber,
    options: &CaptionOptions,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(CaptionProgress),
) -> Result<GeneratedCaptions, CaptionsError> {
    let Some((start, end)) = audible_span(project) else {
        return Err(CaptionsError::NoAudio);
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(CaptionsError::Cancelled);
    }
    on_progress(CaptionProgress {
        phase: CaptionPhase::Mixing,
        progress: 0.0,
    });
    let mix = MixdownOptions {
        sample_rate: CAPTION_SAMPLE_RATE,
        channels: 1,
        master_volume: 1.0,
        range: Some((start, end)),
    };
    let buffer = render_mixdown(project, audio, &mix)?;
    if buffer.samples.is_empty() {
        return Err(CaptionsError::NoAudio);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(CaptionsError::Cancelled);
    }
    on_progress(CaptionProgress {
        phase: CaptionPhase::Transcribing,
        progress: 0.2,
    });
    let language = options
        .language
        .as_deref()
        .filter(|language| !language.is_empty() && *language != "auto");
    let transcript = match transcriber.transcribe(&buffer.samples, language, cancel) {
        Ok(transcript) => transcript,
        Err(MlError::Cancelled) => return Err(CaptionsError::Cancelled),
        Err(error) => return Err(CaptionsError::Ml(error)),
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(CaptionsError::Cancelled);
    }
    on_progress(CaptionProgress {
        phase: CaptionPhase::LayingOut,
        progress: 0.9,
    });

    let words: Vec<CaptionWord> = transcript
        .words
        .iter()
        .map(|word| CaptionWord {
            text: word.text.clone(),
            start: word.start + start,
            end: word.end + start,
        })
        .collect();
    let mut captions = layout_captions(&words, &options.layout);
    if captions.is_empty() {
        return Err(CaptionsError::NoSpeech);
    }
    // Generated captions inherit the project-wide default style, if one was
    // picked globally, instead of falling back to hard-coded defaults.
    if let Some(default_style) = project.caption_style() {
        for caption in &mut captions {
            caption.style = Some(default_style.clone());
        }
    }
    on_progress(CaptionProgress {
        phase: CaptionPhase::Done,
        progress: 1.0,
    });
    Ok(GeneratedCaptions {
        captions,
        transcript,
        offset: start,
        duration: end - start,
        sample_rate: buffer.sample_rate,
    })
}

/// Commits `captions` as the project's whole caption track in one undo entry.
///
/// Returns `false` without recording history when the track already matches.
pub fn apply_to_store(store: &mut Store, captions: Vec<Caption>) -> bool {
    let current = store.project_arc();
    let next = ops::set_project_captions(&current, captions);
    if Arc::ptr_eq(&current, &next) {
        return false;
    }
    store.execute(
        CAPTIONS_UNDO_LABEL,
        Box::new(move |project| {
            if *project == *next {
                return false;
            }
            *project = (*next).clone();
            true
        }),
    )
}

/// Generates captions for the store's project and commits them as one undo entry.
///
/// # Errors
///
/// Propagates [`generate`]'s errors; a failed run leaves the document untouched.
pub fn generate_and_apply(
    store: &mut Store,
    audio: &dyn AudioSource,
    transcriber: &dyn CaptionTranscriber,
    options: &CaptionOptions,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(CaptionProgress),
) -> Result<GeneratedCaptions, CaptionsError> {
    let project = store.project_arc();
    let generated = generate(&project, audio, transcriber, options, cancel, on_progress)?;
    apply_to_store(store, generated.captions.clone());
    Ok(generated)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use ezdit_audio::AudioBuffer;
    use ezdit_core::AssetId;
    use ezdit_ml::Transcript;
    use ezdit_model::{
        Clip, ClipEffects, ClipKeyframes, ClipKind, Extra, Project, ProjectId, Track, TrackId,
        TrackKind, Transform,
    };

    use super::*;

    struct FakeAudio {
        rate: u32,
        channels: u16,
    }

    impl AudioSource for FakeAudio {
        fn decode(
            &self,
            _asset: &AssetId,
            start: f64,
            end: f64,
        ) -> Result<AudioBuffer, AudioError> {
            let frames = (((end - start) * f64::from(self.rate)).ceil() as usize).max(1);
            let samples = vec![0.25; frames * usize::from(self.channels)];
            Ok(AudioBuffer {
                sample_rate: self.rate,
                channels: self.channels,
                samples,
            })
        }
    }

    struct FakeTranscriber {
        words: Vec<CaptionWord>,
        error: Option<MlError>,
    }

    impl CaptionTranscriber for FakeTranscriber {
        fn transcribe(
            &self,
            _samples: &[f32],
            _language: Option<&str>,
            _cancel: &Arc<AtomicBool>,
        ) -> Result<Transcript, MlError> {
            if let Some(error) = &self.error {
                return Err(match error {
                    MlError::Cancelled => MlError::Cancelled,
                    other => MlError::Inference {
                        message: other.to_string(),
                    },
                });
            }
            Ok(Transcript {
                text: self
                    .words
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                words: self.words.clone(),
                language: Some("en".to_owned()),
                model: "test".to_owned(),
                duration: 2.0,
            })
        }
    }

    fn spoken() -> Vec<CaptionWord> {
        vec![
            CaptionWord {
                text: "Hello".to_owned(),
                start: 0.1,
                end: 0.4,
            },
            CaptionWord {
                text: "there".to_owned(),
                start: 0.5,
                end: 0.8,
            },
        ]
    }

    fn project() -> Project {
        let mut project = Project::blank(ProjectId::from("p"), "Project");
        project.tracks.push(Track {
            id: TrackId::from("track-audio"),
            kind: TrackKind::Audio,
            name: "Audio".to_owned(),
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ezdit_core::ClipId::from("clip-audio"),
                name: "Narration".to_owned(),
                kind: ClipKind::Audio,
                start: 2.0,
                duration: 2.0,
                source_in: 0.0,
                media_id: Some(AssetId::from("asset-audio")),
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
            }],
            extra: Extra::new(),
        });
        project
    }

    #[test]
    fn words_are_shifted_onto_the_timeline() {
        let audio = FakeAudio {
            rate: 48_000,
            channels: 2,
        };
        let transcriber = FakeTranscriber {
            words: spoken(),
            error: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut phases = Vec::new();
        let generated = generate(
            &project(),
            &audio,
            &transcriber,
            &CaptionOptions::default(),
            &cancel,
            |progress| phases.push(progress.phase),
        )
        .unwrap();
        assert_eq!(generated.sample_rate, CAPTION_SAMPLE_RATE);
        assert_eq!(generated.offset, 2.0);
        assert_eq!(generated.captions.len(), 1);
        assert_eq!(generated.captions[0].start, 2.1);
        // The minimum caption duration extends the block to 0.8 s after it starts.
        assert!((generated.captions[0].end - 2.9).abs() < 1e-9);
        assert_eq!(generated.words(), 2);
        assert_eq!(
            phases,
            vec![
                CaptionPhase::Mixing,
                CaptionPhase::Transcribing,
                CaptionPhase::LayingOut,
                CaptionPhase::Done
            ]
        );
    }

    #[test]
    fn one_generation_is_one_undo_entry() {
        let audio = FakeAudio {
            rate: 48_000,
            channels: 2,
        };
        let transcriber = FakeTranscriber {
            words: spoken(),
            error: None,
        };
        let mut store = Store::new(project());
        let cancel = Arc::new(AtomicBool::new(false));
        let generated = generate_and_apply(
            &mut store,
            &audio,
            &transcriber,
            &CaptionOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(store.history_len(), 1);
        assert_eq!(store.project().captions, generated.captions);
        assert!(store.undo());
        assert!(store.project().captions.is_empty());
        assert!(store.redo());
        assert_eq!(store.project().captions, generated.captions);
    }

    #[test]
    fn regenerating_the_same_captions_records_nothing() {
        let mut store = Store::new(project());
        let captions = vec![Caption {
            id: ezdit_core::CaptionId::from("c1"),
            start: 0.0,
            end: 1.0,
            text: "hello".to_owned(),
            words: Vec::new(),
            style: None,
            extra: Extra::new(),
        }];
        assert!(apply_to_store(&mut store, captions.clone()));
        assert_eq!(store.history_len(), 1);
        assert!(!apply_to_store(&mut store, captions));
        assert_eq!(store.history_len(), 1);
    }

    #[test]
    fn an_empty_timeline_has_no_audio() {
        let audio = FakeAudio {
            rate: 48_000,
            channels: 2,
        };
        let transcriber = FakeTranscriber {
            words: spoken(),
            error: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let error = generate(
            &Project::blank(ProjectId::from("empty"), "Empty"),
            &audio,
            &transcriber,
            &CaptionOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, CaptionsError::NoAudio));
    }

    #[test]
    fn silence_is_reported_instead_of_adding_an_empty_track() {
        let audio = FakeAudio {
            rate: 48_000,
            channels: 2,
        };
        let transcriber = FakeTranscriber {
            words: Vec::new(),
            error: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let error = generate(
            &project(),
            &audio,
            &transcriber,
            &CaptionOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, CaptionsError::NoSpeech));
    }

    #[test]
    fn a_cancelled_transcription_leaves_the_store_untouched() {
        let audio = FakeAudio {
            rate: 48_000,
            channels: 2,
        };
        let transcriber = FakeTranscriber {
            words: spoken(),
            error: Some(MlError::Cancelled),
        };
        let mut store = Store::new(project());
        let cancel = Arc::new(AtomicBool::new(false));
        let error = generate_and_apply(
            &mut store,
            &audio,
            &transcriber,
            &CaptionOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, CaptionsError::Cancelled));
        assert_eq!(store.history_len(), 0);
        assert!(store.project().captions.is_empty());
    }

    #[test]
    fn audible_span_covers_the_first_clip_to_the_end() {
        assert_eq!(audible_span(&project()), Some((2.0, 4.0)));
        assert_eq!(
            audible_span(&Project::blank(ProjectId::from("empty"), "Empty")),
            None
        );
    }
}
