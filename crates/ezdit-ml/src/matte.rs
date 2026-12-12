//! ONNX portrait matting for the webcam matte.
//!
//! The registered model is MODNet (`Xenova/modnet`, Apache-2.0): a 512px
//! portrait matting model with dynamic `[batch, 3, height, width]` input
//! (multiples of 32, shortest edge 512), `-1..1` normalisation and a
//! single-channel alpha output in `[0, 1]`. Because the input shape is
//! dynamic, inference preserves the frame's aspect ratio (e.g. `512x288`
//! for 16:9) instead of squishing it into a square — both faster and
//! higher quality. Fixed-shape models supplied through `EZDIT_MATTE_MODEL`
//! (e.g. the legacy MediaPipe segmenter) keep working via the session's
//! native size. Inference runs on a worker thread, tries the platform GPU
//! execution provider first and falls back to CPU when the provider is
//! unavailable. Preview throttles to `max_fps`; export sets `offline = true`
//! and processes every requested sample.
//!
//! Nothing here is called from the compositor: the matte cache is prepared ahead of
//! time and handed to the renderer through [`ezdit_scene::MatteSource`].

use std::path::PathBuf;
use std::sync::OnceLock;

use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;

use crate::mask_smoother::{
    DEFAULT_MASK_SMOOTHING, MaskFrame, MaskSmoother, clamp01, person_alpha_from_masks,
};
use crate::{Mask, MatteInputFrame, MatteOptions, MatteProcessor, MatteSmoothingOptions, MlError};

/// Preferred inference device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatteDelegate {
    /// Try the platform GPU provider, then fall back to CPU.
    #[default]
    Auto,
    /// Force the platform GPU provider.
    Gpu,
    /// Force CPU inference.
    Cpu,
}

/// How pixel values are normalised before inference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatteNormalization {
    /// `value / 255`, the layout the legacy converted MediaPipe model expects.
    ZeroOne,
    /// `value / 127.5 - 1`, MODNet's symmetric input range (mean/std `0.5`).
    #[default]
    MinusOneToOne,
}

/// Resolved matte processor settings.
#[derive(Clone, Debug, PartialEq)]
pub struct MatteConfig {
    /// ONNX model file.
    pub model_path: PathBuf,
    /// Longest side of the inference input in pixels. Fixed-shape models
    /// use their native square size; dynamic models (MODNet) preserve the
    /// frame's aspect ratio with this as the longest side.
    pub input_size: u32,
    /// Temporal and edge smoothing.
    pub smoothing: MatteSmoothingOptions,
    /// Preview sample rate cap.
    pub max_fps: f64,
    /// Process every sample instead of throttling (export).
    pub offline: bool,
    /// Preferred inference device.
    pub delegate: MatteDelegate,
    /// Input normalisation.
    pub normalization: MatteNormalization,
}

impl Default for MatteConfig {
    fn default() -> Self {
        Self {
            model_path: PathBuf::new(),
            input_size: 512,
            smoothing: DEFAULT_MASK_SMOOTHING,
            max_fps: 30.0,
            offline: false,
            delegate: MatteDelegate::Auto,
            normalization: MatteNormalization::MinusOneToOne,
        }
    }
}

impl MatteConfig {
    /// Resolves user-facing [`MatteOptions`] into a processor config.
    ///
    /// # Errors
    ///
    /// Returns [`MlError::ModelMissing`] when no model path is configured.
    pub fn from_options(options: &MatteOptions) -> Result<Self, MlError> {
        let Some(path) = options
            .model_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            return Err(MlError::ModelMissing {
                name: "webcam matte".to_owned(),
            });
        };
        let defaults = DEFAULT_MASK_SMOOTHING;
        let smoothing = MatteSmoothingOptions {
            smoothing: options.smoothing.unwrap_or(defaults.smoothing),
            feather: options.feather.unwrap_or(defaults.feather),
            threshold: options.threshold.unwrap_or(defaults.threshold),
            softness: options.softness.unwrap_or(defaults.softness),
        };
        Ok(Self {
            model_path: PathBuf::from(path),
            input_size: options.max_input_width.unwrap_or(512).clamp(64, 1024),
            smoothing,
            max_fps: options.max_fps.unwrap_or(30.0).clamp(1.0, 60.0),
            offline: options.offline,
            ..Self::default()
        })
    }
}

