//! Id types used by the project schema.
//!
//! The transparent newtypes live in `ezdit-core`; this module re-exports them so callers can use
//! one import path for the whole document model.

pub use ezdit_core::{
    AssetId, BlurBlockId, CameraFocusId, CaptionId, ClipId, KeystrokeId, MediaAssetId, ProjectId,
    TrackId, ZoomId,
};
