//! The application's modal cards.
//!
//! Each dialog is a presentational view over plain state, in the same spirit as [`crate::ui`]:
//! the shell owns the data, passes handlers, and answers the messages that need I/O (encoding,
//! transcription, microphone capture, native file pickers). Keeping the phase transitions in the
//! state types lets the headless tree tests drive exactly the states the workers produce.
//!
//! The shell mounts every card from `crate::app::view` and answers the
//! messages that need I/O (encoding, transcription, microphone capture,
//! native pickers) on worker threads.

#![allow(dead_code)]

pub mod captions;
pub mod cheatsheet;
mod common;
pub mod export;
pub mod model_status;
pub mod settings;
pub mod voiceover;
pub mod youtube;