/// ONNX Runtime environment shared by every matte processor.
fn environment() -> Result<&'static Environment, MlError> {
    static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();
    if let Some(environment) = ENVIRONMENT.get() {
        return Ok(environment);
    }
    let environment = ort::init().build().map_err(|error| MlError::Matte {
        message: format!("Could not start the matte runtime: {error}"),
    })?;
    if ENVIRONMENT.set(environment).is_err() {
        // Another thread won the race; its environment is equivalent.
        return ENVIRONMENT.get().ok_or_else(|| MlError::Matte {
            message: "Could not initialise the matte runtime.".to_owned(),
        });
    }
    ENVIRONMENT.get().ok_or_else(|| MlError::Matte {
        message: "Could not initialise the matte runtime.".to_owned(),
    })
}

fn gpu_providers() -> Vec<ort::ep::ExecutionProviderDispatch> {
    #[cfg(target_os = "windows")]
    {
        vec![ort::ep::DirectML::default().build()]
    }
    #[cfg(target_os = "macos")]
    {
        vec![ort::ep::CoreML::default().build()]
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    {
        vec![ort::ep::CUDA::default().build()]
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        all(unix, not(target_os = "macos"), not(target_os = "android"))
    )))]
    {
        Vec::new()
    }
}

fn build_session(
    environment: &Environment,
    config: &MatteConfig,
    gpu: bool,
) -> Result<Session, ort::Error> {
    let mut builder =
        Session::builder(environment)?.with_optimization_level(GraphOptimizationLevel::Level3)?;
    if gpu {
        let providers = gpu_providers();
        if !providers.is_empty() {
            builder = builder.with_execution_providers(providers)?;
        }
    }
    builder.commit_from_file(&config.model_path)
}

fn load_session(config: &MatteConfig) -> Result<Session, MlError> {
    let environment = environment()?;
    let wants_gpu = matches!(config.delegate, MatteDelegate::Auto | MatteDelegate::Gpu);
    if wants_gpu {
        match build_session(environment, config, true) {
            Ok(session) => return Ok(session),
            Err(error) if config.delegate == MatteDelegate::Gpu => {
                return Err(MlError::Matte {
                    message: format!(
                        "The GPU webcam matte could not start ({error}); set the matte delegate to CPU."
                    ),
                });
            }
            Err(error) => {
                tracing::warn!(
                    model = %config.model_path.display(),
                    %error,
                    "webcam matte GPU provider unavailable; using CPU"
                );
            }
        }
    }
    build_session(environment, config, false).map_err(|error| MlError::Matte {
        message: format!(
            "Could not load the webcam matte model at {}: {error}",
            config.model_path.display()
        ),
    })
}

/// Aspect-preserving inference dimensions for a dynamic-input model
/// (MODNet): the longest side becomes `max_side` and each dimension is
/// rounded to a multiple of 32 (MODNet's `size_divisibility`), so a
/// `1920x1080` frame feeds `512x288` instead of a squished `512x512`.
/// Empty dimensions collapse to a `32x32` floor.
#[must_use]
pub fn aspect_preserving_input_size(width: u32, height: u32, max_side: u32) -> (u32, u32) {
    fn rounded(value: f32, max_side: u32) -> u32 {
        let cap = ((max_side as f32 / 32.0).floor() * 32.0).max(32.0);
        ((value / 32.0).round() * 32.0).clamp(32.0, cap) as u32
    }
    if width == 0 || height == 0 || max_side == 0 {
        return (32, 32);
    }
    let scale = max_side as f32 / width.max(height) as f32;
    (
        rounded(width as f32 * scale, max_side),
        rounded(height as f32 * scale, max_side),
    )
}

/// Bilinear RGBA8 to planar RGB float input, normalised for the model.
#[cfg(test)]
fn prepare_input(
    frame: &MatteInputFrame,
    size: u32,
    normalization: MatteNormalization,
) -> Result<Vec<f32>, MlError> {
    prepare_input_sized(frame, size.max(1), size.max(1), normalization)
}

