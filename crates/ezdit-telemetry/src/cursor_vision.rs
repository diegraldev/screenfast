//! Cursor vision fallback.
//!
//! When the screen is recorded with the pointer baked into the frames (Wayland, where niri emits
//! no cursor metadata) this module finds it: frame differencing proposes candidate regions, then a
//! small set of arrow/pointer/I-beam silhouettes is matched at several scales with normalized
//! cross-correlation. The input is a downscaled grayscale frame; the caller runs this on a worker
//! thread, never on the render thread.
//!
//! The detector is deliberately conservative. On unfamiliar cursor themes it returns fewer samples
//! rather than wrong ones; relative-delta fusion can coast between measurements.

use std::sync::OnceLock;

use ezdit_core::CursorShape;

/// A frame in RGBA8, as delivered by the capture pipeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Tightly packed RGBA bytes, `width * height * 4` long.
    pub data: Vec<u8>,
    /// Frame width in pixels.
    pub width: usize,
    /// Frame height in pixels.
    pub height: usize,
}

/// A downscaled grayscale working frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrayFrame {
    /// Luma values in `0..=255`.
    pub data: Vec<f32>,
    /// Working width in pixels.
    pub width: usize,
    /// Working height in pixels.
    pub height: usize,
    /// Downscale factor applied to the input frame.
    pub factor: usize,
}

/// One cursor hit in a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorDetection {
    /// Normalized `(0..=1)` position of the cursor hotspot in the full frame.
    pub x: f64,
    /// Normalized `(0..=1)` position of the cursor hotspot in the full frame.
    pub y: f64,
    /// Classified shape.
    pub shape: CursorShape,
    /// Template correlation confidence in `0..=1`.
    pub confidence: f64,
    /// Matched template scale relative to the 16 px base sprite.
    pub scale: f64,
    /// Hotspot x as a fraction of the matched template sprite.
    pub hotspot_x: f64,
    /// Hotspot y as a fraction of the matched template sprite.
    pub hotspot_y: f64,
}

/// Detector tuning. Fill the rest with [`Default`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorVisionOptions {
    /// Longest edge of the working grayscale frame.
    pub max_width: usize,
    /// Minimum correlation score to accept a detection.
    pub min_confidence: f64,
    /// Per-pixel luma change that counts as motion.
    pub diff_threshold: f32,
    /// Minimum connected-component area in working pixels.
    pub min_area: usize,
    /// Maximum motion candidates scored per frame.
    pub max_candidates: usize,
    /// Local search radius around each candidate, in working pixels.
    pub search_radius: i32,
}

impl Default for CursorVisionOptions {
    fn default() -> Self {
        Self {
            max_width: DEFAULT_MAX_WIDTH,
            min_confidence: DEFAULT_MIN_CONFIDENCE,
            diff_threshold: DEFAULT_DIFF_THRESHOLD,
            min_area: DEFAULT_MIN_AREA,
            max_candidates: DEFAULT_MAX_CANDIDATES,
            search_radius: DEFAULT_SEARCH_RADIUS,
        }
    }
}

const DEFAULT_MAX_WIDTH: usize = 960;
const DEFAULT_MIN_CONFIDENCE: f64 = 0.55;
const DEFAULT_DIFF_THRESHOLD: f32 = 14.0;
const DEFAULT_MIN_AREA: usize = 4;
const DEFAULT_MAX_CANDIDATES: usize = 4;
const DEFAULT_SEARCH_RADIUS: i32 = 12;

type BaseShape = &'static str;

