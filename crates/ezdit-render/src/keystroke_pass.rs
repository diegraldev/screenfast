//! Optional burned-in keystroke chips, ported from `keystrokePass.ts`.
//!
//! Like the caption pass, text is rasterised into one CPU buffer and uploaded only when the
//! active chip set, its style, the position or the canvas size changes; fades and scrubbing only
//! move one opacity uniform.

use crate::RenderError;
use crate::caption_pass::MAX_TEXTURE_WIDTH;
use crate::text::{RasterImage, TextFace, TextQuad, TextRasterizer, TextSurface, parse_color};
use ezdit_model::{KeystrokeChip, KeystrokeOverlayStyle};
use ezdit_scene::{
    DEFAULT_KEYSTROKE_THEME, KeystrokeLayoutOptions, keystrokes_opacity_at, layout_keystroke_chips,
    resolve_keystroke_style,
};

const STYLE_FADE: f64 = 0.08;

/// The keystroke rasteriser and its reusable GPU surface.
pub(crate) struct KeystrokePass {
    rasterizer: TextRasterizer,
    image: RasterImage,
    surface: TextSurface,
    quad: TextQuad,
    fingerprints: Vec<u64>,
    cached: Vec<u64>,
    cached_scale: f64,
    cached_size: f64,
    cached_opacity: f64,
    cached_margin: f64,
    cached_position: String,
    cached_width: u32,
    cached_height: u32,
}

/// Stable, allocation-free fingerprint of a keystroke chip's visible identity.
#[must_use]
pub fn chip_fingerprint(chip: &KeystrokeChip) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    chip.id.hash(&mut hasher);
    chip.start.to_bits().hash(&mut hasher);
    chip.end.to_bits().hash(&mut hasher);
    chip.text.hash(&mut hasher);
    chip.keys.hash(&mut hasher);
    std::mem::discriminant(&chip.kind).hash(&mut hasher);
    // A preview-drag placement override moves/scales the chip without
    // touching its identity fields.
    match chip.placement() {
        Some(placement) => {
            1_u8.hash(&mut hasher);
            placement.x.to_bits().hash(&mut hasher);
            placement.y.to_bits().hash(&mut hasher);
            placement.scale.to_bits().hash(&mut hasher);
        }
        None => 0_u8.hash(&mut hasher),
    }
    hasher.finish()
}

impl KeystrokePass {
    pub(crate) fn new(device: &wgpu::Device) -> Result<Self, RenderError> {
        Ok(Self {
            rasterizer: TextRasterizer::new()?,
            image: RasterImage {
                width: 0,
                height: 0,
                pixels: Vec::new(),
            },
            surface: TextSurface::new(),
            quad: TextQuad::new(device),
            fingerprints: Vec::new(),
            cached: Vec::new(),
            cached_scale: f64::NAN,
            cached_size: f64::NAN,
            cached_opacity: f64::NAN,
            cached_margin: f64::NAN,
            cached_position: String::new(),
            cached_width: 0,
            cached_height: 0,
        })
    }

    fn texture_size(canvas_width: f64, canvas_height: f64) -> (u32, u32) {
        let project_width = canvas_width.max(1.0);
        let project_height = canvas_height.max(1.0);
        let width = project_width.min(MAX_TEXTURE_WIDTH).round().max(1.0);
        let height = (width * project_height / project_width).round().max(1.0);
        (width as u32, height as u32)
    }

    #[allow(clippy::too_many_arguments)]
    fn changed(
        &self,
        width: u32,
        height: u32,
        scale: f64,
        size: f64,
        opacity: f64,
        margin: f64,
        position: &str,
    ) -> bool {
        if width != self.cached_width || height != self.cached_height {
            return true;
        }
        // `margin` (space-from-border) moves edge-anchored chips without
        // changing size/opacity/position, so it is part of the cache key.
        if scale != self.cached_scale
            || size != self.cached_size
            || opacity != self.cached_opacity
            || margin != self.cached_margin
            || position != self.cached_position
        {
            return true;
        }
        self.fingerprints.len() != self.cached.len()
            || self
                .fingerprints
                .iter()
                .zip(&self.cached)
                .any(|(live, cached)| live != cached)
    }

    /// Rasterises every active chip into the image buffer.
    fn rasterise(
        &mut self,
        style: &ezdit_scene::ResolvedKeystrokeStyle,
        scale: f64,
        width: u32,
        height: u32,
        chips: &[KeystrokeChip],
        time: f64,
    ) {
        self.image.resize(width, height);
        let face = TextFace::Mono;
        let rasterizer = &self.rasterizer;
        let measure = |text: &str| rasterizer.measure(face, style.size * scale.max(1e-6), text);
        let options = KeystrokeLayoutOptions::new(f64::from(width), f64::from(height), &measure);
        let active: Vec<KeystrokeChip> = chips
            .iter()
            .filter(|chip| time >= chip.start && time < chip.end)
            .cloned()
            .collect();
        let layouts = layout_keystroke_chips(&active, style, &options);
        let text_color = parse_color(DEFAULT_KEYSTROKE_THEME.text);
        let plate = parse_color(DEFAULT_KEYSTROKE_THEME.plate);
        let stroke = parse_color(DEFAULT_KEYSTROKE_THEME.plate_stroke);
        for chip in layouts {
            self.image.rounded_rect(
                chip.x,
                chip.y,
                chip.width,
                chip.height,
                chip.radius,
                plate,
                Some(stroke),
            );
            let center = chip.y + chip.height * 0.5 + chip.font_size * 0.02;
            let baseline = self
                .rasterizer
                .middle_baseline(face, chip.font_size, center);
            self.rasterizer.draw_text(
                &mut self.image,
                face,
                chip.font_size,
                &chip.text,
                chip.x + chip.padding_x,
                baseline,
                text_color,
                false,
            );
        }
    }

