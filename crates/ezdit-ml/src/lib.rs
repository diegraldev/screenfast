//! Hex and Whisper captions, webcam matte, VAD and model management.
//!
//! ML runs on worker threads and is lazily initialised. Nothing here touches the preview path.
//! Caption generation talks to the external Hex app through [`hex`]; Whisper remains available
//! for offline model use.

#![forbid(unsafe_code)]

pub mod audio;
pub mod caption_edit;
pub mod caption_layout;
pub mod hex;
pub mod mask_smoother;
pub mod matte;
pub mod matte_cache;
pub mod models;
pub mod transcript;
pub mod vad;
#[cfg(feature = "whisper")]
pub mod whisper;

use ezdit_model::CaptionWord;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use caption_edit::{edit_caption_text, merge_captions, split_caption};
pub use caption_layout::{
    CaptionLayout, CaptionLayoutOptions, group_caption_words, layout_captions, layout_lines,
};
pub use hex::{
    HEX_DOWNLOAD_URL, HEX_ENV, HEX_STOPPED_EXIT_CODE, HexClient, HexError, HexModel, HexSegment,
    HexStatus, HexTextPipeline, HexTextReplacement, HexTranscript, HexVocabularyEntry,
    align_words_to_speech, apply_text_pipeline, detect_hex, hex_status, hex_status_with_pipeline,
    start_hex, transcribe_file,
};
pub use mask_smoother::{
    DEFAULT_MASK_SMOOTHING, MaskFrame, MaskSmoother, clamp01, feather_mask, mask_to_u8,
    person_alpha_from_masks, smoothstep, threshold_mask,
};
pub use matte::{
    MatteConfig, MatteDelegate, MatteNormalization, OnnxMatteProcessor, mask_from_output,
};
pub use matte_cache::{
    DEFAULT_MATTE_FPS, DEFAULT_MATTE_MASK_WIDTH, DEFAULT_MATTE_MAX_BYTES, DownsampledAlpha,
    MAX_MATTE_MASK_WIDTH, MIN_MATTE_MASK_WIDTH, MattePhase, MattePlan, MatteProgress,
    PrepareMatteOptions, PreparedMatte, ProjectMattes, downsample_alpha, mask_to_frame,
    matte_sample_index, plan_matte_samples, prepare_matte_cache,
};
pub use models::{
    DownloadProgress, DownloadedModel, MATTE_MODEL_BASE, MATTE_MODEL_ID, MODELS, ModelFileSpec,
    ModelKind, ModelManager, ModelSpec,
};
pub use transcript::{
    RawTranscriptChunk, estimate_word_duration, is_speech_word, merge_overlap_words,
    normalize_word_chunks, words_to_text,
};
pub use vad::{detect_idle, detect_speech, vad_segments};
#[cfg(feature = "whisper")]
pub use whisper::Transcriber;

/// A person-confidence mask. Low resolution by design.
#[derive(Clone, Debug, PartialEq)]
pub struct Mask {
    /// Mask width in pixels.
    pub width: u32,
    /// Mask height in pixels.
    pub height: u32,
    /// Row-major alpha values in `0..1`.
    pub alpha: Vec<f32>,
    /// Timeline/source time the mask was produced for.
    pub timestamp: f64,
}

/// Temporal and edge smoothing for the matte.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatteSmoothingOptions {
    pub smoothing: f64,
    pub feather: f64,
    pub threshold: f64,
    pub softness: f64,
}

impl Default for MatteSmoothingOptions {
    fn default() -> Self {
        Self {
            smoothing: 0.6,
            feather: 3.0,
            threshold: 0.0,
            softness: 0.1,
        }
    }
}

/// Matte processor options.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatteOptions {
    pub smoothing: Option<f64>,
    pub feather: Option<f64>,
    pub threshold: Option<f64>,
    pub softness: Option<f64>,
    pub model_path: Option<String>,
    pub max_input_width: Option<u32>,
    pub max_fps: Option<f64>,
    pub offline: bool,
}

impl Default for MatteOptions {
    fn default() -> Self {
        Self {
            smoothing: None,
            feather: None,
            threshold: None,
            softness: None,
            model_path: None,
            max_input_width: Some(512),
            max_fps: Some(30.0),
            offline: false,
        }
    }
}

/// A CPU frame accepted by the matte worker (RGBA8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatteInputFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8.
    pub rgba: Vec<u8>,
}

/// The matte worker seam.
pub trait MatteProcessor: Send {
    /// Processes one frame and returns a smoothed, feathered mask.
    fn process(&mut self, frame: &MatteInputFrame, time: f64) -> Result<Mask, MlError>;

    /// Releases the worker, model and GPU resources.
    fn dispose(&mut self);
}

/// A finished transcript.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub text: String,
    pub words: Vec<CaptionWord>,
    pub language: Option<String>,
    pub model: String,
    pub duration: f64,
}

