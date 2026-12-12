//! Audio engine: planning, realtime playback and offline mixdown.
//!
//! The pure planning half ([`plan`]) computes clip placement, fades, crossfades and playback
//! windows. The realtime half ([`mixer`], [`clock`], [`device`], [`playback`]) feeds a cpal stream
//! from a lock-free ring buffer and never allocates or locks in the audio callback. Export renders
//! through [`mixdown`], which shares the planner so preview and file agree on levels.

#![forbid(unsafe_code)]

pub mod clock;
pub mod device;
pub mod mixdown;
pub mod mixer;
pub mod plan;
pub mod playback;

use ezdit_core::AssetId;
use ezdit_model::Project;
use thiserror::Error;

pub use crate::clock::{AudioClock, presentation_time, sync_transport, sync_transport_smooth};
pub use crate::device::{OutputDevice, OutputFormat, spawn_one_shot};
pub use crate::mixdown::{MIXDOWN_CHANNELS, MIXDOWN_SAMPLE_RATE, MixdownOptions, render_mixdown};
pub use crate::mixer::{MasterGain, Mixer, MixerCommand, MixerSegment};
pub use crate::playback::PlaybackEngine;
pub use crate::playback::{DecodeAhead, PlaybackOptions};
pub use ezdit_media::AudioBuffer;

/// The preview playback engine; the historical name kept for callers written before T2.3.
pub type AudioEngine = PlaybackEngine;

/// Audio engine errors.
#[derive(Debug, Error)]
pub enum AudioError {
    /// No output device is available.
    #[error("No audio output device is available; connect speakers or headphones.")]
    NoOutputDevice,

    /// The output stream could not start.
    #[error("Could not start audio playback: {message}")]
    Start {
        /// Underlying reason.
        message: String,
    },

    /// A decode failed.
    #[error("Could not decode audio: {message}")]
    Decode {
        /// Underlying reason.
        message: String,
    },
}

/// The audio ← media seam: decoded interleaved f32 for a clip range.
///
/// The returned buffer's first sample must sit exactly at `start`; the mixer maps timeline time
/// through that anchor and resamples from the buffer's own rate. Implementations may be called
/// from the playback worker thread.
pub trait AudioSource: Send + Sync {
    /// Decodes `[start, end)` source seconds.
    fn decode(&self, asset: &AssetId, start: f64, end: f64) -> Result<AudioBuffer, AudioError>;
}

/// One gain point on the automation curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvelopePoint {
    /// Seconds on the timeline.
    pub time: f64,
    /// Linear gain.
    pub gain: f64,
}

/// Evaluates a piecewise-linear gain envelope at a time.
#[must_use]
pub fn envelope_at(points: &[EnvelopePoint], time: f64) -> f64 {
    let Some(first) = points.first() else {
        return 1.0;
    };
    if time <= first.time {
        return first.gain;
    }
    let Some(last) = points.last() else {
        return 1.0;
    };
    if time >= last.time {
        return last.gain;
    }
    for pair in points.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        if time >= left.time && time <= right.time {
            let span = right.time - left.time;
            if span.abs() < f64::EPSILON {
                return right.gain;
            }
            let t = (time - left.time) / span;
            return left.gain + (right.gain - left.gain) * t;
        }
    }
    last.gain
}

/// One clip as the mixer sees it, with its resolved gain envelope.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct AudioSegment {
    pub asset_id: AssetId,
    pub timeline_start: f64,
    pub timeline_end: f64,
    pub source_start: f64,
    pub source_end: f64,
    /// Placement volume × track volume, before fades and crossfades.
    pub gain: f64,
    /// Piecewise-linear gain including fades and crossfades, in absolute timeline seconds.
    pub envelope: Vec<EnvelopePoint>,
}

/// The set of segments audible inside a playback window.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackWindow {
    pub start: f64,
    pub end: f64,
    pub segments: Vec<AudioSegment>,
    pub master_gain: f64,
}

/// Plans the audible segments for a timeline window.
///
/// Track volume, mute, solo and equal-power crossfades all come from [`plan`], so a window planned
/// here and the same window rendered by [`mixdown`] have identical levels.
#[must_use]
pub fn plan_window(project: &Project, start: f64, end: f64) -> PlaybackWindow {
    let span = (end - start).max(0.0);
    let plan = plan::plan_audio_window(project, start, span);
    let segments = plan
        .clips
        .iter()
        .map(|planned| AudioSegment {
            asset_id: planned.asset_id.clone(),
            timeline_start: planned.start,
            timeline_end: planned.end,
            source_start: planned.source_start,
            source_end: planned.source_end,
            gain: planned.gain,
            envelope: planned
                .envelope
                .iter()
                .map(|point| EnvelopePoint {
                    time: planned.start + point.time,
                    gain: point.gain,
                })
                .collect(),
        })
        .collect();
    PlaybackWindow {
        start,
        end,
        segments,
        master_gain: 1.0,
    }
}