/// [`prepare_input`] at an explicit `(width, height)` for dynamic models.
fn prepare_input_sized(
    frame: &MatteInputFrame,
    width: u32,
    height: u32,
    normalization: MatteNormalization,
) -> Result<Vec<f32>, MlError> {
    if frame.width == 0 || frame.height == 0 {
        return Err(MlError::Matte {
            message: "The webcam frame is empty; check the camera source.".to_owned(),
        });
    }
    let expected = frame.width as usize * frame.height as usize * 4;
    if frame.rgba.len() < expected {
        return Err(MlError::Matte {
            message: "The webcam frame is truncated; check the camera source.".to_owned(),
        });
    }

    let width = width.max(1) as usize;
    let height = height.max(1) as usize;
    let plane = width * height;
    let mut input = vec![0.0_f32; plane * 3];
    let scale_x = frame.width as f32 / width as f32;
    let scale_y = frame.height as f32 / height as f32;

    for y in 0..height {
        let source_y = ((y as f32 + 0.5) * scale_y - 0.5).clamp(0.0, frame.height as f32 - 1.0);
        let y0 = source_y.floor() as usize;
        let y1 = (y0 + 1).min(frame.height as usize - 1);
        let fy = source_y - y0 as f32;
        for x in 0..width {
            let source_x = ((x as f32 + 0.5) * scale_x - 0.5).clamp(0.0, frame.width as f32 - 1.0);
            let x0 = source_x.floor() as usize;
            let x1 = (x0 + 1).min(frame.width as usize - 1);
            let fx = source_x - x0 as f32;
            let mut rgb = [0.0_f32; 3];
            for (channel, slot) in rgb.iter_mut().enumerate() {
                let p00 = sample(frame, x0, y0, channel);
                let p10 = sample(frame, x1, y0, channel);
                let p01 = sample(frame, x0, y1, channel);
                let p11 = sample(frame, x1, y1, channel);
                let top = p00 + (p10 - p00) * fx;
                let bottom = p01 + (p11 - p01) * fx;
                *slot = top + (bottom - top) * fy;
            }
            let offset = y * width + x;
            for (channel, value) in rgb.into_iter().enumerate() {
                input[channel * plane + offset] = match normalization {
                    MatteNormalization::ZeroOne => value,
                    MatteNormalization::MinusOneToOne => value * 2.0 - 1.0,
                };
            }
        }
    }
    Ok(input)
}

fn sample(frame: &MatteInputFrame, x: usize, y: usize, channel: usize) -> f32 {
    let index = (y * frame.width as usize + x) * 4 + channel;
    f32::from(frame.rgba.get(index).copied().unwrap_or(0)) / 255.0
}

/// Converts a model output tensor into person alpha.
///
/// Accepts NCHW and NHWC multiclass masks (background at channel 0) and single-channel
/// person masks. Returns an empty mask when the shape is not understood.
#[must_use]
pub fn mask_from_output(shape: &[i64], data: &[f32]) -> MaskFrame {
    let dims: Vec<usize> = shape
        .iter()
        .map(|dim| usize::try_from(*dim).unwrap_or(0))
        .collect();
    let (channels, width, height, nhwc) = match dims.as_slice() {
        // NHWC is distinguishable when the last axis is a small class count and the
        // first spatial axis is large; every other 4-D mask is NCHW.
        [_, height, width, channels] if *channels <= 8 && *height > 8 => {
            (*channels, *width, *height, true)
        }
        [_, channels, height, width] => (*channels, *width, *height, false),
        [channels, height, width] => (*channels, *width, *height, false),
        [height, width] => (1, *width, *height, false),
        _ => (0, 0, 0, false),
    };
    if channels == 0 || width == 0 || height == 0 {
        return MaskFrame::empty();
    }
    let Some(plane) = width.checked_mul(height) else {
        return MaskFrame::empty();
    };
    let Some(expected) = plane.checked_mul(channels) else {
        return MaskFrame::empty();
    };
    if data.len() < expected {
        return MaskFrame::empty();
    }

    let alpha = if channels == 1 {
        data[..plane]
            .iter()
            .map(|value| clamp01(f64::from(*value)) as f32)
            .collect()
    } else {
        let background: Vec<f32> = if nhwc {
            (0..plane).map(|index| data[index * channels]).collect()
        } else {
            data[..plane].to_vec()
        };
        person_alpha_from_masks(&[background], 0)
    };
    MaskFrame::new(width as u32, height as u32, alpha)
}

/// Lazily loaded ONNX matte processor implementing [`MatteProcessor`].
pub struct OnnxMatteProcessor {
    session: Option<Session>,
    config: MatteConfig,
    smoother: MaskSmoother,
    last_mask: Option<Mask>,
    last_processed_ms: f64,
    /// Native fixed `(width, height)` input, when the model declares one.
    fixed_input: Option<(u32, u32)>,
    /// `true` when the model accepts dynamic H/W (MODNet): the frame's
    /// aspect ratio is preserved instead of squishing into a square.
    dynamic_input: bool,
}