/// Transcribe progress phases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TranscribePhase {
    /// Loading the model.
    Loading,
    /// Running inference.
    Transcribing,
}

/// Progress for the captions dialog.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptProgress {
    pub phase: TranscribePhase,
    pub progress: f64,
    pub message: Option<String>,
}

/// Transcribe options.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscribeOptions {
    pub model: Option<String>,
    pub language: Option<String>,
    pub device: Option<String>,
    pub allow_remote_models: bool,
    pub local_model_path: Option<String>,
}

impl Default for TranscribeOptions {
    fn default() -> Self {
        Self {
            model: None,
            language: None,
            device: Some("auto".to_owned()),
            allow_remote_models: true,
            local_model_path: None,
        }
    }
}

/// Voice-activity detection options.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VadOptions {
    pub frame_ms: Option<f64>,
    pub hop_ms: Option<f64>,
    pub absolute_floor: Option<f64>,
    pub threshold_factor: Option<f64>,
    pub hangover_ms: Option<f64>,
    pub min_speech_ms: Option<f64>,
    pub min_gap_ms: Option<f64>,
    pub padding_ms: Option<f64>,
    pub max_zcr: Option<f64>,
}

impl Default for VadOptions {
    fn default() -> Self {
        Self {
            frame_ms: Some(20.0),
            hop_ms: Some(10.0),
            absolute_floor: None,
            threshold_factor: None,
            hangover_ms: None,
            min_speech_ms: None,
            min_gap_ms: None,
            padding_ms: None,
            max_zcr: None,
        }
    }
}

/// A speech range in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechRange {
    /// Start in seconds.
    pub start: f64,
    /// End in seconds.
    pub end: f64,
}

/// Model availability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelStatus {
    /// Fully downloaded and verified.
    Ready,
    /// Partially downloaded.
    Partial,
    /// Not present.
    Missing,
}

/// ML errors.
#[derive(Debug, Error)]
pub enum MlError {
    /// The model file is missing or damaged.
    #[error("The {name} model is missing; download it again from Settings.")]
    ModelMissing {
        /// Model file name.
        name: String,
    },

    /// Inference failed.
    #[error("Transcription failed: {message}")]
    Inference {
        /// Underlying reason.
        message: String,
    },

    /// The webcam matte could not load or run.
    #[error("The webcam matte could not run: {message}")]
    Matte {
        /// Actionable reason for the user.
        message: String,
    },

    /// The request was cancelled.
    #[error("The ML operation was cancelled.")]
    Cancelled,

    /// The model name is not in the registry.
    #[error("Unknown model \"{name}\". Pick a model from Settings.")]
    UnknownModel {
        /// Requested id or file name.
        name: String,
    },

    /// A download endpoint failed.
    #[error("Could not download the {name} model: {message}")]
    Download {
        /// Model id.
        name: String,
        /// Underlying reason.
        message: String,
    },

    /// A model could not be stored on disk.
    #[error("Could not save the {name} model: {message}")]
    Storage {
        /// Model id.
        name: String,
        /// Underlying reason.
        message: String,
    },

    /// The downloaded bytes did not match the pinned checksum.
    #[error("The {name} model failed its checksum; download it again from Settings.")]
    Checksum {
        /// Model id.
        name: String,
    },
}

/// Numeric-tolerant JSON comparison for golden fixtures.
#[cfg(test)]
pub(crate) mod test_support {
    use serde_json::Value;

    const TOLERANCE: f64 = 1e-9;

    /// Asserts two JSON values are equal, comparing numbers as `f64` so `1` and
    /// `1.0` match the way they do in the TypeScript reference.
    pub(crate) fn assert_json_eq(actual: &Value, expected: &Value) {
        assert_close(actual, expected, "$");
    }

    pub(crate) fn assert_close(actual: &Value, expected: &Value, path: &str) {
        match (actual, expected) {
            (Value::Number(left), Value::Number(right)) => {
                let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) else {
                    panic!("non-f64 number at {path}");
                };
                assert!(
                    (left - right).abs() <= TOLERANCE,
                    "{path}: expected {right}, got {left}"
                );
            }
            (Value::Array(left), Value::Array(right)) => {
                assert_eq!(left.len(), right.len(), "{path}: array length");
                for (index, (left, right)) in left.iter().zip(right).enumerate() {
                    assert_close(left, right, &format!("{path}[{index}]"));
                }
            }
            (Value::Object(left), Value::Object(right)) => {
                for (key, value) in left {
                    let other = right
                        .get(key)
                        .unwrap_or_else(|| panic!("{path}.{key}: missing key"));
                    assert_close(value, other, &format!("{path}.{key}"));
                }
                for key in right.keys() {
                    assert!(left.contains_key(key), "{path}.{key}: unexpected key");
                }
            }
            _ => assert_eq!(actual, expected, "{path}: value mismatch"),
        }
    }
}
