#![forbid(unsafe_code)]
// A desktop application crate: the modules are application-owned, so `pub` marks crate-facing
// API only. The integration tests use the same modules directly.
#![allow(unreachable_pub)]

//! The ezdit desktop application: a Rune shell over the ezdit engine.
//!
//! The binary is a thin wrapper around [`app::run`]. Exposing the shell as a library keeps the
//! headless integration tests in `tests/` on exactly the same code paths the desktop app runs,
//! instead of recompiling a copy of the modules.

pub mod app;
pub mod cli;
pub mod command_palette;
pub mod dialogs;
pub mod engines;
pub mod flows;
pub mod fonts;
pub mod icons;
pub mod inspector;
pub mod media;
pub mod preview;
pub mod projects;
pub mod recorder;
pub mod shell;
pub mod shortcuts;
pub mod theme;
pub mod timeline;
pub mod toasts;
pub mod ui;
pub mod work;
