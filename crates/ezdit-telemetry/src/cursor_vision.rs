//! Cursor vision fallback.
//!
//! When the screen is recorded with the pointer baked into the frames (embedded portal
//! cursor mode, where no cursor metadata exists) this module finds it: frame differencing
//! proposes candidate regions, then a
//! template bank is matched at several scales with normalized cross-correlation. The bank always
//! contains the built-in arrow/pointer/I-beam silhouettes, and the Linux capture thread can add
//! every shape from the active Xcursor theme ([`TemplateBank`]) so resize arrows, the move cross,
//! `not-allowed`, busy/progress clocks and the rest are detected and erased too — not just the
//! default arrow. The input is a downscaled grayscale frame; the caller runs this on a worker
//! thread, never on the render thread.
//!
//! The detector is deliberately conservative. On unfamiliar cursor themes it returns fewer samples
//! rather than wrong ones; relative-delta fusion can coast between measurements.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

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
#[derive(Clone, Debug, PartialEq)]
pub struct CursorDetection {
    /// Normalized `(0..=1)` position of the cursor hotspot in the full frame.
    pub x: f64,
    /// Normalized `(0..=1)` position of the cursor hotspot in the full frame.
    pub y: f64,
    /// Classified shape. Resize/move/busy shapes the core enum cannot name collapse to
    /// [`CursorShape::Other`]; use `template_name` for the exact theme shape.
    pub shape: CursorShape,
    /// Template correlation confidence in `0..=1`.
    pub confidence: f64,
    /// Matched template scale relative to the 16 px base sprite.
    pub scale: f64,
    /// Hotspot x as a fraction of the matched template sprite.
    pub hotspot_x: f64,
    /// Hotspot y as a fraction of the matched template sprite.
    pub hotspot_y: f64,
    /// Canonical Xcursor/X11 name of the matched template (e.g. `sb_h_double_arrow`,
    /// `xterm`, `hand2`), or the built-in silhouette name for fallback templates.
    pub template_name: String,
    /// Index into the detector's [`TemplateBank`] when the match came from a loaded
    /// theme image; `None` for the built-in silhouettes. Pairs with
    /// [`CursorDetector::erasure_mask`] for exact-mask erasure.
    pub bank_index: Option<u32>,
    /// Matched template width in working-frame pixels.
    pub width_px: f64,
    /// Matched template height in working-frame pixels.
    pub height_px: f64,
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

/// Xcursor/CSS cursor names in load priority order: the canonical alias of each
/// symlinked group comes first, so deduplication keeps e.g. `left_ptr` over
/// `default`/`arrow` and `xterm` over `text`/`ibeam`. The Linux capture loader feeds
/// files in this order (then scans the theme directory for anything else).
pub const CURSOR_NAME_PRIORITY: &[&str] = &[
    "left_ptr",
    "default",
    "arrow",
    "top_left_arrow",
    "xterm",
    "text",
    "ibeam",
    "vertical-text",
    "hand2",
    "pointer",
    "pointing_hand",
    "link",
    "grab",
    "hand1",
    "openhand",
    "grabbing",
    "closedhand",
    "sb_h_double_arrow",
    "ew-resize",
    "col-resize",
    "h_double_arrow",
    "size_hor",
    "size-hor",
    "split_h",
    "sb_v_double_arrow",
    "ns-resize",
    "row-resize",
    "size_ver",
    "size-ver",
    "split_v",
    "v_double_arrow",
    "double_arrow",
    "bd_double_arrow",
    "nwse-resize",
    "size_fdiag",
    "fd_double_arrow",
    "nesw-resize",
    "size_bdiag",
    "move",
    "fleur",
    "all-scroll",
    "size_all",
    "crosshair",
    "cross",
    "plus",
    "cell",
    "not-allowed",
    "crossed_circle",
    "circle",
    "forbidden",
    "wait",
    "watch",
    "progress",
    "left_ptr_watch",
    "n-resize",
    "s-resize",
    "e-resize",
    "w-resize",
    "ne-resize",
    "nw-resize",
    "se-resize",
    "sw-resize",
    "top_side",
    "bottom_side",
    "left_side",
    "right_side",
    "sb_left_arrow",
    "sb_right_arrow",
    "sb_up_arrow",
    "sb_down_arrow",
    "help",
    "question_arrow",
    "left_ptr_help",
    "whats_this",
    "zoom-in",
    "zoom-out",
    "context-menu",
    "copy",
    "dnd-copy",
    "alias",
    "dnd-link",
    "no-drop",
    "dnd_no_drop",
    "vertical_resize",
    "horizontal_resize",
];

/// One decoded Xcursor image (a single nominal size, first animation frame).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XcursorImage {
    /// Canonical cursor name this image was loaded under.
    pub name: String,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Hotspot x in image pixels.
    pub xhot: u32,
    /// Hotspot y in image pixels.
    pub yhot: u32,
    /// Straight RGBA8 pixels, `width * height * 4` long.
    pub pixels_rgba: Vec<u8>,
}

impl XcursorImage {
    /// Hotspot as fractions of the image width/height.
    #[must_use]
    pub fn hotspot(&self) -> (f64, f64) {
        (
            if self.width > 0 {
                f64::from(self.xhot) / f64::from(self.width)
            } else {
                0.0
            },
            if self.height > 0 {
                f64::from(self.yhot) / f64::from(self.height)
            } else {
                0.0
            },
        )
    }

    /// FNV-1a content hash over dimensions, hotspot and pixels. Symlinked aliases
    /// (`left_ptr`/`default`/`arrow`) share one hash and collapse to one template.
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |value: u64| {
            hash ^= value;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(u64::from(self.width));
        mix(u64::from(self.height));
        mix(u64::from(self.xhot));
        mix(u64::from(self.yhot));
        for &byte in &self.pixels_rgba {
            mix(u64::from(byte));
        }
        hash
    }
}