const ARROW: [&str; 16] = [
    "X...............",
    "XX..............",
    "X#X.............",
    "X##X............",
    "X###X...........",
    "X####X..........",
    "X#####X.........",
    "X######X........",
    "X#######X.......",
    "X########X......",
    "X#########X.....",
    "X######XXXXX....",
    "X####X..X.......",
    "X###X...X.......",
    "X##X....X.......",
    "XX......X.......",
];
const POINTER: [&str; 16] = [
    "....XX..........",
    "...X##X.........",
    "...X##X.........",
    "...X##X.........",
    "...X##X.........",
    "...X##X.........",
    "...X##XXXX......",
    "...X##X##XX.....",
    "X..X##X####X....",
    "XX.X#######X....",
    "X#XX#######X....",
    ".X##########X...",
    "..X#########X...",
    "...X########X...",
    "....XXXXXXXX....",
    "................",
];
/// Thick-outline arrow matching the Bibata family (the default theme on many Arch/CachyOS
/// installs): a 2 px black outline around the white fill instead of the 1 px outline every
/// other template assumes. At capture downscale the thin templates score the real glyph at
/// ~0.83, right at the erase-confidence floor, so detections came and went frame to frame.
const BIBATA_ARROW: [&str; 16] = [
    "XX..............",
    "XXX.............",
    "XX#X............",
    "XX##X...........",
    "XX###X..........",
    "XX####X.........",
    "XX#####X........",
    "XX######X.......",
    "XX#######X......",
    "XX########X.....",
    "XX#########X....",
    "XX######XXXXXX..",
    "XX####XX..XX....",
    "XX###XX...XX....",
    "XX##XX....XX....",
    "XXX......XX.....",
];
/// Thick-outline pointing hand matching the Bibata family (`hand2`, hotspot `(10, 1)` at
/// 24 px): a filled hand with the index finger up, instead of the thin-outline pointer above.
/// Over a link the thin template only scored ~0.6 at capture downscale, below the 0.8 erase
/// floor, so the native hand flickered in and out of niri recordings while the arrow erased fine.
const BIBATA_POINTER: [&str; 16] = [
    "................",
    "......XXX.......",
    ".....XX#X.......",
    ".....X##XX......",
    ".....X##XX......",
    ".....X##XXXXX...",
    "...X.X######XXX.",
    "..XXXX########X.",
    ".XX###########X.",
    "..XX##########X.",
    "...X##########X.",
    "....X#########X.",
    "....XX#######XX.",
    ".....X#######X..",
    ".....XXXXXXXXX..",
    ".......XXXXXXX..",
];
/// Thick-outline open hand matching the Bibata family (`hand1`, hotspot `(13, 7)` at 24 px),
/// shown over grabbable surfaces.
const BIBATA_GRAB: [&str; 16] = [
    "................",
    ".....XXXXXXX....",
    "....XXXX#X##X...",
    "....X#######XXX.",
    "....X#########XX",
    "....X#########X.",
    ".....X########X.",
    "..XXXX#######XX.",
    ".X###X#######X..",
    "..X##########X..",
    "...X#########X..",
    "...XX########X..",
    "....X########X..",
    "....XX#######X..",
    ".....XXXXXXXXX..",
    "......XXXXXXX...",
];
/// Thick-outline I-beam matching the Bibata family (`xterm`, hotspot at the centre): wide
/// serifs top and bottom, unlike the thin stem the generic text template assumes, so the
/// generic template missed the installed text cursor entirely over text fields.
const BIBATA_TEXT: [&str; 16] = [
    "................",
    ".....XXXXXX.....",
    ".....X##X##X....",
    ".....XX##XXX....",
    "......XX#X......",
    ".......X#X......",
    ".......X#X......",
    ".......X#X......",
    ".......X#X......",
    ".......X#X......",
    ".......X#X......",
    "......XX#X......",
    ".....XX##XXX....",
    ".....X#####X....",
    ".....XXXXXXX....",
    "......X..XX.....",
];
/// Bibata `hand2` at its native 24 px. Templates for the hand/I-beam/grab are sampled
/// straight from the 24 px glyphs: routing them through a 16 px intermediate loses the
/// 2 px finger/stem at capture downscale and capped the correlation at ~0.75/0.55.
const BIBATA_POINTER_24: [&str; 24] = [
    "........................",
    "..........XX............",
    "........XXXXX...........",
    "........XX##X...........",
    "........X###XX..........",
    "........X###XX..........",
    "........X###XX..........",
    "........X###XXXXX.......",
    "........X#####XXXXXX....",
    ".....X..X########XXXXX..",
    "...XXXXXX###########XX..",
    "..XX###XX############X..",
    "..XX####X############X..",
    "..XXX###############XX..",
    "...XXX##############XX..",
    "....XX##############XX..",
    ".....XX#############XX..",
    "......XX############XX..",
    "......XX############XX..",
    ".......XX###########X...",
    "........XX##########X...",
    "........XXXXXXXXXXXXX...",
    "..........XXXXXXXXXXX...",
    "........................",
];
const BIBATA_GRAB_24: [&str; 24] = [
    "........................",
    "...........XXX.XX.......",
    ".......XXXXXXXXXXX......",
    "......XXXXX##XX##XX.....",
    "......XX##X###X##XXXX...",
    "......X###X###X##XX#XX..",
    "......XX##X###X##X###XX.",
    "......XX#########X###XX.",
    "......XX#########X###X..",
    ".......X############XX..",
    "...XXXXX############XX..",
    "..XXXXXX############XX..",
    ".XX####XX###########X...",
    "..XX####X##########XX...",
    "...XX##############XX...",
    "....XX#############XX...",
    "....XX#############XX...",
    ".....XX############XX...",
    "......XX###########X....",
    "......XX###########X....",
    ".......XX##########X....",
    "........XXXXXXXXXXXX....",
    ".........XXXXXXXXXXX....",
    "........................",
];
const BIBATA_TEXT_24: [&str; 24] = [
    "........................",
    "........XXX..XXX........",
    ".......XXXXXXXXXX.......",
    ".......X###XX###X.......",
    ".......XX######XX.......",
    ".......XXXX##XXXX.......",
    ".........XX##XX.........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    "..........X##X..........",
    ".........XX##XX.........",
    ".......XXXX##XXXX.......",
    ".......XX######XX.......",
    ".......X###XX###X.......",
    ".......XXXXXXXXXX.......",
    "........XXX..XXX........",
];
const TEXT: [&str; 16] = [
    "X..X............",
    "X..X............",
    ".XX.............",
    ".XX.............",
    "..X.............",
    "..X.............",
    "..X.............",
    "..X.............",
    "..X.............",
    "..X.............",
    "..X.............",
    ".XX.............",
    ".XX.............",
    "X..X............",
    "X..X............",
    "................",
];

fn art(base: BaseShape) -> &'static [&'static str; 16] {
    match base {
        "pointer" => &POINTER,
        "text" => &TEXT,
        "bibata-arrow" => &BIBATA_ARROW,
        "bibata-pointer" => &BIBATA_POINTER,
        "bibata-grab" => &BIBATA_GRAB,
        "bibata-text" => &BIBATA_TEXT,
        _ => &ARROW,
    }
}

fn base_shape(shape: CursorShape) -> Option<BaseShape> {
    match shape {
        CursorShape::Arrow => Some("arrow"),
        CursorShape::Pointer | CursorShape::Grab | CursorShape::Grabbing => Some("pointer"),
        CursorShape::Text | CursorShape::Crosshair => Some("text"),
        CursorShape::Other => None,
    }
}

