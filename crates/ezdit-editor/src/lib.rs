#![forbid(unsafe_code)]

//! Pure editor logic: timeline math, selection, snapping, pending gestures, timecode, preview
//! manipulation, media placement and shortcuts.
//!
//! This crate never touches the DOM, `wgpu`, decoding or the store. UI widgets call into these
//! functions and apply the resulting documents to `ezdit-model`'s [`Store`](ezdit_model::Store).

pub mod commit;
pub mod keys_lane;
pub mod media;
pub mod media_counts;
pub mod ops;
pub mod pending_ops;
pub mod placement;
pub mod preview_gestures;
pub mod preview_viewport;
pub mod save_status;
pub mod selection;
pub mod shortcuts;
pub mod timecode;
pub mod timeline_math;
mod util;

pub use commit::{commit_placement, commit_timeline_project};
pub use media::{FilmstripData, FilmstripFrame, MEDIA_ASSET_DRAG_TYPE, WaveformData};
pub use media_counts::{MediaAsset, MediaCounts, MediaFilter, filter_media_assets, media_counts};
pub use pending_ops::{
    ClipMove, ResolvedTrackExtras, TrackExtras, ZoomPatch, add_camera_focus, add_caption, add_zoom,
    create_camera_focus_segment, create_caption, create_zoom_segment, default_zoom_spotlight,
    merge_caption, move_camera_focus, move_caption, move_clips, move_track, move_zoom,
    read_camera_focus, read_track_extras, read_zooms, remove_camera_focus, remove_caption,
    remove_clips, remove_track, remove_zoom, ripple_delete_many, set_track_extras, split_caption,
    split_clips_at_time, splittable_clips_at_time, trim_camera_focus, trim_caption, trim_zoom,
    update_camera_focus, update_caption_text, update_zoom,
};
pub use placement::{
    AUDIO_CLIP_DURATION, IMAGE_CLIP_DURATION, IMPORTED_AUDIO_VOLUME, MultiPlacementResult,
    PlacedClip, PlacementAsset, PlacementOptions, PlacementResult, SYSTEM_AUDIO_VOLUME,
    VIDEO_CLIP_DURATION, VOICE_VOLUME, clip_kind_for_asset, create_clip_for_asset,
    default_transform, default_volume_for_clip_kind, duration_for_asset, find_clip_id_for_media,
    find_placement_track, insert_media_asset, insert_media_assets, track_has_room,
};
pub use preview_gestures::{
    BubbleCorner, Camera, MAX_ZOOM, MIN_SIZE, MIN_ZOOM, ResizeHandle, ResizeOptions, RotateOptions,
    SelectableClip, SnapAxis, SnapGuide, SnapOptions, SnappedResize,
};
pub use preview_viewport::{
    fit_project, fit_viewport, largest_rect, viewport_to_world, world_to_viewport,
    write_fit_viewport,
};
pub use save_status::{SaveStatus, SaveStatusCopy, SaveStatusTone, save_status_copy};
pub use selection::{TimelineSelection, TimelineSelectionStore};
pub use shortcuts::{
    ShortcutGroup, ShortcutItem, ShortcutPlatform, detect_platform, detect_platform_from,
    format_shortcut, shortcut_groups, shortcut_label,
};
pub use timecode::{DEFAULT_TIMECODE_FPS, format_duration, format_ruler_time, format_timecode};
pub use timeline_math::{
    CROSSFADE_EPSILON, CrossfadeMark, MoveSnapResult, RulerTick, SnapKind, SnapResult, SnapTarget,
    TimeRange, TimeSegment, TimelineDensity, TimelineDensityName, TimelineLaneVisibility,
    TrackLayout, TrackLayoutRow, ViewportSample, anchored_scroll_left, build_ticks, clamp_fade,
    clamp_pixels_per_second, clip_intersects_range, collect_snap_targets,
    default_timeline_panel_height, density_metrics, find_crossfades, hit_test_segment,
    hit_test_segment_at_x, is_row_visible, layout_tracks, major_tick_interval, nearest_grid_time,
    peaks_from_min_max, snap_edge, snap_move, snap_time, synthetic_peaks, tick_interval,
    time_at_cursor, time_to_x, timeline_density, timeline_width, viewport_needs_refresh,
    visible_time_range, x_to_time,
};
