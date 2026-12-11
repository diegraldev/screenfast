//! The shell's icon set.
//!
//! Icons are Lucide's 24×24 line vectors, embedded as SVG and painted by Rune's native icon
//! renderer at any size (crisper than an icon font, and no glyph fallback cost). Source files
//! live in `assets/icons/`; Lucide is ISC licensed (see `assets/icons/LICENSE.txt`).
//!
//! The catalog is intentionally broader than the shell's current icons: timeline, media and
//! inspector cards draw the rest without adding assets.

#![allow(dead_code, non_upper_case_globals)]

use rune::text::Icon;

macro_rules! icons {
    ($($name:ident => $file:literal),+ $(,)?) => {
        $(
            #[doc = concat!("Lucide `", stringify!($name), "`.")]
            pub const $name: Icon = Icon::svg(
                stringify!($name),
                include_str!(concat!("../../../assets/icons/", $file, ".svg")),
            );
        )+
    };
}

/// The ScreenFast app mark (white paths on transparent).
pub const LOGO: Icon = Icon::svg("logo", include_str!("../../../assets/screenfast.svg"));

icons! {
    Download => "download",
    Undo => "undo-2",
    Redo => "redo-2",
    Help => "circle-help",
    FolderOpen => "folder-open",
    PanelRight => "panel-right",
    PanelLeft => "panel-left",
    Rows => "rows-3",
    Play => "play",
    Pause => "pause",
    Upload => "upload",
    Plus => "plus",
    Search => "search",
    Check => "check",
    Close => "x",
    Settings => "settings",
    Film => "film",
    Mic => "mic",
    Monitor => "monitor",
    ChevronDown => "chevron-down",
    ChevronUp => "chevron-up",
    ChevronRight => "chevron-right",
    ChevronLeft => "chevron-left",
    Command => "command",
    Keyboard => "keyboard",
    Gauge => "gauge",
    Scissors => "scissors",
    ZoomIn => "zoom-in",
    ZoomOut => "zoom-out",
    Maximize => "maximize-2",
    Sparkles => "sparkles",
    More => "ellipsis",
    Eye => "eye",
    Lock => "lock",
    Volume => "volume-2",
    Type => "type",
    Image => "image",
    Music => "music",
    Video => "video",
    Wand => "wand-sparkles",
    Loader => "loader-circle",
    Warning => "triangle-alert",
    Dashed => "circle-dashed",
    Sliders => "sliders-horizontal",
    Trash => "trash-2",
    Crosshair => "crosshair",
    Captions => "captions",
    Layers => "layers",
    Pointer => "mouse-pointer-2",
    PanelBottom => "panel-bottom",
    Youtube => "youtube",
}