fn art_pixel(art: &[&str; 16], x: usize, y: usize) -> i32 {
    match art[y].as_bytes().get(x) {
        Some(b'#') => 235,
        Some(b'X') => 25,
        _ => -1,
    }
}

fn hotspot(base: BaseShape) -> (f64, f64) {
    match base {
        "pointer" => (0.3, 0.04),
        // Bibata `hand2` fingertip at (10, 1) of the 24 px glyph.
        "bibata-pointer" => (10.0 / 24.0, 1.0 / 24.0),
        // Bibata `hand1` grab point at (13, 7) of the 24 px glyph.
        "bibata-grab" => (13.0 / 24.0, 7.0 / 24.0),
        "text" | "bibata-text" => (0.5, 0.5),
        _ => (0.04, 0.04),
    }
}

struct Template {
    shape: CursorShape,
    base: BaseShape,
    size: usize,
    scale: f64,
    values: Vec<f32>,
    coords: Vec<i32>,
    sum: f64,
    sum_sq: f64,
}

fn build_template(shape: CursorShape, base: BaseShape, scale: f64) -> Template {
    let size = ((16.0 * scale).round() as usize).max(8);
    let mut values = vec![0.0_f32; size * size];
    let mut coords = Vec::new();
    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let sprite = art(base);
    for y in 0..size {
        for x in 0..size {
            let sx = ((x * 16) / size).min(15);
            let sy = ((y * 16) / size).min(15);
            let value = art_pixel(sprite, sx, sy);
            if value < 0 {
                continue;
            }
            values[y * size + x] = value as f32;
            coords.push(x as i32);
            coords.push(y as i32);
            let value = f64::from(value);
            sum += value;
            sum_sq += value * value;
        }
    }
    Template {
        shape,
        base,
        size,
        scale,
        values,
        coords,
        sum,
        sum_sq,
    }
}

fn build_template_24(
    shape: CursorShape,
    base: BaseShape,
    art24: &[&str; 24],
    scale: f64,
) -> Template {
    let size = ((16.0 * scale).round() as usize).max(8);
    let mut values = vec![0.0_f32; size * size];
    let mut coords = Vec::new();
    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    for y in 0..size {
        for x in 0..size {
            // Area-average over the source block this template pixel covers: the capture
            // working frame averages 2x2 blocks too, so a 2 px I-beam stem (X##X at 24 px)
            // lands as mid-gray there, and a nearest-sampled template expecting alternating
            // 25/235 at those points correlates at ~0.55 instead of matching.
            let mut total = 0.0_f64;
            let mut opaque = 0_usize;
            let mut cells = 0_usize;
            for sy in 0..24_i32 {
                if f64::from(2 * sy + 1) < f64::from(y as i32) * 48.0 / size as f64
                    || f64::from(2 * sy + 1) >= f64::from(y as i32 + 1) * 48.0 / size as f64
                {
                    continue;
                }
                for sx in 0..24_i32 {
                    if f64::from(2 * sx + 1) < f64::from(x as i32) * 48.0 / size as f64
                        || f64::from(2 * sx + 1) >= f64::from(x as i32 + 1) * 48.0 / size as f64
                    {
                        continue;
                    }
                    cells += 1;
                    match art24[sy as usize].as_bytes().get(sx as usize) {
                        Some(b'#') => {
                            total += 235.0;
                            opaque += 1;
                        }
                        Some(b'X') => {
                            total += 25.0;
                            opaque += 1;
                        }
                        _ => {}
                    }
                }
            }
            if cells == 0 || opaque * 3 < cells {
                continue;
            }
            let value = total / opaque as f64;
            values[y * size + x] = value as f32;
            coords.push(x as i32);
            coords.push(y as i32);
            sum += value;
            sum_sq += value * value;
        }
    }
    Template {
        shape,
        base,
        size,
        scale,
        values,
        coords,
        sum,
        sum_sq,
    }
}

fn templates() -> &'static [Template] {
    static TEMPLATES: OnceLock<Vec<Template>> = OnceLock::new();
    TEMPLATES.get_or_init(|| {
        let mut all = Vec::with_capacity(12);
        for shape in [CursorShape::Arrow, CursorShape::Pointer, CursorShape::Text] {
            let Some(base) = base_shape(shape) else {
                continue;
            };
            for scale in [0.75_f64, 1.0, 1.6] {
                all.push(build_template(shape, base, scale));
            }
        }
        // The installed Bibata arrow (thick outline) as a fourth silhouette.
        for scale in [0.75_f64, 1.0, 1.6] {
            all.push(build_template(CursorShape::Arrow, "bibata-arrow", scale));
        }
        // Thick-outline Bibata hand / I-beam / grab silhouettes: the shapes the OS cursor
        // actually takes over links, text fields and grabbable surfaces on this desktop.
        for scale in [0.75_f64, 1.0, 1.6] {
            all.push(build_template_24(
                CursorShape::Pointer,
                "bibata-pointer",
                &BIBATA_POINTER_24,
                scale,
            ));
            all.push(build_template_24(
                CursorShape::Text,
                "bibata-text",
                &BIBATA_TEXT_24,
                scale,
            ));
            all.push(build_template_24(
                CursorShape::Grab,
                "bibata-grab",
                &BIBATA_GRAB_24,
                scale,
            ));
        }
        all
    })
}

