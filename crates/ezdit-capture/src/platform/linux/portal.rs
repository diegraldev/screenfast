//! The xdg-desktop-portal ScreenCast session.
//!
//! The portal owns the actual picker: the app asks for monitors, windows or both, the desktop shows
//! its own dialog, and the portal returns a PipeWire node plus the file descriptor used to connect
//! to it. Cursor mode is negotiated here — [`CursorMetadataMode::Metadata`] keeps the pointer out of
//! the pixels and puts it in buffer metadata instead.

use crate::CaptureError;
use crate::platform::linux::cursor::CursorMetadataMode;
use ashpd::desktop::ResponseError;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use std::os::fd::OwnedFd;
use std::time::Duration;
use tracing::{debug, info};

/// What the user may pick in the system dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortalSource {
    /// Monitors only.
    Monitor,
    /// Windows only.
    Window,
    /// Monitors and windows.
    Any,
}

impl PortalSource {
    /// The portal bit flags for this choice.
    const fn as_source_type(self) -> SourceType {
        match self {
            Self::Monitor => SourceType::MONITOR,
            Self::Window => SourceType::WINDOW,
            Self::Any => SourceType::MONITOR.union(SourceType::WINDOW),
        }
    }
}

/// A live portal screen-cast stream.
pub(crate) struct PortalStream {
    pub(crate) node_id: u32,
    pub(crate) origin: (i32, i32),
    pub(crate) size: (i32, i32),
    pub(crate) fd: OwnedFd,
    pub(crate) cursor_mode: CursorMetadataMode,
    // Kept alive for the whole take and explicitly closed by the capture thread afterwards:
    // dropping them alone does not end the session server-side (ashpd caches the D-Bus
    // connection process-wide), which would leave a live session behind for the next take.
    pub(crate) _proxy: Screencast,
    pub(crate) _session: Session<Screencast>,
}

/// Asks the desktop for a screen-cast stream, showing the system picker when needed.
///
/// The future must run on a multi-thread Tokio runtime: `zbus` keeps portal tasks alive on the
/// runtime while the caller runs the PipeWire main loop.
pub(crate) async fn open(source: PortalSource) -> Result<PortalStream, CaptureError> {
    let proxy = Screencast::new()
        .await
        .map_err(|error| portal_error("the screen picker could not open", &error))?;
    let available = proxy
        .available_cursor_modes()
        .await
        .unwrap_or(CursorMode::EMBEDDED);
    let cursor_mode = select_cursor_mode(available);
    debug!(
        "portal cursor modes {:#b}, using {:?}",
        available.bits(),
        cursor_mode
    );

    let session = proxy
        .create_session(Default::default())
        .await
        .map_err(|error| portal_error("the screen picker could not open", &error))?;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(cursor_mode)
                .set_sources(source.as_source_type())
                .set_multiple(false)
                .set_restore_token(None)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await
        .map_err(|error| portal_error("the screen picker could not open", &error))?;

    // The portal shows its own dialog; a timeout keeps a broken portal from hanging the take.
    let response = tokio::time::timeout(
        Duration::from_secs(180),
        proxy.start(&session, None, Default::default()),
    )
    .await
    .map_err(|_| CaptureError::Start {
        message:
            "the screen picker did not answer for three minutes. Close it and start the take again."
                .to_owned(),
    })?
    .map_err(|error| portal_error("the screen picker could not open", &error))?
    .response()
    .map_err(|error| portal_error("the screen picker could not start the stream", &error))?;

    let stream = response
        .streams()
        .first()
        .ok_or_else(|| CaptureError::Start {
            message:
                "the desktop shared no screen or window. Pick one in the system dialog and try again."
                    .to_owned(),
        })?
        .to_owned();
    let fd = proxy
        .open_pipe_wire_remote(&session, Default::default())
        .await
        .map_err(|error| portal_error("the screen stream could not open", &error))?;

    let origin = stream.position().unwrap_or((0, 0));
    let size = stream.size().unwrap_or((0, 0));
    info!(
        node = stream.pipe_wire_node_id(),
        ?origin,
        ?size,
        "portal screen-cast stream ready"
    );

    Ok(PortalStream {
        node_id: stream.pipe_wire_node_id(),
        origin,
        size,
        fd,
        cursor_mode: cursor_metadata_mode(cursor_mode),
        _proxy: proxy,
        _session: session,
    })
}