/// The fixed square input size declared by a session's first input, when it
/// has one. Hosted selfie segmenters are fixed-size (256×256) while callers
/// configure a nominal size (512), so feeding the configured size fails every
/// inference with a shape error; adopting the model's own size is the fix.
#[must_use]
pub fn session_input_size(shape: &[i64]) -> Option<u32> {
    // NCHW: [batch, 3, H, W]. Dynamic batch (-1) is fine; H/W must be fixed
    // and square, which is every fixed-shape segmenter we support.
    match shape {
        [_, 3, height, width] if *height > 0 && *width > 0 && height == width => {
            u32::try_from(*width).ok()
        }
        _ => None,
    }
}

/// The fixed `(width, height)` input declared by a session's first input,
/// when both spatial axes are concrete (square or not).
#[must_use]
pub fn session_fixed_input_dims(shape: &[i64]) -> Option<(u32, u32)> {
    match shape {
        [_, 3, height, width] if *height > 0 && *width > 0 => {
            Some((u32::try_from(*width).ok()?, u32::try_from(*height).ok()?))
        }
        _ => None,
    }
}

/// `true` when the first input declares dynamic spatial axes
/// (`[batch, 3, height, width]` with a symbolic H or W), as MODNet does.
#[must_use]
pub fn session_is_dynamic(shape: &[i64]) -> bool {
    matches!(shape, [_, 3, height, width] if *height <= 0 || *width <= 0)
}

impl OnnxMatteProcessor {
    /// Loads the model and prepares the smoothing state.
    ///
    /// # Errors
    ///
    /// Returns an actionable [`MlError`] when the model is missing or the runtime cannot start.
    pub fn new(mut config: MatteConfig) -> Result<Self, MlError> {
        let session = load_session(&config)?;
        let shape = session
            .inputs()
            .first()
            .and_then(|input| input.dtype().tensor_shape());
        let fixed_input = shape.and_then(|shape| session_fixed_input_dims(shape));
        let dynamic_input = shape.is_some_and(|shape| session_is_dynamic(shape));
        if let Some((native_w, native_h)) = fixed_input {
            if native_w == native_h && native_w != config.input_size {
                tracing::info!(
                    model = %config.model_path.display(),
                    requested = config.input_size,
                    native = native_w,
                    "webcam matte model has a fixed input size; adopting it"
                );
                config.input_size = native_w;
            }
            if !dynamic_input && config.normalization == MatteNormalization::MinusOneToOne {
                config.normalization = MatteNormalization::ZeroOne;
            }
        }
        if dynamic_input {
            tracing::info!(
                model = %config.model_path.display(),
                max_side = config.input_size,
                "webcam matte model has dynamic input dims; preserving aspect ratio"
            );
        }
        Ok(Self {
            session: Some(session),
            smoother: MaskSmoother::new(config.smoothing),
            config,
            last_mask: None,
            last_processed_ms: f64::NEG_INFINITY,
            fixed_input,
            dynamic_input,
        })
    }

    /// Creates a processor from user-facing options.
    ///
    /// # Errors
    ///
    /// Returns [`MlError::ModelMissing`] when `options.model_path` is empty.
    pub fn from_options(options: &MatteOptions) -> Result<Self, MlError> {
        Self::new(MatteConfig::from_options(options)?)
    }

    /// The resolved configuration.
    #[must_use]
    pub fn config(&self) -> &MatteConfig {
        &self.config
    }

    /// Drops temporal state, e.g. after a seek or a camera change.
    pub fn reset(&mut self) {
        self.smoother.reset();
        self.last_mask = None;
        self.last_processed_ms = f64::NEG_INFINITY;
    }

    fn min_interval_ms(&self) -> f64 {
        if self.config.offline {
            0.0
        } else {
            1000.0 / self.config.max_fps.max(1.0)
        }
    }