/// Rasterizes a cursor silhouette; useful for tests, tooling and the editor's cursor sprite.
///
/// The silhouette is the union of the thin and thick-outline (Bibata) variants of the shape:
/// erasure only needs to cover the burned-in glyph, and the union covers either theme's
/// outline at a few pixels' extra width instead of smearing a whole square box.
#[must_use]
pub fn build_cursor_mask(shape: CursorShape, size: usize) -> Vec<u8> {
    let bases: &[BaseShape] = match shape {
        CursorShape::Pointer => &["pointer", "bibata-pointer"],
        CursorShape::Grab | CursorShape::Grabbing => &["pointer", "bibata-pointer", "bibata-grab"],
        CursorShape::Text | CursorShape::Crosshair => &["text", "bibata-text"],
        _ => &["arrow", "bibata-arrow"],
    };
    let mut out = vec![0_u8; size * size];
    for base in bases {
        let sprite = art(base);
        for y in 0..size {
            for x in 0..size {
                let sx = ((x * 16) / size).min(15);
                let sy = ((y * 16) / size).min(15);
                let value = art_pixel(sprite, sx, sy).max(0) as u8;
                if value > out[y * size + x] {
                    out[y * size + x] = value;
                }
            }
        }
    }
    out
}

/// Downsamples RGBA to a grayscale working frame.
#[must_use]
pub fn to_gray(frame: &Frame, max_width: usize) -> GrayFrame {
    to_gray_rgba(&frame.data, frame.width, frame.height, max_width)
}

/// Downsamples tightly packed RGBA bytes to a grayscale working frame.
///
/// The slice form lets the capture thread detect on a frame it already owns without cloning
/// the pixels into a [`Frame`] first.
#[must_use]
pub fn to_gray_rgba(data: &[u8], width: usize, height: usize, max_width: usize) -> GrayFrame {
    if width == 0 || height == 0 {
        return GrayFrame::default();
    }
    let factor = width.div_ceil(max_width.max(1)).max(1);
    let work_width = width / factor;
    let work_height = height / factor;
    let mut gray = vec![0.0_f32; work_width * work_height];
    for y in 0..work_height {
        for x in 0..work_width {
            let mut total = 0.0_f64;
            let mut count = 0_u32;
            for oy in 0..factor {
                let sy = y * factor + oy;
                if sy >= height {
                    break;
                }
                for ox in 0..factor {
                    let sx = x * factor + ox;
                    if sx >= width {
                        break;
                    }
                    let index = (sy * width + sx) * 4;
                    let channel =
                        |offset: usize| f64::from(data.get(index + offset).copied().unwrap_or(0));
                    total += 0.299 * channel(0) + 0.587 * channel(1) + 0.114 * channel(2);
                    count += 1;
                }
            }
            gray[y * work_width + x] = if count > 0 {
                (total / f64::from(count)) as f32
            } else {
                0.0
            };
        }
    }
    GrayFrame {
        data: gray,
        width: work_width,
        height: work_height,
        factor,
    }
}

fn score_at(gray: &GrayFrame, template: &Template, left: i32, top: i32) -> f64 {
    let size = template.size as i32;
    if left < 0 || top < 0 || left + size > gray.width as i32 || top + size > gray.height as i32 {
        return -1.0;
    }
    let count = (template.coords.len() / 2) as f64;
    let mut frame_sum = 0.0_f64;
    let mut frame_sum_sq = 0.0_f64;
    let mut dot = 0.0_f64;
    let mut index = 0;
    while index + 1 < template.coords.len() {
        let tx = template.coords[index];
        let ty = template.coords[index + 1];
        index += 2;
        let value = f64::from(gray.data[(top + ty) as usize * gray.width + (left + tx) as usize]);
        frame_sum += value;
        frame_sum_sq += value * value;
        dot += value * f64::from(template.values[ty as usize * template.size + tx as usize]);
    }
    let frame_var = count * frame_sum_sq - frame_sum * frame_sum;
    let template_var = count * template.sum_sq - template.sum * template.sum;
    if frame_var <= 1e-6 || template_var <= 1e-6 {
        return -1.0;
    }
    (count * dot - frame_sum * template.sum) / (frame_var * template_var).sqrt()
}

#[derive(Clone, Copy, Debug)]
struct Center {
    x: f64,
    y: f64,
}

fn component_centers(
    previous: &GrayFrame,
    current: &GrayFrame,
    threshold: f32,
    min_area: usize,
    max_candidates: usize,
) -> Vec<Center> {
    if previous.width != current.width || previous.height != current.height {
        return Vec::new();
    }
    let width = current.width;
    let height = current.height;
    let mut mask = vec![0_u8; width * height];
    for (index, slot) in mask.iter_mut().enumerate() {
        let delta = (current.data[index] - previous.data[index]).abs();
        *slot = u8::from(delta > threshold);
    }
    let mut centers = Vec::new();
    let mut stack = Vec::new();
    for start in 0..mask.len() {
        if mask[start] != 1 {
            continue;
        }
        mask[start] = 2;
        stack.clear();
        stack.push(start);
        let mut area = 0_usize;
        let mut sum_x = 0_usize;
        let mut sum_y = 0_usize;
        while let Some(index) = stack.pop() {
            let x = index % width;
            let y = index / width;
            area += 1;
            sum_x += x;
            sum_y += y;
            if area > width * height / 4 {
                break;
            }
            if x > 0 && mask[index - 1] == 1 {
                mask[index - 1] = 2;
                stack.push(index - 1);
            }
            if x + 1 < width && mask[index + 1] == 1 {
                mask[index + 1] = 2;
                stack.push(index + 1);
            }
            if y > 0 && mask[index - width] == 1 {
                mask[index - width] = 2;
                stack.push(index - width);
            }
            if y + 1 < height && mask[index + width] == 1 {
                mask[index + width] = 2;
                stack.push(index + width);
            }
        }
        if area >= min_area {
            centers.push(Center {
                x: sum_x as f64 / area as f64,
                y: sum_y as f64 / area as f64,
            });
        }
    }
    let center_x = width as f64 / 2.0;
    let center_y = height as f64 / 2.0;
    centers.sort_by(|a, b| {
        let da = (a.x - center_x).powi(2) + (a.y - center_y).powi(2);
        let db = (b.x - center_x).powi(2) + (b.y - center_y).powi(2);
        da.total_cmp(&db)
    });
    centers.truncate(max_candidates);
    centers
}