/// Classifies an Xcursor/CSS cursor name into the coarse core shape enum. Resize,
/// move, busy and forbidden shapes have no core variant and report
/// [`CursorShape::Other`]; their exact identity survives in the template name.
#[must_use]
pub fn classify_cursor_name(name: &str) -> CursorShape {
    match name {
        "left_ptr" | "default" | "arrow" | "top_left_arrow" => CursorShape::Arrow,
        "hand2" | "pointer" | "pointing_hand" | "link" => CursorShape::Pointer,
        "xterm" | "text" | "ibeam" => CursorShape::Text,
        "grab" | "hand1" | "openhand" => CursorShape::Grab,
        "grabbing" | "closedhand" => CursorShape::Grabbing,
        "crosshair" | "cross" | "plus" | "cell" | "tcross" => CursorShape::Crosshair,
        _ => CursorShape::Other,
    }
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parses one Xcursor file, picking the image whose nominal size is closest to
/// `preferred_size` (first frame wins for animated cursors). Returns `None` for
/// anything that is not a well-formed Xcursor file; never panics on bad input.
#[must_use]
pub fn parse_xcursor(name: &str, bytes: &[u8], preferred_size: u32) -> Option<XcursorImage> {
    // Header: magic "Xcur", header size, version, TOC count.
    if bytes.get(0..4)? != b"Xcur" {
        return None;
    }
    let header_size = read_u32(bytes, 4)? as usize;
    let toc_count = read_u32(bytes, 12)? as usize;
    if header_size < 16 || toc_count == 0 || toc_count > 4096 {
        return None;
    }
    let mut best: Option<(u32, u32, u32, u32, u32, usize)> = None;
    for index in 0..toc_count {
        let entry = header_size + index * 12;
        let chunk_type = read_u32(bytes, entry)?;
        let nominal = read_u32(bytes, entry + 4)?;
        let position = read_u32(bytes, entry + 8)? as usize;
        if chunk_type != 0xfffd_0002 {
            continue;
        }
        let chunk_header = read_u32(bytes, position)? as usize;
        if chunk_header < 36 {
            continue;
        }
        let width = read_u32(bytes, position + 16)?;
        let height = read_u32(bytes, position + 20)?;
        let xhot = read_u32(bytes, position + 24)?;
        let yhot = read_u32(bytes, position + 28)?;
        if width == 0 || height == 0 || width > 512 || height > 512 {
            continue;
        }
        let pixels_at = position + chunk_header;
        if bytes.len() < pixels_at + (width as usize) * (height as usize) * 4 {
            continue;
        }
        let distance = nominal.abs_diff(preferred_size.max(1));
        let better = best.is_none_or(|(best_distance, ..)| distance < best_distance);
        if better {
            best = Some((distance, width, height, xhot, yhot, pixels_at));
        }
    }
    let (_, width, height, xhot, yhot, pixels_at) = best?;
    let count = (width as usize) * (height as usize);
    let mut pixels_rgba = Vec::with_capacity(count * 4);
    for index in 0..count {
        let pixel = read_u32(bytes, pixels_at + index * 4)?;
        // Xcursor stores ARGB in a little-endian u32: bytes B, G, R, A.
        pixels_rgba.push(((pixel >> 16) & 0xff) as u8);
        pixels_rgba.push(((pixel >> 8) & 0xff) as u8);
        pixels_rgba.push((pixel & 0xff) as u8);
        pixels_rgba.push(((pixel >> 24) & 0xff) as u8);
    }
    Some(XcursorImage {
        name: name.to_owned(),
        width,
        height,
        xhot: xhot.min(width - 1),
        yhot: yhot.min(height - 1),
        pixels_rgba,
    })
}

/// A deduplicated bank of theme cursor images. Aliases with identical pixels
/// (the bulk of a theme's `cursors/` symlinks) collapse to a single entry under
/// the first — highest priority — name they were loaded with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TemplateBank {
    images: Vec<XcursorImage>,
}

impl TemplateBank {
    /// Builds a bank from already-parsed images, deduplicating by pixel hash.
    #[must_use]
    pub fn from_images(images: Vec<XcursorImage>) -> Self {
        let mut seen = HashSet::new();
        let mut unique = Vec::new();
        for image in images {
            if seen.insert(image.content_hash()) {
                unique.push(image);
            }
        }
        Self { images: unique }
    }

    /// Parses `(name, bytes)` Xcursor files at `preferred_size` and deduplicates
    /// them by pixel content. Unparseable entries are skipped.
    #[must_use]
    pub fn from_files(
        files: impl IntoIterator<Item = (String, Vec<u8>)>,
        preferred_size: u32,
    ) -> Self {
        Self::from_images(
            files
                .into_iter()
                .filter_map(|(name, bytes)| parse_xcursor(&name, &bytes, preferred_size))
                .collect(),
        )
    }

    /// Number of unique cursor shapes in the bank.
    #[must_use]
    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// Whether the bank holds no shapes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Canonical names of the unique shapes, in bank order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.images
            .iter()
            .map(|image| image.name.as_str())
            .collect()
    }

    /// The image at `index`, if any.
    #[must_use]
    pub fn image(&self, index: usize) -> Option<&XcursorImage> {
        self.images.get(index)
    }

    /// Exact erasure mask for shape `index` resized to `width`×`height`: 255 where
    /// the theme glyph's area-averaged alpha is visible (>= 48), else 0. The soft
    /// drop shadow most themes bake in (alpha < 48) stays out of the mask; the
    /// capture-side dilation covers the anti-aliased fringe.
    #[must_use]
    pub fn mask(&self, index: usize, width: usize, height: usize) -> Vec<u8> {
        let Some(image) = self.images.get(index) else {
            return Vec::new();
        };
        resize_image_alpha(image, width, height)
    }

    /// Classifies a cursor bitmap (straight RGBA8, as sent in `SPA_META_Cursor`
    /// after channel conversion) against this bank: both the bitmap and every
    /// bank image are squashed to a 16×16 opaque-luma grid and compared by
    /// mean squared error over the union of opaque cells. Returns the best
    /// bank name and that error, or `None` when the bank is empty, the bitmap
    /// is degenerate, or the best match is too poor to name confidently.
    /// Squashing both sides equally keeps wide resize glyphs comparable.
    #[must_use]
    pub fn classify_rgba(&self, rgba: &[u8], width: u32, height: u32) -> Option<(String, f64)> {
        if self.images.is_empty() || width == 0 || height == 0 {
            return None;
        }
        if rgba.len() < width as usize * height as usize * 4 {
            return None;
        }
        let bitmap = XcursorImage {
            name: String::new(),
            width,
            height,
            xhot: 0,
            yhot: 0,
            pixels_rgba: rgba.to_vec(),
        };
        let (mine, mine_coords) = image_grid(&bitmap, 16, 16);
        if mine_coords.len() / 2 < 16 {
            return None;
        }
        let mine_opaque: std::collections::HashSet<usize> = mine_coords
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| pair[1] as usize * 16 + pair[0] as usize)
            .collect();
        let mut best: Option<(String, f64)> = None;
        for image in &self.images {
            let (values, coords) = image_grid(image, 16, 16);
            if coords.len() / 2 < 16 {
                continue;
            }
            let theirs: std::collections::HashSet<usize> = coords
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| pair[1] as usize * 16 + pair[0] as usize)
                .collect();
            let union = mine_opaque.union(&theirs).count().max(1) as f64;
            let mut error = 0.0_f64;
            for cell in mine_opaque.union(&theirs) {
                let diff = f64::from(mine[*cell]) - f64::from(values[*cell]);
                error += diff * diff;
            }
            error /= union;
            if best.as_ref().is_none_or(|(_, score)| error < *score) {
                best = Some((image.name.clone(), error));
            }
        }
        // A same-shape bitmap at a different render size scores in the low
        // hundreds; unrelated glyphs are in the thousands. 2500 (~50 luma RMS)
        // is a generous ceiling that still rejects non-matches.
        best.filter(|(_, error)| *error <= 2500.0)
    }
}