    fn infer(&mut self, frame: &MatteInputFrame) -> Result<MaskFrame, MlError> {
        let Some(session) = self.session.as_mut() else {
            return Err(MlError::Matte {
                message: "The webcam matte was disposed; create a new processor.".to_owned(),
            });
        };
        let (input_width, input_height) = if let Some(dims) = self.fixed_input {
            dims
        } else if self.dynamic_input {
            aspect_preserving_input_size(frame.width, frame.height, self.config.input_size.max(1))
        } else {
            let size = self.config.input_size.max(1);
            (size, size)
        };
        let input =
            prepare_input_sized(frame, input_width, input_height, self.config.normalization)?;
        let tensor = Tensor::from_array((
            [1_usize, 3, input_height as usize, input_width as usize],
            input.into_boxed_slice(),
        ))
        .map_err(|error| MlError::Matte {
            message: format!("Could not prepare the matte input: {error}"),
        })?;
        let outputs = session
            .run(ort::inputs![tensor])
            .map_err(|error| MlError::Matte {
                message: format!("Webcam matte inference failed: {error}"),
            })?;
        let Some((_, output)) = outputs.iter().next() else {
            return Err(MlError::Matte {
                message: "The webcam matte model returned no mask.".to_owned(),
            });
        };
        let (shape, data) = output
            .try_extract_tensor::<f32>()
            .map_err(|error| MlError::Matte {
                message: format!("The webcam matte model returned an unreadable mask: {error}"),
            })?;
        Ok(mask_from_output(shape, data))
    }
}

impl MatteProcessor for OnnxMatteProcessor {
    fn process(&mut self, frame: &MatteInputFrame, time: f64) -> Result<Mask, MlError> {
        let time_ms = if time.is_finite() {
            (time * 1000.0).round()
        } else {
            0.0
        };
        if !self.config.offline
            && let Some(last) = &self.last_mask
            && time_ms >= self.last_processed_ms
            && time_ms - self.last_processed_ms < self.min_interval_ms()
        {
            return Ok(last.clone());
        }
        self.last_processed_ms = time_ms;

        let raw = self.infer(frame)?;
        let smoothed = self.smoother.apply(&raw);
        let mask = Mask {
            width: smoothed.width,
            height: smoothed.height,
            alpha: smoothed.alpha,
            timestamp: if time.is_finite() { time } else { 0.0 },
        };
        self.last_mask = Some(mask.clone());
        Ok(mask)
    }