struct Best {
    score: f64,
    template: &'static Template,
    left: i32,
    top: i32,
}

fn search(gray: &GrayFrame, centers: &[Center], radius: i32) -> Option<(CursorDetection, f64)> {
    let mut best: Option<Best> = None;
    for center in centers {
        for template in templates() {
            let base_left = (center.x - template.size as f64 / 2.0).round() as i32;
            let base_top = (center.y - template.size as f64 / 2.0).round() as i32;
            for oy in -radius..=radius {
                for ox in -radius..=radius {
                    let left = base_left + ox;
                    let top = base_top + oy;
                    let score = score_at(gray, template, left, top);
                    let better = best.as_ref().is_none_or(|current| score > current.score);
                    if better {
                        best = Some(Best {
                            score,
                            template,
                            left,
                            top,
                        });
                    }
                }
            }
        }
    }
    let mut best = best?;

    // Refine the winning template at single-pixel resolution.
    let winner = best.template;
    let winner_left = best.left;
    let winner_top = best.top;
    for oy in -2_i32..=2 {
        for ox in -2_i32..=2 {
            let left = winner_left + ox;
            let top = winner_top + oy;
            let score = score_at(gray, winner, left, top);
            if score > best.score {
                best = Best {
                    score,
                    template: winner,
                    left,
                    top,
                };
            }
        }
    }

    let (hotspot_x, hotspot_y) = hotspot(best.template.base);
    let size = best.template.size as f64;
    let detection = CursorDetection {
        x: (f64::from(best.left) + hotspot_x * size) / gray.width as f64,
        y: (f64::from(best.top) + hotspot_y * size) / gray.height as f64,
        shape: best.template.shape,
        confidence: best.score.max(0.0),
        scale: best.template.scale,
        hotspot_x,
        hotspot_y,
    };
    Some((detection, best.score))
}

/// Cheap whole-frame pass used only when there is no motion to propose candidates.
fn coarse_centers(gray: &GrayFrame) -> Vec<Center> {
    let step = 4_i32;
    let mut centers = Vec::new();
    for template in templates().iter().filter(|item| item.scale == 1.0) {
        let mut best = 0.25_f64;
        let mut best_center: Option<Center> = None;
        let mut top = 0_i32;
        while top + template.size as i32 <= gray.height as i32 {
            let mut left = 0_i32;
            while left + template.size as i32 <= gray.width as i32 {
                let score = score_at(gray, template, left, top);
                if score > best {
                    best = score;
                    best_center = Some(Center {
                        x: f64::from(left) + template.size as f64 / 2.0,
                        y: f64::from(top) + template.size as f64 / 2.0,
                    });
                }
                left += step;
            }
            top += step;
        }
        if let Some(center) = best_center {
            centers.push(center);
        }
    }
    centers
}

/// Finds the cursor in a frame.
///
/// `previous` is only used to propose candidates; pass [`None`] on the first frame.
#[must_use]
pub fn detect_cursor(
    frame: &Frame,
    previous: Option<&Frame>,
    options: CursorVisionOptions,
) -> Option<CursorDetection> {
    let current = to_gray(frame, options.max_width);
    if current.width < 32 || current.height < 32 {
        return None;
    }
    let previous_gray = previous.map(|previous| to_gray(previous, options.max_width));
    let mut centers = previous_gray
        .as_ref()
        .map(|previous| {
            component_centers(
                previous,
                &current,
                options.diff_threshold,
                options.min_area,
                options.max_candidates,
            )
        })
        .unwrap_or_default();
    if centers.is_empty() {
        centers = coarse_centers(&current);
    }
    let (detection, _) = search(&current, &centers, options.search_radius)?;
    (detection.confidence >= options.min_confidence).then_some(detection)
}

/// Frames a high-confidence detection may coast without a fresh match before the tracked
/// position is forgotten. At 60 fps that is ~0.75 s of erased-at-last-position cover.
const MAX_PERSIST_FRAMES: usize = 45;
/// Correlation floor for faintly re-matching at the last known position. Well below the
/// capture erase floor (0.8) but high enough that a nearby look-alike is not accepted on
/// position alone; the stationary coast below covers the remaining dips.
const REACQUIRE_CONFIDENCE: f64 = 0.55;

/// Stateful detector used by the cursor-vision worker.
#[derive(Clone, Debug, Default)]
pub struct CursorDetector {
    previous: Option<GrayFrame>,
    last: Option<CursorDetection>,
    max_width: usize,
    min_confidence: f64,
    misses: usize,
}