/// Area-averages an image's alpha into a `width`×`height` 0/255 mask.
fn resize_image_alpha(image: &XcursorImage, width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0_u8; width * height];
    if width == 0 || height == 0 || image.width == 0 || image.height == 0 {
        return out;
    }
    let (sw, sh) = (image.width as usize, image.height as usize);
    for y in 0..height {
        let src_y0 = y * sh / height;
        let src_y1 = ((y + 1) * sh).div_ceil(height).max(src_y0 + 1).min(sh);
        for x in 0..width {
            let src_x0 = x * sw / width;
            let src_x1 = ((x + 1) * sw).div_ceil(width).max(src_x0 + 1).min(sw);
            let mut alpha_sum = 0_u64;
            let mut cells = 0_u64;
            for sy in src_y0..src_y1 {
                for sx in src_x0..src_x1 {
                    let alpha = image
                        .pixels_rgba
                        .get((sy * sw + sx) * 4 + 3)
                        .copied()
                        .unwrap_or(0);
                    alpha_sum += u64::from(alpha);
                    cells += 1;
                }
            }
            if cells > 0 && alpha_sum / cells >= 48 {
                out[y * width + x] = 255;
            }
        }
    }
    out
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

#[derive(Clone, Debug)]
struct Template {
    shape: CursorShape,
    /// Canonical template name (`left_ptr`, `sb_h_double_arrow`, `bibata-arrow`, …).
    name: String,
    width: usize,
    height: usize,
    scale: f64,
    values: Vec<f32>,
    coords: Vec<i32>,
    sum: f64,
    sum_sq: f64,
    /// Evenly strided subset of `coords` for the coarse pre-NCC reject.
    sub_coords: Vec<i32>,
    sub_sum: f64,
    sub_sum_sq: f64,
    hotspot_x: f64,
    hotspot_y: f64,
    /// Index into the loaded [`TemplateBank`]; `None` for built-in silhouettes.
    bank_index: Option<usize>,
    /// Default-arrow templates are tried right after the last-matched shape.
    is_default_arrow: bool,
}

/// Builds a template from a `width`×`height` values grid + opaque coords, filling
/// the subset statistics the coarse reject needs.
#[allow(clippy::too_many_arguments)]
fn finish_template(
    shape: CursorShape,
    name: String,
    width: usize,
    height: usize,
    scale: f64,
    values: Vec<f32>,
    coords: Vec<i32>,
    hotspot_x: f64,
    hotspot_y: f64,
    bank_index: Option<usize>,
    is_default_arrow: bool,
) -> Template {
    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    for pair in coords.as_chunks::<2>().0 {
        let value = f64::from(values[pair[1] as usize * width + pair[0] as usize]);
        sum += value;
        sum_sq += value * value;
    }
    let stride = (coords.len() / 2 / 16).max(1);
    let mut sub_coords = Vec::new();
    let mut sub_sum = 0.0_f64;
    let mut sub_sum_sq = 0.0_f64;
    for (index, pair) in coords.as_chunks::<2>().0.iter().enumerate() {
        if index % stride != 0 {
            continue;
        }
        sub_coords.push(pair[0]);
        sub_coords.push(pair[1]);
        let value = f64::from(values[pair[1] as usize * width + pair[0] as usize]);
        sub_sum += value;
        sub_sum_sq += value * value;
    }
    Template {
        shape,
        name,
        width,
        height,
        scale,
        values,
        coords,
        sum,
        sum_sq,
        sub_coords,
        sub_sum,
        sub_sum_sq,
        hotspot_x,
        hotspot_y,
        bank_index,
        is_default_arrow,
    }
}

fn build_template(shape: CursorShape, base: BaseShape, scale: f64) -> Template {
    let size = ((16.0 * scale).round() as usize).max(8);
    let mut values = vec![0.0_f32; size * size];
    let mut coords = Vec::new();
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
        }
    }
    let (hx, hy) = hotspot(base);
    finish_template(
        shape,
        base.to_owned(),
        size,
        size,
        scale,
        values,
        coords,
        hx,
        hy,
        None,
        matches!(base, "arrow" | "bibata-arrow"),
    )
}

/// Area-averages an image's opaque luma into a `width`×`height` grid (a cell
/// counts when at least a third of its source block is opaque), returning the
/// grid values plus the opaque cell coordinates.
fn image_grid(image: &XcursorImage, width: usize, height: usize) -> (Vec<f32>, Vec<i32>) {
    let (sw, sh) = (image.width as usize, image.height as usize);
    let mut values = vec![0.0_f32; width * height];
    let mut coords = Vec::new();
    for y in 0..height {
        let src_y0 = y * sh / height;
        let src_y1 = ((y + 1) * sh).div_ceil(height).max(src_y0 + 1).min(sh);
        for x in 0..width {
            let src_x0 = x * sw / width;
            let src_x1 = ((x + 1) * sw).div_ceil(width).max(src_x0 + 1).min(sw);
            let mut luma_sum = 0.0_f64;
            let mut opaque = 0_usize;
            let mut cells = 0_usize;
            for sy in src_y0..src_y1 {
                for sx in src_x0..src_x1 {
                    cells += 1;
                    let at = (sy * sw + sx) * 4;
                    let alpha = image.pixels_rgba.get(at + 3).copied().unwrap_or(0);
                    if alpha < 64 {
                        continue;
                    }
                    let r = f64::from(image.pixels_rgba.get(at).copied().unwrap_or(0));
                    let g = f64::from(image.pixels_rgba.get(at + 1).copied().unwrap_or(0));
                    let b = f64::from(image.pixels_rgba.get(at + 2).copied().unwrap_or(0));
                    luma_sum += 0.299 * r + 0.587 * g + 0.114 * b;
                    opaque += 1;
                }
            }
            if cells == 0 || opaque * 3 < cells {
                continue;
            }
            values[y * width + x] = (luma_sum / opaque as f64) as f32;
            coords.push(x as i32);
            coords.push(y as i32);
        }
    }
    (values, coords)
}