    /// Draws the cached chip texture over a target rect.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        chips: &[KeystrokeChip],
        style_override: Option<&KeystrokeOverlayStyle>,
        time: f64,
        scale: f64,
        canvas_width: f64,
        canvas_height: f64,
        rect: [f32; 4],
        resolution: [f32; 2],
        blackout: f64,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
    ) {
        // No stored style means a new project: the overlay is off by default
        // (`KeystrokeOverlayStyle::default().enabled == false`) until the user
        // enables it in the Text/Keys inspector, which writes an explicit style.
        if style_override.is_none_or(|style| !style.enabled) {
            return;
        }
        if chips.is_empty() {
            return;
        }
        let (width, height) = Self::texture_size(canvas_width, canvas_height);
        let style = resolve_keystroke_style(style_override, f64::from(width));
        let scale = if scale > 0.0 { scale } else { 1.0 };
        self.fingerprints.clear();
        for chip in chips {
            if time >= chip.start && time < chip.end {
                self.fingerprints.push(chip_fingerprint(chip));
            }
        }
        if self.fingerprints.is_empty() {
            return;
        }
        let opacity = keystrokes_opacity_at(chips, time, STYLE_FADE) * style.opacity;
        if opacity <= 0.002 {
            return;
        }
        let fade = opacity * (1.0 - blackout).max(0.0);
        if fade <= 0.002 {
            return;
        }
        if self.changed(
            width,
            height,
            scale,
            style.size,
            style.opacity,
            style.margin,
            ezdit_scene::keystrokes::keystroke_position_str(style.position),
        ) {
            self.rasterise(&style, scale, width, height, chips, time);
            self.surface.upload(device, queue, &self.image);
            self.cached.clear();
            self.cached.extend_from_slice(&self.fingerprints);
            self.cached_scale = scale;
            self.cached_size = style.size;
            self.cached_opacity = style.opacity;
            self.cached_margin = style.margin;
            self.cached_position =
                ezdit_scene::keystrokes::keystroke_position_str(style.position).to_owned();
            self.cached_width = width;
            self.cached_height = height;
        }
        let Some(view) = self.surface.view.as_ref() else {
            return;
        };
        self.quad.draw(
            device,
            queue,
            encoder,
            view,
            rect,
            resolution,
            fade as f32,
            target,
            load,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_model::KeystrokeKind;

    fn chip(id: &str, start: f64, end: f64, text: &str) -> KeystrokeChip {
        KeystrokeChip {
            id: ezdit_model::KeystrokeId::from(id),
            start,
            end,
            text: text.to_owned(),
            kind: KeystrokeKind::Shortcut,
            keys: vec![text.to_owned()],
            modifiers: Default::default(),
            key_count: 1,
            extra: Default::default(),
        }
    }

    #[test]
    fn chip_fingerprints_track_identity_and_text() {
        let first = chip("a", 0.0, 1.0, "Cmd");
        let second = chip("a", 0.0, 1.0, "Ctrl");
        assert_ne!(chip_fingerprint(&first), chip_fingerprint(&second));
        assert_eq!(chip_fingerprint(&first), chip_fingerprint(&first.clone()));
    }

    #[test]
    fn chip_fingerprints_change_with_placement() {
        // A preview-drag placement moves/scales the chip without touching its
        // identity fields, so it must bust the chip texture cache.
        let plain = chip("a", 0.0, 1.0, "Cmd");
        let placed = plain
            .clone()
            .with_placement(Some(ezdit_model::TextPlacement {
                x: 0.75,
                y: 0.25,
                scale: 1.5,
            }));
        assert_ne!(chip_fingerprint(&plain), chip_fingerprint(&placed));
    }

    #[test]
    fn texture_size_caps_at_1080p_master_width() {
        assert_eq!(KeystrokePass::texture_size(3840.0, 2160.0), (1920, 1080));
        assert_eq!(KeystrokePass::texture_size(320.0, 180.0), (320, 180));
    }

    #[test]
    fn fade_gate_matches_the_scene_helper() {
        let chips = [chip("a", 0.0, 1.0, "Cmd")];
        assert!((keystrokes_opacity_at(&chips, 0.5, STYLE_FADE) - 1.0).abs() < 1e-6);
        assert!(keystrokes_opacity_at(&chips, 2.0, STYLE_FADE) <= 1.0);
    }
}
