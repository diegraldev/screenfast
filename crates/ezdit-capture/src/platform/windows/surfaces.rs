//! Windows surfaces: one automatic picker entry, plus monitor enumeration.
//!
//! `DisplayServices::FindAll()` fails with `CLASS_NOT_REGISTERED` in
//! unpackaged Win32 apps, so explicit `display:<index>` targets are resolved
//! with `EnumDisplayMonitors` instead (see [`monitor_handles`]). The backend
//! itself reports a single `"picker"` surface, exactly like the Linux portal:
//! Windows' native `GraphicsCapturePicker` dialog decides monitor vs window
//! at record time.

use crate::{CaptureSurface, CaptureSurfaceInfo};
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::core::BOOL;

/// The single automatic surface the backend offers.
pub(crate) fn picker_surface() -> CaptureSurfaceInfo {
    CaptureSurfaceInfo {
        id: "picker".to_owned(),
        name: "Share a screen or window (system picker)".to_owned(),
        kind: CaptureSurface::Monitor,
        width: 0,
        height: 0,
    }
}

/// Lists every attached monitor, primary first.
///
/// `display:0` must mean the primary display (it is what `None` resolves to),
/// while `EnumDisplayMonitors` returns monitors in an unspecified order, so
/// the primary handle is rotated to the front.
pub(crate) fn monitor_handles() -> Vec<HMONITOR> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    #[allow(clippy::cast_possible_truncation)]
    let lparam = LPARAM((&raw mut handles) as isize);
    // SAFETY: `handles` outlives the call; the callback only pushes into it.
    let enumerated = unsafe {
        windows::Win32::Graphics::Gdi::EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            lparam,
        )
    };
    if !enumerated.as_bool() {
        tracing::debug!("EnumDisplayMonitors reported no monitors");
    }
    // SAFETY: a zero point is never inside a monitor unless one sits at the
    // origin, and MONITOR_DEFAULTTOPRIMARY returns the primary monitor then.
    let primary = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if let Some(position) = handles.iter().position(|handle| *handle == primary) {
        handles.rotate_left(position);
    }
    handles
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` is the `&mut Vec<HMONITOR>` passed to EnumDisplayMonitors
    // for the duration of the call.
    let handles = unsafe { &mut *(lparam.0 as *mut Vec<HMONITOR>) };
    handles.push(monitor);
    BOOL(1)
}
