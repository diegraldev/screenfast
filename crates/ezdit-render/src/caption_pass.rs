//! Burned-in captions, ported from `captionPass.ts` + `CAPTION_VERTEX`/`CAPTION_FRAGMENT`.
//!
//! Text is rasterised into one CPU buffer and uploaded to a GPU texture only when the active
//! caption set, its style, the highlighted word or the texture size changes. Between those
//! changes the compositor reuses the texture and updates one opacity uniform, so scrubbing and
//! 60 fps playback never re-rasterise or re-upload.

use crate::RenderError;
use crate::text::{RasterImage, TextFace, TextQuad, TextRasterizer, TextSurface, parse_color};
use ezdit_model::{Caption, CaptionFont};
use ezdit_scene::{
    CaptionLayoutOptions, caption_fade_alpha, highlighted_word_index, layout_caption_blocks,
    resolve_caption_style,
};

/// Caption text is rasterised at the displayed (target) resolution, capped like a 1080p master.
pub(crate) const MAX_TEXTURE_WIDTH: f64 = 1920.0;

/// Graphite & Bone palette used by burned-in captions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionTheme {
    /// Inactive words.
    pub text: [f32; 4],
    /// Karaoke word.
    pub active_word: [f32; 4],
    /// Translucent plate behind the block.
    pub plate: [f32; 4],
    /// Hairline around the plate.
    pub plate_stroke: [f32; 4],
}

impl Default for CaptionTheme {
    fn default() -> Self {
        Self {
            text: parse_color("#e9e4d8"),
            active_word: parse_color("#a9bcc9"),
            plate: parse_color("rgba(8, 10, 13, 0.78)"),
            plate_stroke: parse_color("rgba(233, 228, 216, 0.1)"),
        }
    }
}

fn face_for(font: CaptionFont) -> TextFace {
    match font {
        CaptionFont::Mono => TextFace::Mono,
        CaptionFont::Sans | CaptionFont::Serif => TextFace::Sans,
    }
}

/// The caption rasteriser and its reusable GPU surface.
pub(crate) struct CaptionPass {
    rasterizer: TextRasterizer,
    image: RasterImage,
    surface: TextSurface,
    quad: TextQuad,
    active: Vec<Caption>,
    active_words: Vec<i32>,
    fingerprints: Vec<u64>,
    cached: Vec<u64>,
    cached_scale: f64,
    cached_theme: CaptionTheme,
    cached_width: u32,
    cached_height: u32,
}