impl CursorDetector {
    /// Creates a detector tuned by `options`.
    #[must_use]
    pub fn new(options: CursorVisionOptions) -> Self {
        Self {
            previous: None,
            last: None,
            max_width: options.max_width,
            min_confidence: options.min_confidence,
            misses: 0,
        }
    }

    /// Runs detection on one frame, reusing the previous frame for motion candidates.
    pub fn detect(&mut self, frame: &Frame) -> Option<CursorDetection> {
        self.detect_rgba(&frame.data, frame.width, frame.height)
    }

    /// Runs detection on tightly packed RGBA bytes without taking ownership of the pixels.
    ///
    /// The Linux capture thread erases the burned-in native cursor from the very frame it
    /// detects it in, so it detects on the converted buffer in place instead of cloning it
    /// into a [`Frame`] for a side thread.
    pub fn detect_rgba(
        &mut self,
        data: &[u8],
        width: usize,
        height: usize,
    ) -> Option<CursorDetection> {
        let current = to_gray_rgba(data, width, height, self.max_width);
        if current.width < 32 || current.height < 32 {
            return None;
        }
        let motion_centers = match &self.previous {
            Some(previous) if previous.width == current.width => component_centers(
                previous,
                &current,
                DEFAULT_DIFF_THRESHOLD,
                DEFAULT_MIN_AREA,
                DEFAULT_MAX_CANDIDATES,
            ),
            _ => Vec::new(),
        };
        let last_center = self.last.map(|last| Center {
            x: last.x * current.width as f64,
            y: last.y * current.height as f64,
        });
        // A motion component whose centroid sits on the tracked position means the pixels
        // there changed locally (cursor moved away, or changed shape in place): coasting
        // would erase the wrong spot. Background churn elsewhere (a playing video) lands
        // its centroid far away and must not stop the coast.
        let motion_near_last = last_center.is_some_and(|last| {
            motion_centers.iter().any(|center| {
                (center.x - last.x).powi(2) + (center.y - last.y).powi(2)
                    <= (2.0 * DEFAULT_SEARCH_RADIUS as f64).powi(2)
            })
        });
        let mut centers = motion_centers;
        if let Some(last) = last_center {
            centers.push(last);
        }
        if centers.is_empty() {
            centers = coarse_centers(&current);
        }
        let found = search(&current, &centers, DEFAULT_SEARCH_RADIUS);
        let (work_width, work_height) = (current.width as f64, current.height as f64);
        self.previous = Some(current);
        let Some((detection, _)) = found else {
            return self.coast(motion_near_last);
        };
        if detection.confidence >= self.min_confidence {
            self.misses = 0;
            self.last = Some(detection);
            return Some(detection);
        }
        // Faint re-match at (essentially) the tracked spot: the cursor is still there, the
        // background just dropped its score under the erase floor for a frame or two.
        let near_last = last_center.is_some_and(|last| {
            let dx = detection.x * work_width - last.x;
            let dy = detection.y * work_height - last.y;
            dx * dx + dy * dy <= 6.0 * 6.0
        });
        if near_last && detection.confidence >= REACQUIRE_CONFIDENCE {
            self.misses = 0;
            self.last = Some(detection);
            return Some(detection);
        }
        self.coast(motion_near_last)
    }

    /// Returns the tracked position while the cursor appears stationary, so the capture
    /// thread keeps erasing there through a detection dip instead of flickering.
    fn coast(&mut self, motion_near_last: bool) -> Option<CursorDetection> {
        let last = self.last?;
        if motion_near_last || self.misses >= MAX_PERSIST_FRAMES {
            self.misses += 1;
            return None;
        }
        self.misses += 1;
        Some(last)
    }

    /// Forgets the previous frame and the last detection.
    pub fn reset(&mut self) {
        self.previous = None;
        self.last = None;
        self.misses = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank(width: usize, height: usize) -> Frame {
        Frame {
            data: vec![128; width * height * 4],
            width,
            height,
        }
    }

    fn background(width: usize, height: usize) -> Frame {
        let mut data = vec![0_u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let value = (45 + (x * 13 + y * 7) % 70) as u8;
                let index = (y * width + x) * 4;
                data[index] = value;
                data[index + 1] = value;
                data[index + 2] = value;
                data[index + 3] = 255;
            }
        }
        Frame {
            data,
            width,
            height,
        }
    }

    fn draw_mask(frame: &mut Frame, mask: &[u8], size: usize, left: usize, top: usize) {
        for y in 0..size {
            for x in 0..size {
                let value = mask[y * size + x];
                if value == 0 {
                    continue;
                }
                let index = ((top + y) * frame.width + left + x) * 4;
                frame.data[index] = value;
                frame.data[index + 1] = value;
                frame.data[index + 2] = value;
            }
        }
    }

    #[test]
    fn mask_is_white_for_fill_and_dark_for_outline() {
        let mask = build_cursor_mask(CursorShape::Arrow, 16);
        assert_eq!(mask.len(), 256);
        assert_eq!(mask[0], 25); // outline at the top-left
        assert_eq!(mask[33], 235); // fill just inside it
        assert_eq!(mask[15], 0); // empty corner beside the arrow tip
    }

    #[test]
    fn gray_conversion_downscales_to_the_working_width() {
        let frame = blank(2000, 1000);
        let gray = to_gray(&frame, 960);
        assert_eq!(gray.factor, 3);
        assert_eq!((gray.width, gray.height), (666, 333));
        assert!(gray.data.iter().all(|value| (*value - 128.0).abs() < 1e-3));
    }