    fn dispose(&mut self) {
        self.session = None;
        self.last_mask = None;
        self.smoother.reset();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn config_resolves_defaults_and_clamps_input() {
        let options = MatteOptions {
            model_path: Some("matte.onnx".to_owned()),
            max_input_width: Some(4096),
            max_fps: Some(120.0),
            ..MatteOptions::default()
        };
        let config = MatteConfig::from_options(&options).unwrap();
        assert_eq!(config.input_size, 1024);
        assert_eq!(config.max_fps, 60.0);
        assert_eq!(config.smoothing, DEFAULT_MASK_SMOOTHING);
        // MODNet's registered default is the symmetric `-1..1` range.
        assert_eq!(config.normalization, MatteNormalization::MinusOneToOne);
        assert_eq!(
            MatteConfig::default().normalization,
            MatteNormalization::MinusOneToOne
        );
    }

    #[test]
    fn aspect_preserving_size_matches_modnet_dynamic_dims() {
        // 16:9 and portrait mirrors: longest side 512, other side a multiple of 32.
        assert_eq!(aspect_preserving_input_size(1920, 1080, 512), (512, 288));
        assert_eq!(aspect_preserving_input_size(1080, 1920, 512), (288, 512));
        assert_eq!(aspect_preserving_input_size(640, 480, 512), (512, 384));
        assert_eq!(aspect_preserving_input_size(512, 512, 512), (512, 512));
        // Odd aspects round to the nearest multiple of 32, floored at 32.
        assert_eq!(aspect_preserving_input_size(1234, 777, 512), (512, 320));
        assert_eq!(aspect_preserving_input_size(0, 1080, 512), (32, 32));
    }

    #[test]
    fn session_shapes_distinguish_fixed_and_dynamic_inputs() {
        assert_eq!(
            session_fixed_input_dims(&[1, 3, 256, 256]),
            Some((256, 256))
        );
        assert_eq!(
            session_fixed_input_dims(&[1, 3, 288, 512]),
            Some((512, 288))
        );
        assert_eq!(session_fixed_input_dims(&[-1, 3, -1, -1]), None);
        // MODNet declares symbolic batch/height/width.
        assert!(session_is_dynamic(&[-1, 3, -1, -1]));
        assert!(session_is_dynamic(&[1, 3, -1, 512]));
        assert!(!session_is_dynamic(&[1, 3, 512, 512]));
        assert!(!session_is_dynamic(&[1, 256, 256, 3]));
    }

    #[test]
    fn session_input_size_reads_fixed_nchw_shapes() {
        assert_eq!(session_input_size(&[1, 3, 256, 256]), Some(256));
        assert_eq!(session_input_size(&[-1, 3, 512, 512]), Some(512));
        assert_eq!(session_input_size(&[1, 3, -1, -1]), None);
        assert_eq!(session_input_size(&[1, 3, 256, 128]), None);
        assert_eq!(session_input_size(&[1, 256, 256, 3]), None);
        assert_eq!(session_input_size(&[]), None);
    }

    #[test]
    fn config_requires_a_model_path() {
        let options = MatteOptions::default();
        assert!(matches!(
            MatteConfig::from_options(&options),
            Err(MlError::ModelMissing { .. })
        ));
    }

    #[test]
    fn mask_from_nchw_multiclass_inverts_background() {
        // 2 classes, 2x2: background then person.
        let data = [0.9, 0.2, 0.7, 0.0, 0.1, 0.8, 0.3, 1.0];
        let mask = mask_from_output(&[1, 2, 2, 2], &data);
        assert_eq!((mask.width, mask.height), (2, 2));
        assert!((mask.alpha[0] - 0.1).abs() < 1e-6);
        assert!((mask.alpha[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn mask_from_nhwc_multiclass_matches_nchw() {
        let height = 10;
        let width = 10;
        let channels = 3;
        let mut nchw = vec![0.0_f32; channels * height * width];
        let mut nhwc = vec![0.0_f32; height * width * channels];
        for class in 0..channels {
            for y in 0..height {
                for x in 0..width {
                    let value = (class * 7 + y * 3 + x) as f32 / 100.0;
                    nchw[class * height * width + y * width + x] = value;
                    nhwc[(y * width + x) * channels + class] = value;
                }
            }
        }
        let a = mask_from_output(&[1, channels as i64, height as i64, width as i64], &nchw);
        let b = mask_from_output(&[1, height as i64, width as i64, channels as i64], &nhwc);
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        assert_eq!(a.alpha, b.alpha);
    }

    #[test]
    fn mask_from_single_channel_keeps_confidence() {
        let mask = mask_from_output(&[1, 2, 2], &[-1.0, 0.25, 0.5, 1.5]);
        assert_eq!(mask.alpha, vec![0.0, 0.25, 0.5, 1.0]);
    }

    #[test]
    fn mask_from_unexpected_shape_is_empty() {
        assert!(mask_from_output(&[], &[]).alpha.is_empty());
        assert!(mask_from_output(&[1, 2, 2, 2], &[0.0]).alpha.is_empty());
    }

    #[test]
    fn input_preparation_is_planar_and_normalised() {
        let frame = MatteInputFrame {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        };
        let input = prepare_input(&frame, 2, MatteNormalization::ZeroOne).unwrap();
        assert_eq!(input.len(), 2 * 2 * 3);
        assert!((input[0] - 1.0).abs() < 1e-6);
        assert!((input[1] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn truncated_frame_is_rejected() {
        let frame = MatteInputFrame {
            width: 2,
            height: 2,
            rgba: vec![0; 4],
        };
        assert!(prepare_input(&frame, 2, MatteNormalization::ZeroOne).is_err());
    }

    #[test]
    fn input_preparation_supports_rectangular_dynamic_dims() {
        let frame = MatteInputFrame {
            width: 4,
            height: 2,
            rgba: vec![255; 4 * 2 * 4],
        };
        let input =
            prepare_input_sized(&frame, 512, 288, MatteNormalization::MinusOneToOne).unwrap();
        assert_eq!(input.len(), 512 * 288 * 3);
        // White (`255`) maps to `1.0` under `value * 2 - 1` in every plane.
        assert!(input.iter().all(|value| (value - 1.0).abs() < 1e-6));
    }

    #[test]
    #[ignore = "needs a converted ONNX model in EZDIT_MATTE_MODEL"]
    fn matte_onnx_smoke() {
        let Ok(path) = std::env::var("EZDIT_MATTE_MODEL") else {
            return;
        };
        let config = MatteConfig {
            model_path: PathBuf::from(path),
            input_size: 512,
            offline: true,
            ..MatteConfig::default()
        };
        let mut processor = OnnxMatteProcessor::new(config).unwrap();
        let frame = MatteInputFrame {
            width: 64,
            height: 64,
            rgba: vec![128; 64 * 64 * 4],
        };
        let mask = processor.process(&frame, 0.0).unwrap();
        assert!(mask.width > 0);
        assert_eq!(mask.alpha.len(), mask.width as usize * mask.height as usize);
        processor.dispose();
    }
}
