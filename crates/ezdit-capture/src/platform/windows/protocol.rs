//! Pure helpers shared by the Windows capture backend.
//!
//! Surface ids, pixel conversion and PCM decoding contain no Win32 calls, so they are compiled on
//! every platform and unit-tested on the host. The FFI modules next to this file only do the
//! plumbing.

use crate::{CaptureError, CaptureSurface};

/// What a picker entry points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureTarget {
    /// A monitor, indexed in the order Windows reports it.
    Display(u32),
    /// A top-level window handle.
    Window(u64),
}

/// Parses the id produced by the surface picker.
///
/// Accepted forms are `display:<index>` (also `monitor:<index>`), `window:<hex handle>` and a bare
/// integer for a monitor. `None` picks the primary display.
pub(crate) fn parse_surface_id(id: Option<&str>) -> Result<CaptureTarget, CaptureError> {
    let Some(raw) = id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(CaptureTarget::Display(0));
    };
    if let Some(rest) = raw
        .strip_prefix("display:")
        .or_else(|| raw.strip_prefix("monitor:"))
    {
        let index = rest.parse::<u32>().map_err(|_| gone(raw))?;
        return Ok(CaptureTarget::Display(index));
    }
    if let Some(rest) = raw.strip_prefix("window:") {
        let handle = u64::from_str_radix(rest, 16)
            .or_else(|_| rest.parse::<u64>())
            .map_err(|_| gone(raw))?;
        if handle == 0 {
            return Err(gone(raw));
        }
        return Ok(CaptureTarget::Window(handle));
    }
    if let Ok(index) = raw.parse::<u32>() {
        return Ok(CaptureTarget::Display(index));
    }
    Err(gone(raw))
}

/// Whether the id asks the OS picker to decide instead of naming a surface.
///
/// True for `None`/empty, the Windows backend's own `"picker"` id, and the
/// shared `"portal:any"` automatic id. An explicit `display:<index>` or
/// `window:<hex>` id never opens the dialog.
pub(crate) fn wants_system_picker(id: Option<&str>) -> bool {
    match id.map(str::trim).filter(|value| !value.is_empty()) {
        None => true,
        Some("picker") | Some("portal:any") => true,
        Some(_) => false,
    }
}

/// The surface kind implied by an id.
pub(crate) fn surface_kind(id: Option<&str>) -> CaptureSurface {
    if wants_system_picker(id) {
        // The picker surface is reported as a monitor (like the Linux
        // automatic source); the dialog itself decides monitor vs window.
        return CaptureSurface::Monitor;
    }
    match parse_surface_id(id) {
        Ok(CaptureTarget::Display(_)) => CaptureSurface::Monitor,
        Ok(CaptureTarget::Window(_)) => CaptureSurface::Window,
        Err(_) => CaptureSurface::Unknown,
    }
}

fn gone(id: &str) -> CaptureError {
    tracing::warn!(surface = id, "unrecognised capture surface id");
    CaptureError::SurfaceGone
}

/// Turns a tightly packed BGRA buffer into the RGBA the renderer and encoders expect.
pub(crate) fn bgra_to_rgba(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

/// Sample encodings WASAPI shared-mode endpoints use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampleEncoding {
    /// Unsigned 8-bit.
    U8,
    /// Signed 16-bit little-endian.
    I16,
    /// Signed 24-bit little-endian packed in three bytes.
    I24,
    /// Signed 32-bit little-endian.
    I32,
    /// 32-bit float.
    F32,
}

/// One endpoint's mix format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PcmFormat {
    /// Samples per second.
    pub rate: u32,
    /// Interleaved channel count.
    pub channels: u16,
    /// How each sample is encoded.
    pub encoding: SampleEncoding,
}

impl PcmFormat {
    /// Bytes in one interleaved frame.
    #[must_use]
    pub(crate) fn block_align(self) -> usize {
        usize::from(self.channels) * self.bytes_per_sample()
    }

    /// Bytes in one sample.
    #[must_use]
    pub(crate) fn bytes_per_sample(self) -> usize {
        match self.encoding {
            SampleEncoding::U8 => 1,
            SampleEncoding::I16 => 2,
            SampleEncoding::I24 => 3,
            SampleEncoding::I32 | SampleEncoding::F32 => 4,
        }
    }

    /// Decodes interleaved bytes into interleaved f32 samples.
    pub(crate) fn decode(self, bytes: &[u8], out: &mut Vec<f32>) {
        let width = self.bytes_per_sample();
        out.clear();
        out.reserve(bytes.len() / width);
        for sample in bytes.chunks_exact(width) {
            out.push(decode_sample(self.encoding, sample));
        }
    }
}