/// Builds scaled matcher templates from one loaded theme image. The image is
/// area-averaged into the template grid the same way the capture working frame
/// averages blocks (opaque pixels only, at least a third of each block), so a
/// 2 px stem lands as mid-gray in both and still correlates. Aspect ratio and
/// the theme hotspot are preserved; templates with almost no opaque pixels
/// (a thin glyph downscaled past legibility) are dropped.
fn build_templates_from_image(image: &XcursorImage, bank_index: usize) -> Vec<Template> {
    if image.width == 0
        || image.height == 0
        || image.pixels_rgba.len() < image.width as usize * image.height as usize * 4
    {
        return Vec::new();
    }
    let (sw, sh) = (image.width as usize, image.height as usize);
    let longest = sw.max(sh) as f64;
    let (hx, hy) = image.hotspot();
    let shape = classify_cursor_name(&image.name);
    let is_default_arrow = shape == CursorShape::Arrow;
    let mut out = Vec::new();
    for scale in BANK_SCALES {
        let width = (((16.0 * scale) * sw as f64 / longest).round() as usize).max(4);
        let height = (((16.0 * scale) * sh as f64 / longest).round() as usize).max(4);
        let (values, coords) = image_grid(image, width, height);
        // Templates with only a handful of opaque cells correlate spuriously
        // against UI texture; the smallest real glyph (a resize stem) still
        // has well over 16 cells at scale 0.75.
        if coords.len() / 2 < 16 {
            continue;
        }
        out.push(finish_template(
            shape,
            image.name.clone(),
            width,
            height,
            scale,
            values,
            coords,
            hx,
            hy,
            Some(bank_index),
            is_default_arrow,
        ));
    }
    out
}

/// Template scales for loaded theme shapes, relative to the 16 px base sprite
/// (so `scale × 16 × factor` stays the full-resolution glyph size). There is
/// deliberately no 0.5 entry: at the 960 px working width an 8 px template
/// matches UI corner brackets and scrollbar arrows (`ll_angle`, `top_tee`,
/// `down-arrow` in Bibata) at 0.84+ — above the 0.8 capture floor — and those
/// false locks poisoned the track (and the inline erase) in the 01:39 take
/// after an initial correct lock. The real 24 px glyph at 1920 px capture is
/// 12 px in the working frame, i.e. scale 0.75.
const BANK_SCALES: [f64; 3] = [0.75, 1.0, 1.6];

fn build_template_24(
    shape: CursorShape,
    base: BaseShape,
    art24: &[&str; 24],
    scale: f64,
) -> Template {
    let size = ((16.0 * scale).round() as usize).max(8);
    let mut values = vec![0.0_f32; size * size];
    let mut coords = Vec::new();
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
        }
    }
    let (hx, hy) = hotspot(base);
    finish_template(
        shape,
        base.to_owned(),
        size,
        size,
        scale,
        values,
        coords,
        hx,
        hy,
        None,
        matches!(base, "arrow" | "bibata-arrow"),
    )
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

/// Loaded theme templates (exact glyphs win ties over the generic built-ins)
/// plus the built-in silhouettes as fallback, at [`BANK_SCALES`] for the bank.
fn templates_with_bank(bank: Option<&TemplateBank>) -> Vec<Template> {
    let mut all = Vec::new();
    if let Some(bank) = bank {
        for (index, image) in bank.images.iter().enumerate() {
            all.extend(build_templates_from_image(image, index));
        }
    }
    all.extend(templates().iter().cloned());
    all
}

/// Search order for one frame: the last matched template first (the common case
/// is the same shape persisting across frames), then the default-arrow
/// templates, then the rest of the bank in priority order. Returns the order
/// plus how many leading entries form the priority phase.
fn template_order(templates: &[Template], last: Option<usize>) -> (Vec<usize>, usize) {
    let mut order = Vec::with_capacity(templates.len());
    let mut seen = vec![false; templates.len()];
    let push = |index: usize, order: &mut Vec<usize>, seen: &mut [bool]| {
        if index < templates.len() && !seen[index] {
            seen[index] = true;
            order.push(index);
        }
    };
    if let Some(last) = last {
        push(last, &mut order, &mut seen);
    }
    for (index, template) in templates.iter().enumerate() {
        if template.is_default_arrow {
            push(index, &mut order, &mut seen);
        }
    }
    let priority = order.len();
    for index in 0..templates.len() {
        push(index, &mut order, &mut seen);
    }
    (order, priority)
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
    if left < 0
        || top < 0
        || left + template.width as i32 > gray.width as i32
        || top + template.height as i32 > gray.height as i32
    {
        return -1.0;
    }
    ncc_over(
        gray,
        template,
        left,
        top,
        &template.coords,
        template.sum,
        template.sum_sq,
    )
}

/// Normalized cross-correlation over an arbitrary coordinate subset of a template.
fn ncc_over(
    gray: &GrayFrame,
    template: &Template,
    left: i32,
    top: i32,
    coords: &[i32],
    template_sum: f64,
    template_sum_sq: f64,
) -> f64 {
    let count = (coords.len() / 2) as f64;
    if count < 2.0 {
        return -1.0;
    }
    let mut frame_sum = 0.0_f64;
    let mut frame_sum_sq = 0.0_f64;
    let mut dot = 0.0_f64;
    let mut index = 0;
    while index + 1 < coords.len() {
        let tx = coords[index];
        let ty = coords[index + 1];
        index += 2;
        let value = f64::from(gray.data[(top + ty) as usize * gray.width + (left + tx) as usize]);
        frame_sum += value;
        frame_sum_sq += value * value;
        dot += value * f64::from(template.values[ty as usize * template.width + tx as usize]);
    }
    let frame_var = count * frame_sum_sq - frame_sum * frame_sum;
    let template_var = count * template_sum_sq - template_sum * template_sum;
    if frame_var <= 1e-6 || template_var <= 1e-6 {
        return -1.0;
    }
    (count * dot - frame_sum * template_sum) / (frame_var * template_var).sqrt()
}

/// Coarse subset correlation used to reject non-matching shapes in microseconds:
/// ~16 evenly spread opaque pixels instead of the full glyph. The threshold is
/// deliberately loose — a true match scores near its full NCC on any spread
/// subset, while a wrong shape (or plain UI texture) rarely clears 0.35.
const COARSE_REJECT: f64 = 0.35;