/// Plans the whole timeline for offline export mixdown.
#[must_use]
pub fn plan_mixdown(project: &Project) -> PlaybackWindow {
    plan_window(project, 0.0, project.duration())
}

/// Returns the crossfade overlap between two adjacent clips, or `0`.
#[must_use]
pub fn crossfade_seconds(left: &ezdit_model::Clip, right: &ezdit_model::Clip) -> f64 {
    plan::audio_crossfade_seconds(left, right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::{ClipId, ProjectId, TrackId};
    use ezdit_model::{
        Clip, ClipEffects, ClipKeyframes, ClipKind, Extra, Track, TrackKind, Transform,
    };
    use serde_json::Value;

    fn clip(id: &str, start: f64, duration: f64) -> Clip {
        Clip {
            id: ClipId::from(id),
            name: id.to_owned(),
            kind: ClipKind::Audio,
            start,
            duration,
            source_in: 0.0,
            media_id: Some(AssetId::from(format!("asset-{id}"))),
            transform: Transform::default(),
            keyframes: ClipKeyframes {
                scale: None,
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
            effects: ClipEffects::default(),
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: Extra::new(),
        }
    }

    fn track(id: &str, clips: Vec<Clip>) -> Track {
        Track {
            id: TrackId::from(id),
            kind: TrackKind::Audio,
            name: id.to_owned(),
            muted: false,
            locked: false,
            clips,
            extra: Extra::new(),
        }
    }

    fn project(tracks: Vec<Track>) -> Project {
        let mut project = Project::blank(ProjectId::from("project"), "Project");
        project.tracks = tracks;
        project
    }

    #[test]
    fn plan_window_applies_track_volume() {
        let mut main = track("main", vec![clip("voice", 0.0, 2.0)]);
        main.extra
            .insert("volume".to_owned(), Value::from(0.25_f64));
        let window = plan_window(&project(vec![main]), 0.0, 2.0);
        assert_eq!(window.segments.len(), 1);
        let segment = &window.segments[0];
        assert!((segment.gain - 0.25).abs() < 1e-9);
        assert!((envelope_at(&segment.envelope, 1.0) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn plan_window_honours_solo() {
        let mut solo = track("solo", vec![clip("solo-clip", 0.0, 2.0)]);
        solo.extra.insert("solo".to_owned(), Value::Bool(true));
        let main = track("main", vec![clip("main-clip", 0.0, 2.0)]);
        let window = plan_window(&project(vec![main, solo]), 0.0, 2.0);
        assert_eq!(window.segments.len(), 1);
        assert_eq!(
            window.segments[0].asset_id,
            AssetId::from("asset-solo-clip")
        );
    }

    #[test]
    fn plan_window_carries_the_crossfade_curve() {
        let mut incoming = clip("incoming", 1.5, 2.0);
        incoming.crossfade = Some(0.5);
        let window = plan_window(
            &project(vec![track(
                "main",
                vec![clip("outgoing", 0.0, 2.0), incoming],
            )]),
            0.0,
            3.5,
        );
        assert_eq!(window.segments.len(), 2);
        let fade = &window.segments[1].envelope;
        // Equal-power crossfade: half-way through the 0.5 s overlap the incoming clip is at
        // sin(pi/4) ~= 0.707 of its level.
        let sampled = envelope_at(fade, 1.75);
        assert!(
            (sampled - std::f64::consts::FRAC_1_SQRT_2).abs() < 0.02,
            "{sampled}"
        );
    }

    #[test]
    fn envelope_interpolates_and_clamps() {
        let points = [
            EnvelopePoint {
                time: 0.0,
                gain: 0.0,
            },
            EnvelopePoint {
                time: 2.0,
                gain: 1.0,
            },
        ];
        assert_eq!(envelope_at(&points, -1.0), 0.0);
        assert_eq!(envelope_at(&points, 1.0), 0.5);
        assert_eq!(envelope_at(&points, 5.0), 1.0);
        assert_eq!(envelope_at(&[], 3.0), 1.0);
    }
}