    #[test]
    fn gray_conversion_rejects_empty_frames() {
        let gray = to_gray(
            &Frame {
                data: Vec::new(),
                width: 0,
                height: 0,
            },
            960,
        );
        assert_eq!(gray, GrayFrame::default());
    }

    #[test]
    fn flat_frames_never_detect_a_cursor() {
        let frame = blank(320, 240);
        assert_eq!(
            detect_cursor(&frame, None, CursorVisionOptions::default()),
            None
        );
        let mut detector = CursorDetector::new(CursorVisionOptions::default());
        assert_eq!(detector.detect(&frame), None);
    }

    #[test]
    fn tiny_frames_are_ignored() {
        let frame = blank(16, 16);
        assert_eq!(
            detect_cursor(&frame, None, CursorVisionOptions::default()),
            None
        );
    }

    #[test]
    fn detects_an_arrow_that_moved_between_frames() {
        const SIZE: usize = 16;
        let mask = build_cursor_mask(CursorShape::Arrow, SIZE);
        let mut previous = background(320, 180);
        draw_mask(&mut previous, &mask, SIZE, 90, 60);
        let mut current = background(320, 180);
        draw_mask(&mut current, &mask, SIZE, 100, 60);

        let detection = detect_cursor(&current, Some(&previous), CursorVisionOptions::default())
            .expect("arrow detection");
        assert_eq!(detection.shape, CursorShape::Arrow);
        assert!(
            detection.confidence > 0.8,
            "confidence {}",
            detection.confidence
        );
        assert!((detection.x * 320.0 - (100.0 + 0.04 * SIZE as f64)).abs() < 3.0);
        assert!((detection.y * 180.0 - (60.0 + 0.04 * SIZE as f64)).abs() < 3.0);
    }

    #[test]
    fn recognises_the_pointer_silhouette() {
        const SIZE: usize = 16;
        let mask = build_cursor_mask(CursorShape::Pointer, SIZE);
        let mut frame = background(320, 180);
        draw_mask(&mut frame, &mask, SIZE, 150, 40);

        let detection =
            detect_cursor(&frame, None, CursorVisionOptions::default()).expect("pointer detection");
        assert_eq!(detection.shape, CursorShape::Pointer);
        assert!(
            detection.confidence > 0.7,
            "confidence {}",
            detection.confidence
        );
    }

    /// The real Bibata-Modern-Ice `left_ptr` glyph at its nominal 24 px size (white fill,
    /// 2 px black outline, hotspot `(5, 1)`), classified from the installed Xcursor theme:
    /// `#` fill, `X` outline, `.` transparent.
    const BIBATA_24: [&str; 24] = [
        "........................",
        ".....XX.................",
        "....XXXXX...............",
        "....X##XXX..............",
        "...XX####XX.............",
        "...XX#####XX............",
        "...XX######XX...........",
        "...XX#######XX..........",
        "...XX########XXX........",
        "...XX#########XXX.......",
        "...XX##########XXX......",
        "...XX###########XXX.....",
        "...XX#############XX....",
        "...XX##############X....",
        "...XX##############XX...",
        "...XX##############X....",
        "...XX########XXXXXXX....",
        "...XX######XXXXXXXX.....",
        "...XX#####XX............",
        "....X####XX.............",
        "....XX##XX..............",
        ".....XXXX...............",
        "......XX................",
        "........................",
    ];

    fn draw_glyph_24(frame: &mut Frame, art: &[&str; 24], left: usize, top: usize) {
        for (row, line) in art.iter().enumerate() {
            for (col, pixel) in line.bytes().enumerate() {
                let value = match pixel {
                    b'#' => 255_u8,
                    b'X' => 0,
                    _ => continue,
                };
                let index = ((top + row) * frame.width + left + col) * 4;
                frame.data[index] = value;
                frame.data[index + 1] = value;
                frame.data[index + 2] = value;
                frame.data[index + 3] = 255;
            }
        }
    }

