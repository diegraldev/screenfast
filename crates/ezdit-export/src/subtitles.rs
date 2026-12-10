//! Pure SRT / WebVTT sidecar generation from project captions.
//!
//! Caption times are timeline seconds (see `ezdit_model::Caption`). Exporting projects
//! them into the output timeline by subtracting the export range start and clamping to
//! the exported range, so a sidecar always lines up with the rendered video—even a
//! trimmed range export (the output↔timeline speed map is identity inside the range,
//! because captions live on the timeline, not in source-media time).

use std::path::{Path, PathBuf};

use ezdit_model::Caption;

use crate::ExportError;

/// One timed subtitle cue in output-timeline seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleCue {
    /// Cue start in output seconds.
    pub start: f64,
    /// Cue end in output seconds.
    pub end: f64,
    /// Cue text (trimmed; internal newlines preserved).
    pub text: String,
}

/// Projects project captions into the export range `[range_start, range_end]`.
///
/// Cues outside the range are dropped, partial overlaps are clamped to the range,
/// empty/whitespace/non-finite cues are dropped, and the result is sorted by start
/// (then end). Output times are relative to `range_start`.
#[must_use]
pub fn project_captions(
    captions: &[Caption],
    range_start: f64,
    range_end: f64,
) -> Vec<SubtitleCue> {
    let start = if range_start.is_finite() {
        range_start.max(0.0)
    } else {
        0.0
    };
    let end = if range_end.is_finite() {
        range_end.max(start)
    } else {
        start
    };
    let duration = end - start;
    let mut cues = Vec::new();
    for caption in captions {
        if !caption.start.is_finite() || !caption.end.is_finite() {
            continue;
        }
        let text = caption.text.trim();
        if text.is_empty() {
            continue;
        }
        let cue_start = (caption.start - start).clamp(0.0, duration);
        let cue_end = (caption.end - start).clamp(0.0, duration);
        if cue_end <= cue_start {
            continue;
        }
        cues.push(SubtitleCue {
            start: cue_start,
            end: cue_end,
            text: text.to_owned(),
        });
    }
    cues.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.end
                    .partial_cmp(&b.end)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    cues
}

fn timestamp_parts(seconds: f64) -> (u64, u64, u64, u64) {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let total_ms = if seconds.is_finite() && seconds > 0.0 {
        (seconds * 1000.0).round() as u64
    } else {
        0
    };
    let millis = total_ms % 1000;
    let total_seconds = total_ms / 1000;
    let secs = total_seconds % 60;
    let total_minutes = total_seconds / 60;
    let mins = total_minutes % 60;
    (total_minutes / 60, mins, secs, millis)
}

/// Formats a time as an SRT timestamp (`HH:MM:SS,mmm`).
#[must_use]
pub fn format_srt_timestamp(seconds: f64) -> String {
    let (h, m, s, ms) = timestamp_parts(seconds);
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// Formats a time as a WebVTT timestamp (`HH:MM:SS.mmm`).
#[must_use]
pub fn format_vtt_timestamp(seconds: f64) -> String {
    let (h, m, s, ms) = timestamp_parts(seconds);
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

/// Renders cues in SubRip (`.srt`) format. Empty input yields an empty string.
#[must_use]
pub fn to_srt(cues: &[SubtitleCue]) -> String {
    let mut out = String::new();
    for (index, cue) in cues.iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            index + 1,
            format_srt_timestamp(cue.start),
            format_srt_timestamp(cue.end),
            cue.text
        ));
    }
    out
}

/// Renders cues in WebVTT (`.vtt`) format. Empty input yields just the header.
#[must_use]
pub fn to_vtt(cues: &[SubtitleCue]) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_timestamp(cue.start),
            format_vtt_timestamp(cue.end),
            cue.text
        ));
    }
    out
}

/// The `.srt` sidecar path sitting next to `video_path`.
#[must_use]
pub fn srt_sidecar_path(video_path: &Path) -> PathBuf {
    video_path.with_extension("srt")
}