fn decode_sample(encoding: SampleEncoding, sample: &[u8]) -> f32 {
    match encoding {
        SampleEncoding::U8 => (f32::from(sample[0]) - 128.0) / 128.0,
        SampleEncoding::I16 => {
            let value = i16::from_le_bytes([sample[0], sample[1]]);
            f32::from(value) / 32_768.0
        }
        SampleEncoding::I24 => {
            let raw = i32::from_le_bytes([sample[0], sample[1], sample[2], 0]);
            let shifted = raw << 8 >> 8;
            shifted as f32 / 8_388_608.0
        }
        SampleEncoding::I32 => {
            let value = i32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]);
            value as f32 / 2_147_483_648.0
        }
        SampleEncoding::F32 => f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_ids_round_trip_the_picker_forms() {
        assert_eq!(parse_surface_id(None).ok(), Some(CaptureTarget::Display(0)));
        assert_eq!(
            parse_surface_id(Some("display:2")).ok(),
            Some(CaptureTarget::Display(2))
        );
        assert_eq!(
            parse_surface_id(Some("monitor:1")).ok(),
            Some(CaptureTarget::Display(1))
        );
        assert_eq!(
            parse_surface_id(Some("window:1a2b")).ok(),
            Some(CaptureTarget::Window(0x1a2b))
        );
        assert_eq!(
            parse_surface_id(Some("3")).ok(),
            Some(CaptureTarget::Display(3))
        );
        assert!(matches!(
            parse_surface_id(Some("window:0")),
            Err(CaptureError::SurfaceGone)
        ));
        assert!(matches!(
            parse_surface_id(Some("bogus")),
            Err(CaptureError::SurfaceGone)
        ));
        assert_eq!(surface_kind(Some("window:ff")), CaptureSurface::Window);
        assert_eq!(surface_kind(Some("display:0")), CaptureSurface::Monitor);
    }

    #[test]
    fn picker_ids_ask_the_system_dialog() {
        assert!(wants_system_picker(None));
        assert!(wants_system_picker(Some("")));
        assert!(wants_system_picker(Some("picker")));
        assert!(wants_system_picker(Some("portal:any")));
        assert!(wants_system_picker(Some(" picker ")));
        assert!(!wants_system_picker(Some("display:0")));
        assert!(!wants_system_picker(Some("window:ff")));
        assert_eq!(surface_kind(Some("picker")), CaptureSurface::Monitor);
        assert_eq!(surface_kind(Some("portal:any")), CaptureSurface::Monitor);
        assert_eq!(surface_kind(Some("bogus")), CaptureSurface::Unknown);
    }

    #[test]
    fn bgra_is_swapped_in_place() {
        let mut pixels = [1, 2, 3, 4, 5, 6, 7, 8];
        bgra_to_rgba(&mut pixels);
        assert_eq!(pixels, [3, 2, 1, 4, 7, 6, 5, 8]);
    }

    #[test]
    fn pcm_decoding_covers_every_endpoint_encoding() {
        let mut out = Vec::new();
        PcmFormat {
            rate: 48_000,
            channels: 1,
            encoding: SampleEncoding::U8,
        }
        .decode(&[0, 128, 255], &mut out);
        assert_eq!(out, [-1.0, 0.0, 0.992_187_5]);

        PcmFormat {
            rate: 48_000,
            channels: 1,
            encoding: SampleEncoding::I16,
        }
        .decode(&0_i16.to_le_bytes().repeat(2), &mut out);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|sample| *sample == 0.0));

        PcmFormat {
            rate: 48_000,
            channels: 1,
            encoding: SampleEncoding::I24,
        }
        .decode(&[0x00, 0x00, 0x40, 0x00, 0x00, 0xC0], &mut out);
        assert_eq!(out.len(), 2);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!((out[1] + 0.5).abs() < 1e-6);

        PcmFormat {
            rate: 48_000,
            channels: 2,
            encoding: SampleEncoding::F32,
        }
        .decode(
            &[0.25_f32.to_le_bytes(), (-0.5_f32).to_le_bytes()].concat(),
            &mut out,
        );
        assert_eq!(out, [0.25, -0.5]);
        assert_eq!(
            PcmFormat {
                rate: 48_000,
                channels: 2,
                encoding: SampleEncoding::I32
            }
            .block_align(),
            8
        );
    }
}