    fn bibata_frame() -> Frame {
        let mut frame = Frame {
            data: vec![0_u8; 1920 * 1080 * 4],
            width: 1920,
            height: 1080,
        };
        for pixel in frame.data.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[24, 18, 36, 255]);
        }
        frame
    }

    #[test]
    fn detects_the_installed_bibata_pointer_hand_at_capture_confidence() {
        // Regression for the niri flicker: over a link the cursor becomes the Bibata
        // pointing hand, whose thick outline the thin pointer template scored below the
        // 0.8 erase floor, so the hand survived in the recorded pixels (seen at ~15.5 s
        // in the newest take, intact over "Pull requests").
        let mut frame = bibata_frame();
        draw_glyph_24(&mut frame, &BIBATA_POINTER_24, 400, 240);
        let mut detector = CursorDetector::new(CursorVisionOptions {
            min_confidence: 0.8,
            ..CursorVisionOptions::default()
        });
        let detection = detector
            .detect_rgba(&frame.data, frame.width, frame.height)
            .expect("Bibata pointer detection");
        assert_eq!(detection.shape, CursorShape::Pointer);
        // Hotspot (10, 1) inside the 24 px glyph placed at (400, 240).
        assert!(
            (detection.x * 1920.0 - 410.0).abs() < 6.0,
            "x {}",
            detection.x * 1920.0
        );
        assert!(
            (detection.y * 1080.0 - 241.0).abs() < 6.0,
            "y {}",
            detection.y * 1080.0
        );
    }

    #[test]
    fn detects_the_installed_bibata_text_cursor_at_capture_confidence() {
        let mut frame = bibata_frame();
        draw_glyph_24(&mut frame, &BIBATA_TEXT_24, 400, 240);
        let mut detector = CursorDetector::new(CursorVisionOptions {
            min_confidence: 0.8,
            ..CursorVisionOptions::default()
        });
        let detection = detector
            .detect_rgba(&frame.data, frame.width, frame.height)
            .expect("Bibata text detection");
        assert_eq!(detection.shape, CursorShape::Text);
        assert!(
            (detection.x * 1920.0 - 412.0).abs() < 6.0,
            "x {}",
            detection.x * 1920.0
        );
        assert!(
            (detection.y * 1080.0 - 252.0).abs() < 6.0,
            "y {}",
            detection.y * 1080.0
        );
    }

    #[test]
    fn stationary_cursor_coasts_through_a_detection_dip() {
        // Frame 1: a crisp arrow on a patterned background (detected). Frame 2+: the
        // background churns (a playing video) and the arrow blends into it at the same
        // spot, dropping the template score under the floor — but no motion component
        // lands on the tracked spot, so the detector coasts at the last position instead
        // of flickering the native cursor back into the pixels.
        const SIZE: usize = 16;
        let mask = build_cursor_mask(CursorShape::Arrow, SIZE);
        let mut detector = CursorDetector::new(CursorVisionOptions {
            min_confidence: 0.8,
            ..CursorVisionOptions::default()
        });
        let mut first = background(320, 180);
        draw_mask(&mut first, &mask, SIZE, 80, 50);
        let tracked = detector.detect(&first).expect("initial detection");

        let mut degraded = background(320, 180);
        // Shift the background pattern so every background pixel changes between frames.
        for pixel in degraded.data.as_chunks_mut::<4>().0 {
            let shifted = pixel[0].wrapping_add(37);
            pixel.copy_from_slice(&[shifted, shifted, shifted, 255]);
        }
        for y in 0..SIZE {
            for x in 0..SIZE {
                let glyph = mask[y * SIZE + x];
                if glyph == 0 {
                    continue;
                }
                let index = ((50 + y) * degraded.width + 80 + x) * 4;
                let value = (u16::from(glyph) + 2 * u16::from(degraded.data[index])) / 3;
                degraded.data[index] = value as u8;
                degraded.data[index + 1] = value as u8;
                degraded.data[index + 2] = value as u8;
            }
        }
        let coasted = detector
            .detect(&degraded)
            .expect("stationary coast keeps the tracked position");
        assert!((coasted.x - tracked.x).abs() < 0.01);
        assert!((coasted.y - tracked.y).abs() < 0.01);
    }

    fn draw_bibata(frame: &mut Frame, left: usize, top: usize) {
        for (row, line) in BIBATA_24.iter().enumerate() {
            for (col, pixel) in line.bytes().enumerate() {
                let value = match pixel {
                    b'#' => 255_u8,
                    b'X' => 0,
                    _ => continue,
                };
                let index = ((top + row) * frame.width + left + col) * 4;
                frame.data[index] = value;
                frame.data[index + 1] = value;
                frame.data[index + 2] = value;
                frame.data[index + 3] = 255;
            }
        }
    }

    #[test]
    fn detects_the_installed_bibata_cursor_at_capture_confidence() {
        // Regression for the niri double cursor: the capture thread erases the native arrow
        // with a detector floored at 0.8 confidence, and the Bibata-Modern-Ice cursor this
        // machine actually runs (24 px, thick black outline) must clear that floor at real
        // capture size — 1920x1080 downscaled to the 960 px working frame, where the glyph
        // is 12 px and the thin-outline templates alone score it at only ~0.83. A dark
        // background matches the recorded desktop this was measured on.
        let mut frame = Frame {
            data: vec![0_u8; 1920 * 1080 * 4],
            width: 1920,
            height: 1080,
        };
        for pixel in frame.data.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[24, 18, 36, 255]);
        }
        draw_bibata(&mut frame, 400, 240);
        let mut detector = CursorDetector::new(CursorVisionOptions {
            min_confidence: 0.8,
            ..CursorVisionOptions::default()
        });
        let detection = detector
            .detect_rgba(&frame.data, frame.width, frame.height)
            .expect("Bibata arrow detection");
        // Hotspot (5, 1) inside the 24 px glyph placed at (400, 240).
        assert!(
            (detection.x * 1920.0 - 405.0).abs() < 6.0,
            "x {}",
            detection.x * 1920.0
        );
        assert!(
            (detection.y * 1080.0 - 241.0).abs() < 6.0,
            "y {}",
            detection.y * 1080.0
        );
        assert!(detection.confidence >= 0.8, "{}", detection.confidence);
    }

    #[test]
    fn stateful_detector_tracks_across_frames() {
        const SIZE: usize = 16;
        let mask = build_cursor_mask(CursorShape::Arrow, SIZE);
        let mut detector = CursorDetector::new(CursorVisionOptions::default());

        let mut first = background(320, 180);
        draw_mask(&mut first, &mask, SIZE, 80, 50);
        assert!(detector.detect(&first).is_some());

        let mut second = background(320, 180);
        draw_mask(&mut second, &mask, SIZE, 120, 50);
        let detection = detector.detect(&second).expect("tracked detection");
        assert!((detection.x * 320.0 - 120.6).abs() < 1.0);
    }
}