/// Writes `<video_stem>.srt` next to `video_path` from the projected captions.
///
/// Returns `Ok(None)` (and writes nothing) when no caption survives projection.
pub fn write_srt_sidecar(
    captions: &[Caption],
    range_start: f64,
    range_end: f64,
    video_path: &Path,
) -> Result<Option<PathBuf>, ExportError> {
    let cues = project_captions(captions, range_start, range_end);
    if cues.is_empty() {
        return Ok(None);
    }
    let path = srt_sidecar_path(video_path);
    std::fs::write(&path, to_srt(&cues)).map_err(|error| ExportError::Write {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use ezdit_core::CaptionId;
    use ezdit_model::Extra;

    use super::*;

    fn caption(start: f64, end: f64, text: &str) -> Caption {
        Caption {
            id: CaptionId::from(format!("c-{start}-{end}-{text}")),
            start,
            end,
            text: text.to_owned(),
            words: Vec::new(),
            style: None,
            extra: Extra::new(),
        }
    }

    #[test]
    fn srt_timestamps_use_comma_millis_and_round() {
        assert_eq!(format_srt_timestamp(0.0), "00:00:00,000");
        assert_eq!(format_srt_timestamp(1.5), "00:00:01,500");
        assert_eq!(format_srt_timestamp(3661.234), "01:01:01,234");
        assert_eq!(format_srt_timestamp(61.9996), "00:01:02,000");
        assert_eq!(format_srt_timestamp(-3.0), "00:00:00,000");
    }

    #[test]
    fn vtt_timestamps_use_dot_millis() {
        assert_eq!(format_vtt_timestamp(0.0), "00:00:00.000");
        assert_eq!(format_vtt_timestamp(2.05), "00:00:02.050");
    }

    #[test]
    fn srt_output_is_numbered_and_ordered() {
        let captions = vec![
            caption(2.0, 3.5, "Second cue"),
            caption(0.5, 1.5, "First cue"),
        ];
        let cues = project_captions(&captions, 0.0, 10.0);
        assert_eq!(
            to_srt(&cues),
            "1\n00:00:00,500 --> 00:00:01,500\nFirst cue\n\n\
             2\n00:00:02,000 --> 00:00:03,500\nSecond cue\n\n"
        );
    }

    #[test]
    fn vtt_output_has_header_and_dot_timestamps() {
        let cues = project_captions(&[caption(0.25, 1.0, "Hello")], 0.0, 5.0);
        assert_eq!(
            to_vtt(&cues),
            "WEBVTT\n\n00:00:00.250 --> 00:00:01.000\nHello\n\n"
        );
    }

    #[test]
    fn range_projection_offsets_and_clamps() {
        let captions = vec![
            caption(0.0, 12.0, "Spans the trimmed range"),
            caption(20.0, 21.0, "Outside"),
            caption(10.0, 11.0, "Inside"),
        ];
        let cues = project_captions(&captions, 10.0, 13.0);
        assert_eq!(cues.len(), 2);
        // Same clamped start; the shorter cue sorts first.
        assert_eq!((cues[0].start, cues[0].end), (0.0, 1.0));
        assert_eq!(cues[0].text, "Inside");
        assert_eq!((cues[1].start, cues[1].end), (0.0, 2.0));
        assert_eq!(cues[1].text, "Spans the trimmed range");
    }

    #[test]
    fn empty_and_invalid_captions_are_dropped() {
        let captions = vec![
            caption(0.0, 1.0, "   "),
            caption(2.0, 2.0, "Zero length"),
            caption(3.0, 2.0, "Backwards"),
            caption(f64::NAN, 4.0, "NaN"),
        ];
        let cues = project_captions(&captions, 0.0, 10.0);
        assert!(cues.is_empty());
        assert_eq!(to_srt(&cues), "");
        assert_eq!(to_vtt(&cues), "WEBVTT\n\n");
    }

    #[test]
    fn sidecar_path_replaces_the_video_extension() {
        assert_eq!(
            srt_sidecar_path(Path::new("/tmp/demo.mp4")),
            PathBuf::from("/tmp/demo.srt")
        );
        assert_eq!(
            srt_sidecar_path(Path::new("/tmp/demo.webm")),
            PathBuf::from("/tmp/demo.srt")
        );
    }
}
