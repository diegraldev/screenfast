//! Filmstrip thumbnails written into the bundle cache.

use crate::color::{ColorInfo, ColorMatrix, ColorRange};
use crate::decode::{DecodeWorker, SeekMode};
use crate::filmstrip_math::plan_filmstrip_times;
use crate::image_source;
use crate::{AssetMetadata, Filmstrip, FilmstripFrame, FramePixels, MediaError, MediaKind};
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// Builds thumbnails and optionally writes each PNG under the bundle cache directory.
pub(crate) fn build(
    path: &Path,
    metadata: &AssetMetadata,
    width: u32,
    height: u32,
    interval: f64,
    cache_dir: Option<&Path>,
    cache_stamp: &str,
) -> Result<Filmstrip, MediaError> {
    let width = width.max(16);
    let times = if metadata.kind == MediaKind::Image {
        vec![0.0]
    } else {
        plan_filmstrip_times(metadata.duration, None, Some(interval))
    };

    let mut images = Vec::with_capacity(times.len());
    if metadata.kind == MediaKind::Image {
        let pixels = image_source::decode_rgba(path)?;
        images.push((
            0.0,
            rgba_of(pixels, ColorInfo::default())?,
            metadata.width,
            metadata.height,
        ));
    } else {
        let fps = metadata.fps.unwrap_or(30.0);
        let worker = DecodeWorker::spawn(
            path.to_path_buf(),
            metadata.duration,
            fps,
            metadata.width,
            metadata.height,
        )?;
        for time in times {
            let frame = worker.frame(time, SeekMode::Exact)?;
            let color = frame.color;
            let (frame_width, frame_height) = frame.pixels.size();
            images.push((
                time,
                rgba_of(frame.pixels, color)?,
                frame_width,
                frame_height,
            ));
        }
    }

    let mut frames = Vec::with_capacity(images.len());
    let mut output_width = width;
    let mut output_height = height;
    let stamp = fingerprint_component(cache_stamp);
    for (index, (time, rgba, source_width, source_height)) in images.into_iter().enumerate() {
        let target_width = width;
        let target_height = if height > 0 {
            height
        } else {
            let ratio = if source_width > 0 {
                f64::from(source_height) / f64::from(source_width)
            } else {
                9.0 / 16.0
            };
            ((f64::from(width) * ratio).round() as u32).max(1)
        };
        output_width = target_width;
        output_height = target_height;
        let resized = image::imageops::resize(
            &rgba,
            target_width,
            target_height,
            image::imageops::FilterType::Triangle,
        );
        let png = encode_png(&resized)?;
        let file = cache_dir.map(|directory| {
            let path = directory.join(format!("filmstrip-{stamp}-{index:04}.png"));
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, &png).map_err(|error| MediaError::Cache {
                path: path.display().to_string(),
                message: error.to_string(),
            })?;
            Ok::<PathBuf, MediaError>(path)
        });
        let file = match file {
            Some(result) => Some(result?),
            None => None,
        };
        frames.push(FilmstripFrame {
            time,
            png,
            path: file,
        });
    }

    Ok(Filmstrip {
        width: output_width,
        height: output_height,
        frames,
    })
}

fn rgba_of(pixels: FramePixels, color: ColorInfo) -> Result<image::RgbaImage, MediaError> {
    match pixels {
        FramePixels::Rgba8 {
            width,
            height,
            pixels,
        } => image::RgbaImage::from_raw(width, height, pixels).ok_or_else(|| MediaError::Decode {
            time: 0.0,
            message: "The decoded image size did not match its pixel data.".to_owned(),
        }),
        FramePixels::Nv12 {
            width,
            height,
            y,
            uv,
        } => nv12_to_rgba(width, height, &y, &uv, color).ok_or_else(|| MediaError::Decode {
            time: 0.0,
            message: "The decoded video frame size did not match its planes.".to_owned(),
        }),
    }
}

fn encode_png(image: &image::RgbaImage) -> Result<Vec<u8>, MediaError> {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image.clone())
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .map_err(|error| MediaError::Decode {
            time: 0.0,
            message: format!("Could not encode a thumbnail: {error}"),
        })?;
    Ok(bytes)
}

fn fingerprint_component(stamp: &str) -> String {
    let value: String = stamp
        .chars()
        .map(|value| {
            if value.is_ascii_alphanumeric() || value == '-' || value == '_' || value == '.' {
                value
            } else {
                '_'
            }
        })
        .collect();
    if value.is_empty() {
        "media".to_owned()
    } else {
        value
    }
}

/// Converts packed NV12 to RGBA using the frame's colour metadata.
#[must_use]
pub(crate) fn nv12_to_rgba(
    width: u32,
    height: u32,
    y_plane: &[u8],
    uv_plane: &[u8],
    color: ColorInfo,
) -> Option<image::RgbaImage> {
    let width = width as usize;
    let height = height as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let chroma_width = width / 2;
    let mut pixels = vec![0_u8; width * height * 4];
    let (rv, gu, gv, bu) = coefficients(color.matrix);
    let (y_scale, y_offset, c_scale) = match color.range {
        ColorRange::Full => (1.0, 0.0, 1.0),
        ColorRange::Limited => (255.0 / 219.0, 16.0, 255.0 / 224.0),
    };

    for row in 0..height {
        let uv_row = row / 2;
        for column in 0..width {
            let y_index = row * width + column;
            let uv_index = uv_row * chroma_width * 2 + (column / 2) * 2;
            let luma = f32::from(*y_plane.get(y_index)?);
            let u = (f32::from(*uv_plane.get(uv_index)?) - 128.0) * c_scale;
            let v = (f32::from(*uv_plane.get(uv_index + 1)?) - 128.0) * c_scale;
            let luma = (luma - y_offset) * y_scale;
            let red = luma + rv * v;
            let green = luma - gu * u - gv * v;
            let blue = luma + bu * u;
            let destination = (row * width + column) * 4;
            pixels[destination] = clamp_byte(red);
            pixels[destination + 1] = clamp_byte(green);
            pixels[destination + 2] = clamp_byte(blue);
            pixels[destination + 3] = 255;
        }
    }
    image::RgbaImage::from_raw(width as u32, height as u32, pixels)
}

fn coefficients(matrix: ColorMatrix) -> (f32, f32, f32, f32) {
    match matrix {
        ColorMatrix::Bt601 | ColorMatrix::Smpte240 => (1.402, 0.344_136, 0.714_136, 1.772),
        ColorMatrix::Bt2020 => (1.474_6, 0.164_553, 0.571_353, 1.881_4),
        _ => (1.574_8, 0.187_324, 0.468_124, 1.855_6),
    }
}

fn clamp_byte(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_range_grey_converts_symmetrically() {
        let y = vec![128; 4];
        let uv = vec![128; 2];
        let color = ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::default()
        };
        let image = nv12_to_rgba(2, 2, &y, &uv, color).unwrap();
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.get_pixel(0, 0).0, [128, 128, 128, 255]);
    }

    #[test]
    fn short_planes_return_none() {
        assert!(nv12_to_rgba(2, 2, &[0], &[0], ColorInfo::default()).is_none());
    }
}