/// Picks the most useful cursor mode the portal advertises.
///
/// Metadata keeps the pointer out of the pixels *and* gives us its position, hotspot and
/// bitmap; a hidden pointer is the next best (our renderer draws the cursor); embedded is
/// the last resort, burned into the pixels for cursor vision to erase.
///
/// This applies to niri too. niri 26.04 advertises all three modes (`AvailableCursorModes`
/// bitmask 7) and, when metadata is requested, its PipeWire producer offers a
/// `SPA_META_Cursor` of `sizeof(spa_meta_cursor) + sizeof(spa_meta_bitmap) + 384*384*4`
/// and stamps position/hotspot/bitmap into every buffer (it falls back to embedded
/// internally only on PipeWire < 1.4.8). The earlier "niri accepts metadata but never
/// sends the meta" behaviour came from *our* side: the stream asked for a cursor meta of
/// just `sizeof(spa_meta_cursor)` bytes — far too small to hold the bitmap the producer
/// writes after the struct — so no usable meta ever reached the consumer. The stream now
/// negotiates the meta the way OBS Studio does (see
/// `pipewire_capture::build_meta_pods`), so metadata mode is requested everywhere it is
/// advertised.
pub(crate) const fn select_cursor_mode(available: CursorMode) -> CursorMode {
    if available.contains(CursorMode::METADATA) {
        CursorMode::METADATA
    } else if available.contains(CursorMode::HIDDEN) {
        CursorMode::HIDDEN
    } else {
        CursorMode::EMBEDDED
    }
}

/// Maps the portal's bit flags onto the backend's cursor mode.
pub(crate) const fn cursor_metadata_mode(mode: CursorMode) -> CursorMetadataMode {
    if mode.contains(CursorMode::METADATA) {
        CursorMetadataMode::Metadata
    } else if mode.contains(CursorMode::HIDDEN) {
        CursorMetadataMode::Hidden
    } else {
        CursorMetadataMode::Embedded
    }
}

/// Turns a portal or D-Bus failure into an actionable capture error.
fn portal_error(action: &str, error: &ashpd::Error) -> CaptureError {
    match error {
        ashpd::Error::Response(ResponseError::Cancelled) => CaptureError::Cancelled,
        ashpd::Error::PortalNotFound(_) | ashpd::Error::Portal(_) => CaptureError::Permission {
            message: "your desktop's screen-sharing service is not running. Install \
                      xdg-desktop-portal for your desktop (and log in to a desktop session), then \
                      start the take again."
                .to_owned(),
        },
        other => CaptureError::Start {
            message: format!(
                "{action}: {other}. Check that xdg-desktop-portal is installed, then try again."
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_wins_over_hidden_and_embedded() {
        let all = CursorMode::METADATA | CursorMode::HIDDEN | CursorMode::EMBEDDED;
        assert_eq!(select_cursor_mode(all), CursorMode::METADATA);
        assert_eq!(
            select_cursor_mode(CursorMode::HIDDEN | CursorMode::EMBEDDED),
            CursorMode::HIDDEN
        );
        assert_eq!(
            select_cursor_mode(CursorMode::EMBEDDED),
            CursorMode::EMBEDDED
        );
        assert_eq!(
            select_cursor_mode(CursorMode::empty()),
            CursorMode::EMBEDDED
        );
    }

    #[test]
    fn cursor_mode_mapping_matches_the_negotiated_flag() {
        assert_eq!(
            cursor_metadata_mode(CursorMode::METADATA),
            CursorMetadataMode::Metadata
        );
        assert_eq!(
            cursor_metadata_mode(CursorMode::HIDDEN),
            CursorMetadataMode::Hidden
        );
        assert_eq!(
            cursor_metadata_mode(CursorMode::EMBEDDED),
            CursorMetadataMode::Embedded
        );
    }

    #[test]
    fn source_choices_set_the_expected_portal_flags() {
        assert_eq!(PortalSource::Monitor.as_source_type(), SourceType::MONITOR);
        assert_eq!(PortalSource::Window.as_source_type(), SourceType::WINDOW);
        assert!(
            PortalSource::Any
                .as_source_type()
                .contains(SourceType::MONITOR | SourceType::WINDOW)
        );
    }
}