fn passes_coarse(gray: &GrayFrame, template: &Template, left: i32, top: i32) -> bool {
    if left < 0
        || top < 0
        || left + template.width as i32 > gray.width as i32
        || top + template.height as i32 > gray.height as i32
    {
        return false;
    }
    // Degenerate subsets (flat template rows) cannot reject; let full NCC judge.
    let sub_var =
        template.sub_coords.len() as f64 / 2.0 * template.sub_sum_sq - template.sub_sum.powf(2.0);
    if sub_var <= 1e-6 {
        return true;
    }
    ncc_over(
        gray,
        template,
        left,
        top,
        &template.sub_coords,
        template.sub_sum,
        template.sub_sum_sq,
    ) >= COARSE_REJECT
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
    let mut sized: Vec<(usize, Center)> = Vec::new();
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
            sized.push((
                area,
                Center {
                    x: sum_x as f64 / area as f64,
                    y: sum_y as f64 / area as f64,
                },
            ));
        }
    }
    // Largest component first: a moving cursor sweeps a glyph-sized component,
    // while a ticking clock or REC timer produces tiny ones. (The previous
    // nearest-to-frame-centre order let those tiny churn components crowd the
    // real cursor out of the truncated candidate list.)
    let center_x = width as f64 / 2.0;
    let center_y = height as f64 / 2.0;
    sized.sort_by(|(area_a, a), (area_b, b)| {
        area_b.cmp(area_a).then_with(|| {
            let da = (a.x - center_x).powi(2) + (a.y - center_y).powi(2);
            let db = (b.x - center_x).powi(2) + (b.y - center_y).powi(2);
            da.total_cmp(&db)
        })
    });
    sized.truncate(max_candidates);
    sized.into_iter().map(|(_, center)| center).collect()
}

struct Best {
    score: f64,
    template_index: usize,
    left: i32,
    top: i32,
}

/// Score at/above which the priority phase (last-matched shape, then default
/// arrow) stops early — the common persisting-shape case. A non-priority
/// template needs [`NEAR_PERFECT`] to stop the scan: look-alike shapes reach
/// ~0.9 on each other's glyphs (move vs horizontal resize), and erasing with
/// the wrong exact mask would leave arrowheads behind.
const EARLY_ACCEPT: f64 = 0.85;
const NEAR_PERFECT: f64 = 0.98;

/// Searches `order` (last-matched, then default arrow, then the rest of the
/// bank). Priority-phase templates scan every offset with full NCC; the rest
/// scan at step 2 behind the coarse subset reject, then refine. Returns the
/// detection, its score and the winning template index.
fn search(
    gray: &GrayFrame,
    centers: &[Center],
    radius: i32,
    templates: &[Template],
    order: &[usize],
    priority_count: usize,
) -> Option<(CursorDetection, f64, usize)> {
    let mut best: Option<Best> = None;
    for (position, &template_index) in order.iter().enumerate() {
        let template = &templates[template_index];
        let priority = position < priority_count;
        let step: i32 = if priority { 1 } else { 2 };
        for center in centers {
            let base_left = (center.x - template.width as f64 / 2.0).round() as i32;
            let base_top = (center.y - template.height as f64 / 2.0).round() as i32;
            let mut oy = -radius;
            while oy <= radius {
                let mut ox = -radius;
                while ox <= radius {
                    let left = base_left + ox;
                    let top = base_top + oy;
                    if priority || passes_coarse(gray, template, left, top) {
                        let score = score_at(gray, template, left, top);
                        let better = best.as_ref().is_none_or(|current| score > current.score);
                        if better {
                            best = Some(Best {
                                score,
                                template_index,
                                left,
                                top,
                            });
                        }
                    }
                    ox += step;
                }
                oy += step;
            }
        }
        // The priority phase is short (last shape + arrows): a strong hit there
        // ends the search without scoring the whole bank. Elsewhere only a
        // near-perfect hit stops early (see EARLY_ACCEPT).
        let score = best
            .as_ref()
            .map_or(f64::NEG_INFINITY, |current| current.score);
        if score >= NEAR_PERFECT || (position + 1 == priority_count && score >= EARLY_ACCEPT) {
            break;
        }
    }
    let mut best = best?;

    // Refine the winning template at single-pixel resolution.
    let winner_index = best.template_index;
    let winner = &templates[winner_index];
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
                    template_index: winner_index,
                    left,
                    top,
                };
            }
        }
    }

    let template = &templates[best.template_index];
    let detection = CursorDetection {
        x: (f64::from(best.left) + template.hotspot_x * template.width as f64) / gray.width as f64,
        y: (f64::from(best.top) + template.hotspot_y * template.height as f64) / gray.height as f64,
        shape: template.shape,
        confidence: best.score.max(0.0),
        scale: template.scale,
        hotspot_x: template.hotspot_x,
        hotspot_y: template.hotspot_y,
        template_name: template.name.clone(),
        bank_index: template.bank_index.map(|index| index as u32),
        width_px: template.width as f64,
        height_px: template.height as f64,
    };
    Some((detection, best.score, best.template_index))
}