impl CaptionPass {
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
            active: Vec::new(),
            active_words: Vec::new(),
            fingerprints: Vec::new(),
            cached: Vec::new(),
            cached_scale: f64::NAN,
            cached_theme: CaptionTheme::default(),
            cached_width: 0,
            cached_height: 0,
        })
    }

    /// Texture size for the rect the captions are actually drawn into.
    ///
    /// A 720p preview of a 1080p canvas rasterises at 1280×720 instead of 1920×1080: half the
    /// CPU raster and upload work, and the layout resolves style sizes against this width so
    /// captions keep their size relative to the frame.
    fn texture_size(display_width: f64, display_height: f64) -> (u32, u32) {
        let width_basis = display_width.max(1.0);
        let height_basis = display_height.max(1.0);
        let width = width_basis.min(MAX_TEXTURE_WIDTH).round().max(1.0);
        let height = (width * height_basis / width_basis).round().max(1.0);
        (width as u32, height as u32)
    }

    fn changed(&self, width: u32, height: u32, scale: f64, theme: &CaptionTheme) -> bool {
        if width != self.cached_width || height != self.cached_height {
            return true;
        }
        if scale != self.cached_scale || theme != &self.cached_theme {
            return true;
        }
        self.fingerprints.len() != self.cached.len()
            || self
                .fingerprints
                .iter()
                .zip(&self.cached)
                .any(|(live, cached)| live != cached)
    }

    /// Collects active captions and updates the texture when their identity changes.
    ///
    /// Returns the combined fade opacity, or 0 when nothing is visible.
    #[allow(clippy::too_many_arguments)]
    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        captions: &[Caption],
        time: f64,
        scale: f64,
        theme: &CaptionTheme,
        canvas_width: f64,
        canvas_height: f64,
        rect: [f32; 4],
    ) -> f64 {
        self.active_words.clear();
        self.fingerprints.clear();
        let mut opacity = 1.0f64;
        for caption in captions {
            if time < caption.start || time >= caption.end {
                continue;
            }
            // The Highlight-current-word toggle gates karaoke at the source:
            // with it off there is no active word to paint (or fingerprint).
            let resolved = resolve_caption_style(caption, canvas_width, scale);
            let word = highlighted_word_index(caption, time, resolved.highlight_word);
            self.active_words.push(word);
            self.fingerprints.push(caption_fingerprint(caption, word));
            opacity = opacity.min(caption_fade_alpha(caption, time, 0.12));
        }
        if self.fingerprints.is_empty() {
            return 0.0;
        }

        // Rasterise at the size the canvas occupies on screen (the draw rect), falling back
        // to the canvas size for a degenerate rect. `changed` keys on these dimensions, so a
        // resize re-rasterises once and unchanged captions never re-upload.
        let (display_width, display_height) = if rect[2] >= 1.0 && rect[3] >= 1.0 {
            (f64::from(rect[2]), f64::from(rect[3]))
        } else {
            (canvas_width, canvas_height)
        };
        let (width, height) = Self::texture_size(display_width, display_height);
        if self.changed(width, height, scale, theme) {
            self.active.clear();
            for caption in captions {
                if time >= caption.start && time < caption.end {
                    self.active.push(caption.clone());
                }
            }
            self.rasterise(width, height, scale, theme);
            self.surface.upload(device, queue, &self.image);
            self.cached.clear();
            self.cached.extend_from_slice(&self.fingerprints);
            self.cached_scale = scale;
            self.cached_theme = *theme;
            self.cached_width = width;
            self.cached_height = height;
        }
        opacity
    }

    fn rasterise(&mut self, width: u32, height: u32, scale: f64, theme: &CaptionTheme) {
        self.image.resize(width, height);
        let rasterizer = &self.rasterizer;
        let measure = |text: &str, style: &ezdit_scene::ResolvedCaptionStyle| {
            rasterizer.measure(face_for(style.font), style.size, text)
        };
        let mut options = CaptionLayoutOptions::new(f64::from(width), f64::from(height), &measure);
        options.scale = if scale > 0.0 { scale } else { 1.0 };
        let blocks = layout_caption_blocks(&self.active, &options);
        for (index, block) in blocks.iter().enumerate() {
            let active_word = self.active_words.get(index).copied().unwrap_or(-1);
            let style = block.style;
            // Per-caption preset overrides fall back to the shared theme.
            let mut plate = style.background_color.unwrap_or(theme.plate);
            if let Some(opacity) = style.background_opacity {
                plate[3] = opacity as f32;
            }
            self.image.rounded_rect(
                block.x,
                block.y,
                block.width,
                block.height,
                block.radius,
                plate,
                Some(theme.plate_stroke),
            );
            let face = face_for(style.font);
            for (line_index, line) in block.lines.iter().enumerate() {
                let line_x = block.x + (block.width - line.width) * 0.5;
                let line_center =
                    block.y + block.padding_y + block.line_height * (line_index as f64 + 0.5);
                let baseline = self
                    .rasterizer
                    .middle_baseline(face, style.size, line_center);
                for token in &line.tokens {
                    let highlighted = style.highlight_word
                        && token.word_index >= 0
                        && token.word_index == active_word;
                    let color = if highlighted {
                        style.highlight_color.unwrap_or(theme.active_word)
                    } else {
                        style.text_color.unwrap_or(theme.text)
                    };
                    // Preset text outline: stroke the glyphs with offset copies
                    // in the outline colour before painting the fill. This runs
                    // only when the caption texture re-rasterises (cached
                    // otherwise), never per frame.
                    if let (Some(outline), width) = (style.outline_color, style.outline_width)
                        && width > 0.25
                    {
                        for (dx, dy) in [
                            (width, 0.0),
                            (-width, 0.0),
                            (0.0, width),
                            (0.0, -width),
                            (width, width),
                            (width, -width),
                            (-width, width),
                            (-width, -width),
                        ] {
                            self.rasterizer.draw_text(
                                &mut self.image,
                                face,
                                style.size,
                                &token.text,
                                line_x + token.x + dx,
                                baseline + dy,
                                outline,
                                false,
                            );
                        }
                    }
                    self.rasterizer.draw_text(
                        &mut self.image,
                        face,
                        style.size,
                        &token.text,
                        line_x + token.x,
                        baseline,
                        color,
                        true,
                    );
                }
            }
        }
    }

    /// Draws the cached caption texture over a target rect.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        captions: &[Caption],
        time: f64,
        scale: f64,
        theme: &CaptionTheme,
        canvas_width: f64,
        canvas_height: f64,
        rect: [f32; 4],
        resolution: [f32; 2],
        blackout: f64,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
    ) {
        let opacity = self.prepare(
            device,
            queue,
            captions,
            time,
            scale,
            theme,
            canvas_width,
            canvas_height,
            rect,
        );
        if opacity <= 0.002 {
            return;
        }
        let fade = opacity * (1.0 - blackout).max(0.0);
        if fade <= 0.002 {
            return;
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

/// Stable, allocation-free fingerprint of a caption and its highlighted word.
///
/// The caption pass re-rasterises only when this value changes.
#[must_use]
pub fn caption_fingerprint(caption: &Caption, active_word: i32) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    caption.id.hash(&mut hasher);
    caption.text.hash(&mut hasher);
    caption.start.to_bits().hash(&mut hasher);
    caption.end.to_bits().hash(&mut hasher);
    for word in &caption.words {
        word.text.hash(&mut hasher);
        word.start.to_bits().hash(&mut hasher);
        word.end.to_bits().hash(&mut hasher);
    }
    if let Some(style) = &caption.style {
        style.size.to_bits().hash(&mut hasher);
        std::mem::discriminant(&style.font).hash(&mut hasher);
        std::mem::discriminant(&style.position).hash(&mut hasher);
        style.highlight_word.hash(&mut hasher);
        style.text_color.hash(&mut hasher);
        style.outline_color.hash(&mut hasher);
        style
            .outline_width
            .map_or(0_u64, f64::to_bits)
            .hash(&mut hasher);
        style.background_color.hash(&mut hasher);
        style
            .background_opacity
            .map_or(0_u64, f64::to_bits)
            .hash(&mut hasher);
        style
            .background_radius
            .map_or(0_u64, f64::to_bits)
            .hash(&mut hasher);
        style.highlight_color.hash(&mut hasher);
        style.font_weight.hash(&mut hasher);
        // Space-from-border moves the laid-out block (edge anchors) without
        // changing any field above, so it must bust the texture cache or a
        // paused preview keeps drawing the caption at its old inset.
        style.margin_value().to_bits().hash(&mut hasher);
    }
    // A preview-drag placement override likewise moves/scales the block
    // without touching the style.
    match caption.placement() {
        Some(placement) => {
            1_u8.hash(&mut hasher);
            placement.x.to_bits().hash(&mut hasher);
            placement.y.to_bits().hash(&mut hasher);
            placement.scale.to_bits().hash(&mut hasher);
        }
        None => 0_u8.hash(&mut hasher),
    }
    active_word.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caption(id: &str, start: f64, end: f64, text: &str) -> Caption {
        Caption {
            id: ezdit_model::CaptionId::from(id),
            start,
            end,
            text: text.to_owned(),
            words: vec![ezdit_model::CaptionWord {
                text: text.to_owned(),
                start,
                end,
            }],
            style: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn texture_size_caps_at_1080p_master_width() {
        assert_eq!(CaptionPass::texture_size(3840.0, 2160.0), (1920, 1080));
        assert_eq!(CaptionPass::texture_size(640.0, 360.0), (640, 360));
    }

    #[test]
    fn default_theme_matches_graphite_and_bone() {
        let theme = CaptionTheme::default();
        assert!((theme.active_word[2] - 201.0 / 255.0).abs() < 1e-5);
        assert!((theme.plate[3] - 0.78).abs() < 1e-5);
    }

    #[test]
    fn highlight_toggle_changes_the_fingerprint_and_the_highlighted_word() {
        use ezdit_scene::highlighted_word_index;
        let mut styled = caption("c", 0.0, 2.0, "hello world");
        styled.style = Some(ezdit_model::CaptionStyle {
            highlight_word: true,
            ..ezdit_model::CaptionStyle::default()
        });
        let on = caption_fingerprint(&styled, highlighted_word_index(&styled, 0.5, true));
        styled.style = Some(ezdit_model::CaptionStyle {
            highlight_word: false,
            ..ezdit_model::CaptionStyle::default()
        });
        let off = caption_fingerprint(&styled, highlighted_word_index(&styled, 0.5, false));
        assert_ne!(on, off, "toggling the highlight re-rasterises the caption");
        styled.style = Some(ezdit_model::CaptionStyle {
            highlight_word: true,
            ..ezdit_model::CaptionStyle::default()
        });
        let back_on = caption_fingerprint(&styled, highlighted_word_index(&styled, 0.5, true));
        assert_eq!(
            on, back_on,
            "toggling back on restores the highlighted paint"
        );
    }

    #[test]
    fn fingerprints_change_with_margin_and_placement() {
        // Space-from-border and drag placement move the laid-out block without
        // changing text/style fields above: both must bust the texture cache,
        // or a paused preview keeps the caption at its old inset.
        let styled = |margin: Option<f64>| {
            let mut caption = caption("c", 0.0, 2.0, "hello world");
            caption.style = Some(ezdit_model::CaptionStyle {
                margin,
                ..ezdit_model::CaptionStyle::default()
            });
            caption
        };
        let at_edge = caption_fingerprint(&styled(Some(0.0)), 0);
        let far = caption_fingerprint(&styled(Some(200.0)), 0);
        assert_ne!(at_edge, far, "space-from-border re-rasterises the caption");

        let placed = styled(Some(0.0)).with_placement(Some(ezdit_model::TextPlacement {
            x: 0.25,
            y: 0.75,
            scale: 1.0,
        }));
        assert_ne!(
            at_edge,
            caption_fingerprint(&placed, 0),
            "a drag placement re-rasterises the caption"
        );
    }

    #[test]
    fn fingerprints_change_with_the_active_word() {
        let caption = caption("c", 0.0, 2.0, "hello world");
        let first = caption_fingerprint(&caption, 0);
        let second = caption_fingerprint(&caption, 1);
        assert_ne!(first, second);
    }

    #[test]
    fn inactive_captions_are_not_visible() {
        let captions = [caption("c", 2.0, 3.0, "later")];
        let opacity = captions
            .iter()
            .map(|caption| caption_fade_alpha(caption, 0.5, 0.12))
            .fold(1.0f64, f64::min);
        assert_eq!(opacity, 0.0);
    }
}