/// Cheap whole-frame pass used only when there is no motion to propose candidates.
/// Scans the built-in silhouettes plus the bank's priority shapes (arrow, text,
/// hands, crosshair, move, resize) with the coarse subset score; the full search
/// then scores every template around the proposed centers.
fn coarse_centers(gray: &GrayFrame, templates: &[Template]) -> Vec<Center> {
    const PRIORITY_NAMES: &[&str] = &[
        "left_ptr",
        "default",
        "arrow",
        "bibata-arrow",
        "xterm",
        "text",
        "hand2",
        "pointer",
        "grab",
        "hand1",
        "grabbing",
        "crosshair",
        "move",
        "sb_h_double_arrow",
        "sb_v_double_arrow",
        "ew-resize",
        "ns-resize",
        "not-allowed",
        "wait",
        "progress",
    ];
    let step = 4_i32;
    let mut centers = Vec::new();
    for template in templates.iter().filter(|item| {
        item.scale == 1.0
            && (item.bank_index.is_none() || PRIORITY_NAMES.contains(&item.name.as_str()))
    }) {
        let mut best = 0.25_f64;
        let mut best_center: Option<Center> = None;
        let mut top = 0_i32;
        while top + template.height as i32 <= gray.height as i32 {
            let mut left = 0_i32;
            while left + template.width as i32 <= gray.width as i32 {
                let score = ncc_over(
                    gray,
                    template,
                    left,
                    top,
                    &template.sub_coords,
                    template.sub_sum,
                    template.sub_sum_sq,
                );
                if score > best {
                    best = score;
                    best_center = Some(Center {
                        x: f64::from(left) + template.width as f64 / 2.0,
                        y: f64::from(top) + template.height as f64 / 2.0,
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
    // Templates that agree on the spot propose near-identical centers; keep one
    // per neighbourhood so the full search stays cheap on the first frame.
    let mut unique: Vec<Center> = Vec::new();
    for center in centers {
        let duplicate = unique
            .iter()
            .any(|kept| (kept.x - center.x).powi(2) + (kept.y - center.y).powi(2) <= 36.0);
        if !duplicate {
            unique.push(center);
        }
        if unique.len() >= 12 {
            break;
        }
    }
    unique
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
    let builtin = templates();
    if centers.is_empty() {
        centers = coarse_centers(&current, builtin);
    }
    let (order, priority_count) = template_order(builtin, None);
    let (detection, _, _) = search(
        &current,
        &centers,
        options.search_radius,
        builtin,
        &order,
        priority_count,
    )?;
    (detection.confidence >= options.min_confidence).then_some(detection)
}

/// Frames a high-confidence detection may coast without a fresh match before the tracked
/// position is forgotten. At 60 fps that is ~0.75 s of erased-at-last-position cover.
const MAX_PERSIST_FRAMES: usize = 45;
/// Correlation floor for faintly re-matching at the last known position. Well below the
/// capture erase floor (0.8) but high enough that a nearby look-alike is not accepted on
/// position alone; the stationary coast below covers the remaining dips.
const REACQUIRE_CONFIDENCE: f64 = 0.55;
/// Acceptance floor for theme-bank matches (see `detect_rgba`).
const BANK_ACCEPT_FLOOR: f64 = 0.87;

/// Stateful detector used by the cursor-vision worker.
#[derive(Clone, Debug)]
pub struct CursorDetector {
    previous: Option<GrayFrame>,
    last: Option<CursorDetection>,
    max_width: usize,
    min_confidence: f64,
    misses: usize,
    bank: Option<Arc<TemplateBank>>,
    templates: Arc<Vec<Template>>,
    /// Index into `templates` of the last accepted match; tried first next frame.
    last_template: Option<usize>,
}

impl Default for CursorDetector {
    fn default() -> Self {
        Self::new(CursorVisionOptions::default())
    }
}

impl CursorDetector {
    /// Creates a detector tuned by `options` with only the built-in silhouettes.
    #[must_use]
    pub fn new(options: CursorVisionOptions) -> Self {
        Self {
            previous: None,
            last: None,
            max_width: options.max_width,
            min_confidence: options.min_confidence,
            misses: 0,
            bank: None,
            templates: Arc::new(templates_with_bank(None)),
            last_template: None,
        }
    }

    /// Creates a detector that also matches every shape in `bank` (the active
    /// Xcursor theme, loaded by the capture thread). Thin shapes (I-beam,
    /// resize arrows) match against their exact theme glyphs here.
    #[must_use]
    pub fn with_template_bank(options: CursorVisionOptions, bank: Arc<TemplateBank>) -> Self {
        let templates = Arc::new(templates_with_bank(Some(&bank)));
        Self {
            previous: None,
            last: None,
            max_width: options.max_width,
            min_confidence: options.min_confidence,
            misses: 0,
            bank: Some(bank),
            templates,
            last_template: None,
        }
    }

    /// The loaded template bank, if any.
    #[must_use]
    pub fn template_bank(&self) -> Option<&TemplateBank> {
        self.bank.as_deref()
    }

    /// Replaces the template bank and forgets the last-matched template.
    pub fn set_template_bank(&mut self, bank: Option<Arc<TemplateBank>>) {
        self.templates = Arc::new(templates_with_bank(bank.as_deref()));
        self.bank = bank;
        self.last_template = None;
    }

    /// Exact erasure mask for `detection` at `width`×`height` full-resolution
    /// pixels: the matched theme glyph's alpha when it came from the bank, the
    /// built-in silhouette otherwise. `None` only for a non-square built-in
    /// detection (cannot happen today) or a stale bank index.
    #[must_use]
    pub fn erasure_mask(
        &self,
        detection: &CursorDetection,
        width: usize,
        height: usize,
    ) -> Option<Vec<u8>> {
        if let (Some(bank), Some(index)) = (&self.bank, detection.bank_index) {
            let mask = bank.mask(index as usize, width, height);
            return (!mask.is_empty()).then_some(mask);
        }
        (width == height).then(|| build_cursor_mask(detection.shape, width))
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
        let last_center = self.last.as_ref().map(|last| Center {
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
        // Reacquisition: a stationary cursor produces no motion component, so
        // while the detector has never locked (or has been missing for a
        // while) the motion centres may all be unrelated scene churn and the
        // only centre that matters is never searched — the detector then
        // stays blind indefinitely and the native cursor survives in every
        // frame (the 01:39 take). Periodically add the whole-frame coarse
        // scan centres alongside, not only when there are no centres at all.
        let lost =
            self.last.is_none() || (self.misses >= 8 && (self.misses - 8).is_multiple_of(15));
        if lost {
            for center in coarse_centers(&current, &self.templates) {
                let duplicate = centers.iter().any(|kept: &Center| {
                    (kept.x - center.x).powi(2) + (kept.y - center.y).powi(2) <= 36.0
                });
                if !duplicate {
                    centers.push(center);
                }
            }
        }
        if centers.is_empty() {
            centers = coarse_centers(&current, &self.templates);
        }
        let (order, priority_count) = template_order(&self.templates, self.last_template);
        let found = search(
            &current,
            &centers,
            DEFAULT_SEARCH_RADIUS,
            &self.templates,
            &order,
            priority_count,
        );
        let (work_width, work_height) = (current.width as f64, current.height as f64);
        self.previous = Some(current);
        let Some((detection, _, winner)) = found else {
            return self.coast(motion_near_last);
        };
        // Bank templates must clear a higher bar than the built-in
        // silhouettes: exact-glyph matches score 0.88+ even over busy
        // backgrounds, while sparse corner/tee glyphs match rounded window
        // corners at ~0.80 — right at the capture floor — and a false lock
        // there erases (and anchors telemetry) at the wrong place.
        let floor = if detection.bank_index.is_some() {
            self.min_confidence.max(BANK_ACCEPT_FLOOR)
        } else {
            self.min_confidence
        };
        if detection.confidence >= floor {
            self.misses = 0;
            self.last_template = Some(winner);
            self.last = Some(detection.clone());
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
            self.last_template = Some(winner);
            self.last = Some(detection.clone());
            return Some(detection);
        }
        self.coast(motion_near_last)
    }

    /// Returns the tracked position while the cursor appears stationary, so the capture
    /// thread keeps erasing there through a detection dip instead of flickering.
    fn coast(&mut self, motion_near_last: bool) -> Option<CursorDetection> {
        let last = self.last.clone()?;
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
        self.last_template = None;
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

    /// Builds a minimal one-or-more-image Xcursor file (ARGB u32 pixels).
    /// Each entry is (nominal, width, height, xhot, yhot, pixels).
    #[allow(clippy::type_complexity)]
    fn xcursor_bytes(images: &[(u32, u32, u32, u32, u32, Vec<u32>)]) -> Vec<u8> {
        let mut positions = Vec::new();
        let mut cursor = 16 + images.len() * 12;
        for (_, _, _, _, _, pixels) in images {
            positions.push(cursor);
            cursor += 36 + pixels.len() * 4;
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"Xcur");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
        out.extend_from_slice(&(images.len() as u32).to_le_bytes());
        for ((nominal, ..), position) in images.iter().zip(&positions) {
            out.extend_from_slice(&0xfffd_0002_u32.to_le_bytes());
            out.extend_from_slice(&nominal.to_le_bytes());
            out.extend_from_slice(&(*position as u32).to_le_bytes());
        }
        for (nominal, width, height, xhot, yhot, pixels) in images {
            out.extend_from_slice(&36_u32.to_le_bytes());
            out.extend_from_slice(&0xfffd_0002_u32.to_le_bytes());
            out.extend_from_slice(&nominal.to_le_bytes());
            out.extend_from_slice(&1_u32.to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.extend_from_slice(&xhot.to_le_bytes());
            out.extend_from_slice(&yhot.to_le_bytes());
            out.extend_from_slice(&50_u32.to_le_bytes());
            for pixel in pixels {
                out.extend_from_slice(&pixel.to_le_bytes());
            }
        }
        out
    }

    fn argb_pixels_24(fill: u32) -> Vec<u32> {
        vec![fill; 24 * 24]
    }

    #[test]
    fn parses_xcursor_picks_closest_size_and_first_animation_frame() {
        let small = (
            16_u32,
            16_u32,
            16_u32,
            8_u32,
            8_u32,
            argb_pixels_24(0xffff_ffff),
        );
        let frame_a = (
            24_u32,
            24_u32,
            24_u32,
            5_u32,
            1_u32,
            argb_pixels_24(0xff00_0000),
        );
        let frame_b = (
            24_u32,
            24_u32,
            24_u32,
            5_u32,
            1_u32,
            argb_pixels_24(0xffff_ffff),
        );
        let bytes = xcursor_bytes(&[small, frame_a, frame_b]);
        let image = parse_xcursor("left_ptr", &bytes, 24).expect("parse");
        assert_eq!((image.width, image.height), (24, 24));
        assert_eq!((image.xhot, image.yhot), (5, 1));
        // First 24 px frame is solid black opaque -> RGBA (0,0,0,255).
        assert_eq!(&image.pixels_rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(parse_xcursor("junk", b"not a cursor", 24), None);
        assert_eq!(parse_xcursor("junk", &bytes[..20], 24), None);
    }

    fn image_from_art24(name: &str, art: &[&str; 24], xhot: u32, yhot: u32) -> XcursorImage {
        let mut pixels_rgba = vec![0_u8; 24 * 24 * 4];
        for (row, line) in art.iter().enumerate() {
            for (col, pixel) in line.bytes().enumerate() {
                let value = match pixel {
                    b'#' => [255_u8, 255, 255, 255],
                    b'X' => [0, 0, 0, 255],
                    _ => continue,
                };
                let at = (row * 24 + col) * 4;
                pixels_rgba[at..at + 4].copy_from_slice(&value);
            }
        }
        XcursorImage {
            name: name.to_owned(),
            width: 24,
            height: 24,
            xhot,
            yhot,
            pixels_rgba,
        }
    }

    /// Procedural horizontal double-arrow (Bibata-style white fill, black outline).
    fn sb_h_double_arrow_image() -> XcursorImage {
        let inside = |x: i32, y: i32| {
            let dy = (y - 12).abs();
            let left_head = (1..=10).contains(&x) && dy <= (x - 1) * 2;
            let shaft = (10..=14).contains(&x) && dy <= 2;
            let right_head = (14..=23).contains(&x) && dy <= (23 - x) * 2;
            left_head || shaft || right_head
        };
        let mut pixels_rgba = vec![0_u8; 24 * 24 * 4];
        for y in 0..24_i32 {
            for x in 0..24_i32 {
                if !inside(x, y) {
                    continue;
                }
                let border = !inside(x - 1, y)
                    || !inside(x + 1, y)
                    || !inside(x, y - 1)
                    || !inside(x, y + 1);
                let value = if border {
                    [0_u8, 0, 0, 255]
                } else {
                    [255, 255, 255, 255]
                };
                let at = ((y as usize) * 24 + x as usize) * 4;
                pixels_rgba[at..at + 4].copy_from_slice(&value);
            }
        }
        XcursorImage {
            name: "sb_h_double_arrow".to_owned(),
            width: 24,
            height: 24,
            xhot: 12,
            yhot: 12,
            pixels_rgba,
        }
    }

    fn draw_image(frame: &mut Frame, image: &XcursorImage, left: usize, top: usize) {
        for y in 0..image.height as usize {
            for x in 0..image.width as usize {
                let at = (y * image.width as usize + x) * 4;
                if image.pixels_rgba[at + 3] == 0 {
                    continue;
                }
                let dst = ((top + y) * frame.width + left + x) * 4;
                frame.data[dst] = image.pixels_rgba[at];
                frame.data[dst + 1] = image.pixels_rgba[at + 1];
                frame.data[dst + 2] = image.pixels_rgba[at + 2];
                frame.data[dst + 3] = 255;
            }
        }
    }

    #[test]
    fn bank_deduplicates_symlinked_aliases_by_pixel_hash() {
        let arrow = image_from_art24("left_ptr", &BIBATA_24, 5, 1);
        let mut alias = arrow.clone();
        alias.name = "default".to_owned();
        let mut alias2 = arrow.clone();
        alias2.name = "arrow".to_owned();
        let text = image_from_art24("xterm", &BIBATA_TEXT_24, 12, 12);
        let bank = TemplateBank::from_images(vec![arrow, alias, alias2, text]);
        assert_eq!(bank.len(), 2);
        assert_eq!(bank.names(), ["left_ptr", "xterm"]);
        let image = bank.image(0).expect("arrow image");
        assert_eq!((image.xhot, image.yhot), (5, 1));
        assert_eq!(classify_cursor_name("left_ptr"), CursorShape::Arrow);
        assert_eq!(classify_cursor_name("xterm"), CursorShape::Text);
        assert_eq!(classify_cursor_name("hand2"), CursorShape::Pointer);
        assert_eq!(
            classify_cursor_name("sb_h_double_arrow"),
            CursorShape::Other
        );
        assert_eq!(classify_cursor_name("ew-resize"), CursorShape::Other);
    }

    #[test]
    fn bank_detector_finds_ibeam_and_resize_and_erases_with_exact_mask() {
        let arrow = image_from_art24("left_ptr", &BIBATA_24, 5, 1);
        let text = image_from_art24("xterm", &BIBATA_TEXT_24, 12, 12);
        let resize = sb_h_double_arrow_image();
        let bank = Arc::new(TemplateBank::from_images(vec![arrow, text, resize]));
        assert_eq!(bank.len(), 3);

        let mut detector = CursorDetector::with_template_bank(
            CursorVisionOptions {
                min_confidence: 0.8,
                ..CursorVisionOptions::default()
            },
            Arc::clone(&bank),
        );

        // I-beam over a text field.
        let mut frame = bibata_frame();
        draw_image(&mut frame, bank.image(1).expect("text"), 400, 240);
        let detection = detector
            .detect_rgba(&frame.data, frame.width, frame.height)
            .expect("I-beam detection via bank");
        assert_eq!(detection.shape, CursorShape::Text);
        assert_eq!(detection.template_name, "xterm");
        assert_eq!(detection.bank_index, Some(1));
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

        // Last-matched template is tried first on the next frame.
        let last = detector.last_template.expect("last template recorded");
        let (order, _) = template_order(&detector.templates, detector.last_template);
        assert_eq!(order.first(), Some(&last));
        assert_eq!(detector.templates[last].name, "xterm");

        // Exact erasure mask covers precisely the glyph's opaque pixels.
        let mask = detector
            .erasure_mask(&detection, 24, 24)
            .expect("exact mask");
        let text_opaque = BIBATA_TEXT_24
            .iter()
            .flat_map(|line| line.bytes())
            .filter(|pixel| *pixel != b'.')
            .count();
        let masked = mask.iter().filter(|value| **value > 0).count();
        assert!(
            (masked as i64 - text_opaque as i64).abs() <= 4,
            "masked {masked} glyph {text_opaque}"
        );

        // Horizontal resize arrow.
        let mut frame = bibata_frame();
        draw_image(&mut frame, bank.image(2).expect("resize"), 400, 240);
        let mut detector2 = CursorDetector::with_template_bank(
            CursorVisionOptions {
                min_confidence: 0.8,
                ..CursorVisionOptions::default()
            },
            Arc::clone(&bank),
        );
        let detection = detector2
            .detect_rgba(&frame.data, frame.width, frame.height)
            .expect("resize detection via bank");
        assert_eq!(detection.template_name, "sb_h_double_arrow");
        assert_eq!(detection.shape, CursorShape::Other);
        assert!(
            detection.confidence >= 0.8,
            "confidence {}",
            detection.confidence
        );

        // No cursor burned in: the bank detector stays silent.
        let empty = bibata_frame();
        let mut detector3 = CursorDetector::with_template_bank(
            CursorVisionOptions {
                min_confidence: 0.8,
                ..CursorVisionOptions::default()
            },
            Arc::clone(&bank),
        );
        assert_eq!(
            detector3.detect_rgba(&empty.data, empty.width, empty.height),
            None
        );
    }

    #[test]
    fn bank_classifies_spa_bitmaps_by_shape() {
        let arrow = image_from_art24("left_ptr", &BIBATA_24, 5, 1);
        let text = image_from_art24("xterm", &BIBATA_TEXT_24, 12, 12);
        let bank = TemplateBank::from_images(vec![arrow.clone(), text.clone()]);
        let hit = bank
            .classify_rgba(&arrow.pixels_rgba, arrow.width, arrow.height)
            .expect("arrow bitmap classifies");
        assert_eq!(hit.0, "left_ptr");
        assert_eq!(classify_cursor_name(&hit.0), ezdit_core::CursorShape::Arrow);
        let hit = bank
            .classify_rgba(&text.pixels_rgba, text.width, text.height)
            .expect("text bitmap classifies");
        assert_eq!(hit.0, "xterm");
        assert_eq!(classify_cursor_name(&hit.0), ezdit_core::CursorShape::Text);
        // Fully transparent bitmap: nothing to name.
        assert_eq!(bank.classify_rgba(&vec![0_u8; 24 * 24 * 4], 24, 24), None);
        assert_eq!(bank.classify_rgba(&[], 0, 0), None);
    }

    #[test]
    fn detector_reacquires_a_stationary_cursor_behind_scene_churn() {
        // Regression (01:39 take): with no lock yet, unrelated motion centres
        // (here a large moving block) filled the candidate list, a stationary
        // cursor produced no motion of its own, and the coarse whole-frame
        // scan never ran — the detector stayed blind and the native cursor
        // survived in every forwarded frame.
        let mut detector = CursorDetector::new(CursorVisionOptions {
            min_confidence: 0.8,
            ..CursorVisionOptions::default()
        });
        let mut frame = bibata_frame();
        assert_eq!(
            detector.detect_rgba(&frame.data, frame.width, frame.height),
            None
        );
        let mut found = None;
        for step in 0..4_usize {
            frame = bibata_frame();
            // Large uniform block sweeping the middle rows: motion churn that
            // is not cursor-shaped (zero template variance).
            let bx = 700 + step * 120;
            for y in 400..560 {
                for x in bx..bx + 220 {
                    let index = (y * frame.width + x) * 4;
                    frame.data[index..index + 4].copy_from_slice(&[128, 128, 128, 255]);
                }
            }
            draw_glyph_24(&mut frame, &BIBATA_24, 400, 240);
            if let Some(detection) = detector.detect_rgba(&frame.data, frame.width, frame.height) {
                found = Some(detection);
                break;
            }
        }
        let detection = found.expect("stationary cursor reacquired behind churn");
        assert!(
            (detection.x * 1920.0 - 405.0).abs() < 8.0,
            "x {}",
            detection.x * 1920.0
        );
        assert!(
            (detection.y * 1080.0 - 241.0).abs() < 8.0,
            "y {}",
            detection.y * 1080.0
        );
    }

    #[test]
    fn no_tiny_bank_templates_match_ui_corners() {
        // The 0.5-scale (8 px) bank templates matched window corners at >0.84
        // in the regressed take; the bank must not build templates that small.
        let bank = Arc::new(TemplateBank::from_images(vec![image_from_art24(
            "ll_angle", &BIBATA_24, 5, 1,
        )]));
        let detector = CursorDetector::with_template_bank(CursorVisionOptions::default(), bank);
        assert!(
            detector
                .templates
                .iter()
                .filter(|template| template.bank_index.is_some())
                .all(|template| template.width >= 10 && template.height >= 10),
            "bank templates must stay glyph-sized"
        );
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
