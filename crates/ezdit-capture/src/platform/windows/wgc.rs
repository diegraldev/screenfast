//! Windows Graphics Capture source for monitors and windows.
//!
//! WGC hands us a D3D11 texture on the GPU; we copy it into a staging texture, map it once and
//! hand the CPU a tightly packed RGBA buffer. A production recorder can later share the texture
//! with the hardware encoder, but the readback is what makes the 60 fps session work with the
//! portable encoder seam.
//!
//! The frame pool is created free-threaded so the capture loop owns it outright; no UI dispatcher
//! or message loop is required. The cursor is disabled in the capture because the editor draws its
//! own cursor from telemetry.
//!
//! WinRT on a worker thread needs an explicit apartment: `run` initialises the
//! capture thread with `RoInitialize(RO_INIT_MULTITHREADED)`, and the system
//! picker runs on its own STA thread (see [`pick_item_blocking`]).

use super::protocol::{CaptureTarget, bgra_to_rgba};
use crate::{CaptureError, CapturedFrame};
use windows::Foundation::AsyncStatus;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCapturePicker, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RO_INIT_TYPE, RoInitialize, RoUninitialize,
};
use windows::Win32::UI::Shell::IInitializeWithWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW,
    TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_QUIT, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{Interface, PCWSTR};

/// A one-pixel readback of the captured surface, in RGBA8.
pub(crate) struct Frame {
    /// QPC timestamp in seconds.
    pub pts_secs: f64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes of RGBA8.
    pub rgba: Vec<u8>,
}

/// What the capture loop should record: an explicit monitor/window target, or
/// the item the user picked in the system picker dialog.
pub(crate) enum CaptureSource {
    /// Resolve a `display:<index>` / `window:<hex>` id via interop.
    Target(CaptureTarget),
    /// The `GraphicsCaptureItem` returned by `GraphicsCapturePicker`.
    Item(GraphicsCaptureItem),
}

/// An open capture session for one monitor or window.
pub(crate) struct ScreenCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    staging: Option<ID3D11Texture2D>,
    staging_size: (u32, u32),
}

impl ScreenCapture {
    /// Opens a WGC session for the selected target.
    pub(crate) fn open(source: CaptureSource) -> Result<Self, CaptureError> {
        let device = create_device()?;
        // SAFETY: `device` is a live D3D11 device.
        let context = unsafe { device.GetImmediateContext() }
            .map_err(|error| win("ID3D11Device::GetImmediateContext", error))?;
        // SAFETY: `device` is live and implements IDXGIDevice.
        let dxgi: IDXGIDevice = device
            .cast()
            .map_err(|error| win("ID3D11Device::cast(IDXGIDevice)", error))?;
        // SAFETY: `dxgi` is a live DXGI device.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .map_err(|error| win("CreateDirect3D11DeviceFromDXGIDevice", error))?;
        let direct3d: IDirect3DDevice = inspectable
            .cast()
            .map_err(|error| win("cast(IDirect3DDevice)", error))?;

        let item = match source {
            CaptureSource::Target(target) => capture_item(target)?,
            CaptureSource::Item(item) => item,
        };
        let size = item
            .Size()
            .map_err(|error| win("GraphicsCaptureItem::Size", error))?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(CaptureError::SurfaceGone);
        }
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &direct3d,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|error| win("Direct3D11CaptureFramePool::CreateFreeThreaded", error))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|error| win("CreateCaptureSession", error))?;
        // We render our own cursor from telemetry, so the system cursor must stay out of the
        // picture. The border is cosmetic and Windows 11 only; a failure is not fatal.
        if let Err(error) = session.SetIsCursorCaptureEnabled(false) {
            tracing::debug!("WGC cursor setting is not available: {error}");
        }
        if let Err(error) = session.SetIsBorderRequired(false) {
            tracing::debug!("WGC border setting is not available: {error}");
        }
        session
            .StartCapture()
            .map_err(|error| win("GraphicsCaptureSession::StartCapture", error))?;
        tracing::info!("WGC session started: {}x{}", size.Width, size.Height);
        Ok(Self {
            device,
            context,
            pool,
            session,
            staging: None,
            staging_size: (0, 0),
        })
    }

    /// Pulls the next frame when WGC has one ready.
    ///
    /// WGC reports "no frame yet" as an error from `TryGetNextFrame`; the caller polls us, so that
    /// case is `Ok(None)`.
    pub(crate) fn try_next_frame(&mut self) -> Result<Option<Frame>, CaptureError> {
        let frame = match self.pool.TryGetNextFrame() {
            Ok(frame) => frame,
            Err(error) => {
                tracing::trace!("WGC frame not ready: {error}");
                return Ok(None);
            }
        };
        let pts_secs = frame
            .SystemRelativeTime()
            .map_err(|error| win("Direct3D11CaptureFrame::SystemRelativeTime", error))?
            .duration as f64
            / 10_000_000.0;
        let surface = frame
            .Surface()
            .map_err(|error| win("Direct3D11CaptureFrame::Surface", error))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|error| win("cast(IDirect3DDxgiInterfaceAccess)", error))?;
        // SAFETY: WGC frame surfaces expose their backing `ID3D11Texture2D` through
        // `IDirect3DDxgiInterfaceAccess::GetInterface`.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|error| {
            win(
                "IDirect3DDxgiInterfaceAccess::GetInterface(ID3D11Texture2D)",
                error,
            )
        })?;
        let readback = self.read_back(&texture, pts_secs);
        let _ = frame.Close();
        readback.map(Some)
    }

    fn read_back(
        &mut self,
        texture: &ID3D11Texture2D,
        pts_secs: f64,
    ) -> Result<Frame, CaptureError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `texture` is live and `desc` is a valid out-parameter.
        unsafe { texture.GetDesc(&mut desc) };
        let width = desc.Width;
        let height = desc.Height;
        if width == 0 || height == 0 {
            return Err(CaptureError::SurfaceGone);
        }
        if self.staging.is_none() || self.staging_size != (width, height) {
            let mut staging: Option<ID3D11Texture2D> = None;
            // SAFETY: the device is live and the descriptor is fully initialised.
            unsafe {
                self.device
                    .CreateTexture2D(&staging_desc(width, height), None, Some(&mut staging))
            }
            .map_err(|error| win("ID3D11Device::CreateTexture2D(staging)", error))?;
            self.staging = staging;
            self.staging_size = (width, height);
        }
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| start("the capture staging texture could not be created."))?;
        // SAFETY: both textures have the same size and format.
        unsafe { self.context.CopyResource(staging, texture) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` was created with CPU read access.
        unsafe {
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|error| win("ID3D11DeviceContext::Map", error))?;
        let row_pitch = mapped.RowPitch as usize;
        let tight_pitch = width as usize * 4;
        let mut rgba = vec![0_u8; tight_pitch * height as usize];
        if !mapped.pData.is_null() {
            // SAFETY: Map guarantees RowPitch * Height readable bytes until Unmap.
            let source = unsafe {
                std::slice::from_raw_parts(mapped.pData.cast::<u8>(), row_pitch * height as usize)
            };
            for row in 0..height as usize {
                let from = row * row_pitch;
                let to = row * tight_pitch;
                rgba[to..to + tight_pitch].copy_from_slice(&source[from..from + tight_pitch]);
            }
        }
        // SAFETY: unmapping the resource that was just mapped; the result is a no-op.
        unsafe { self.context.Unmap(staging, 0) };
        bgra_to_rgba(&mut rgba);
        Ok(Frame {
            pts_secs,
            width,
            height,
            rgba,
        })
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Resolves an explicit target with the Win32 interop factory.
///
/// `DisplayServices::FindAll()` / `TryCreateFromDisplayId` need packaged-app
/// activation (`CLASS_NOT_REGISTERED` unpackaged), so monitors come from
/// `EnumDisplayMonitors` and are turned into capture items through
/// `IGraphicsCaptureItemInterop::CreateForMonitor` / `CreateForWindow`, which
/// work in every unpackaged Win32 process. Must run on a thread that has
/// called `RoInitialize` (the `ezdit-wgc` thread does, in [`run`]).
fn capture_item(target: CaptureTarget) -> Result<GraphicsCaptureItem, CaptureError> {
    let interop = capture_interop()?;
    match target {
        CaptureTarget::Display(index) => {
            let monitors = super::surfaces::monitor_handles();
            let monitor = *monitors.get(index as usize).ok_or_else(|| {
                start(format!(
                    "display {index} does not exist; this machine reports {} display(s).",
                    monitors.len()
                ))
            })?;
            // SAFETY: `monitor` came from EnumDisplayMonitors on this call and
            // is still attached; the factory returns a live capture item.
            let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor) }
                .map_err(|error| win("IGraphicsCaptureItemInterop::CreateForMonitor", error))?;
            Ok(item)
        }
        CaptureTarget::Window(handle) => {
            let hwnd = HWND(handle as *mut core::ffi::c_void);
            // SAFETY: `handle` is the HWND encoded in the `window:<hex>` id;
            // CreateForWindow fails cleanly if it no longer names a window.
            let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
                .map_err(|error| win("IGraphicsCaptureItemInterop::CreateForWindow", error))?;
            Ok(item)
        }
    }
}

fn capture_interop() -> Result<IGraphicsCaptureItemInterop, CaptureError> {
    windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|error| win("factory<GraphicsCaptureItem>", error))
}

/// Creates a D3D11 device, falling back to the WARP software rasterizer when
/// there is no usable GPU (VMs without passthrough report no hardware device).
fn create_device() -> Result<ID3D11Device, CaptureError> {
    match try_create_device(D3D_DRIVER_TYPE_HARDWARE) {
        Ok(device) => Ok(device),
        Err(error) => {
            tracing::warn!(
                %error,
                "hardware D3D11 device unavailable; falling back to the WARP software rasterizer"
            );
            try_create_device(D3D_DRIVER_TYPE_WARP)
                .map_err(|warp_error| win("D3D11CreateDevice(WARP)", warp_error))
        }
    }
}

fn try_create_device(driver_type: D3D_DRIVER_TYPE) -> Result<ID3D11Device, windows::core::Error> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: all out-parameters are valid stack slots; no adapter means "default".
    unsafe {
        D3D11CreateDevice(
            None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
            driver_type,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }?;
    device.ok_or_else(windows::core::Error::empty)
}

fn staging_desc(width: u32, height: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    }
}

/// Captures frames until the stop flag is raised.
pub(crate) fn run(
    source: CaptureSource,
    frame_rate: f64,
    origin_qpc: f64,
    sink: crate::platform_windows::SharedSink,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<(), CaptureError>>,
) {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    // Without an apartment, every WinRT call below fails with
    // CO_E_NOTINITIALIZED. Hold the guard for the whole capture lifetime.
    let _runtime = match RoGuard::init(RO_INIT_MULTITHREADED) {
        Ok(guard) => guard,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let mut capture = match ScreenCapture::open(source) {
        Ok(capture) => {
            let _ = ready.send(Ok(()));
            capture
        }
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let interval = 1.0 / frame_rate.clamp(1.0, 240.0);
    let mut last_sent = f64::NEG_INFINITY;
    let mut skipped = 0_u64;
    while !stop.load(Ordering::Relaxed) {
        match capture.try_next_frame() {
            Ok(Some(frame)) => {
                if frame.pts_secs - last_sent < interval - 1e-6 {
                    skipped += 1;
                    continue;
                }
                last_sent = frame.pts_secs;
                crate::platform_windows::deliver(
                    &sink,
                    CapturedFrame {
                        timestamp: (frame.pts_secs - origin_qpc).max(0.0),
                        kind: crate::AssetKind::Screen,
                        width: frame.width,
                        height: frame.height,
                        rgba: frame.rgba,
                    },
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(error) => {
                tracing::error!(%error, "WGC capture stopped");
                break;
            }
        }
    }
    tracing::info!("WGC capture stopped ({skipped} frames paced out)");
}

// ---------------------------------------------------------------------------
// System picker (`GraphicsCapturePicker`) on a dedicated STA thread
// ---------------------------------------------------------------------------

/// RAII guard for `RoInitialize` / `RoUninitialize` on the current thread.
struct RoGuard {
    owns: bool,
}

impl RoGuard {
    fn init(apartment: RO_INIT_TYPE) -> Result<Self, CaptureError> {
        // SAFETY: RoInitialize takes no pointer arguments; the caller keeps
        // the guard alive for exactly the period the thread uses WinRT.
        match unsafe { RoInitialize(apartment) } {
            Ok(()) => Ok(Self { owns: true }),
            Err(error) if error.code() == RPC_E_CHANGED_MODE => {
                // The thread already runs in the other apartment model; COM
                // is usable, but this guard must not uninitialise it.
                tracing::warn!(
                    %error,
                    "Windows runtime already initialised in a different apartment mode"
                );
                Ok(Self { owns: false })
            }
            Err(error) => Err(start(format!(
                "the Windows runtime could not be initialised for capture: {error}"
            ))),
        }
    }
}

impl Drop for RoGuard {
    fn drop(&mut self) {
        if self.owns {
            // SAFETY: this thread initialised the runtime in `init` and has
            // not uninitialised it since.
            unsafe { RoUninitialize() };
        }
    }
}

/// Shows the native Windows screen/window picker and returns the chosen item.
///
/// Runs entirely on a spawned STA thread with its own message pump, so the
/// caller's thread (and the UI) are never blocked by the dialog's pumping,
/// and the dialog itself stays responsive because its thread dispatches
/// messages while waiting. Returns [`CaptureError::Cancelled`] when the user
/// dismisses the dialog.
pub(crate) fn pick_item_blocking() -> Result<GraphicsCaptureItem, CaptureError> {
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let picker_thread = std::thread::Builder::new()
        .name("ezdit-wgc-picker".to_owned())
        .spawn(move || {
            let result = pick_item_on_picker_thread();
            let _ = result_tx.send(result);
        })
        .map_err(|error| {
            start(format!(
                "the screen picker thread could not start: {error}. \
                 Close other apps and try again."
            ))
        })?;
    let result = result_rx.recv().unwrap_or_else(|_| {
        Err(start(
            "the screen picker closed without a result; try recording again.",
        ))
    });
    let _ = picker_thread.join();
    result
}

fn pick_item_on_picker_thread() -> Result<GraphicsCaptureItem, CaptureError> {
    let _runtime = RoGuard::init(RO_INIT_SINGLETHREADED)?;
    let picker =
        GraphicsCapturePicker::new().map_err(|error| win("GraphicsCapturePicker::new", error))?;
    let initialize_with_window: IInitializeWithWindow = picker
        .cast()
        .map_err(|error| win("GraphicsCapturePicker::cast(IInitializeWithWindow)", error))?;

    // The picker dialog needs an owner window on this thread. Prefer the
    // application's foreground window; fall back to a hidden helper window
    // owned by this thread when nothing is in the foreground.
    // SAFETY: GetForegroundWindow only reads a handle; it is used solely as
    // the picker owner, never dereferenced.
    let foreground = unsafe { GetForegroundWindow() };
    let mut helper_window: Option<HelperWindow> = None;
    let owner = if foreground.is_invalid() {
        let helper = HelperWindow::create()?;
        let hwnd = helper.hwnd;
        helper_window = Some(helper);
        hwnd
    } else {
        foreground
    };
    // SAFETY: `owner` is a live HWND for the whole pick (the helper window is
    // destroyed only after `helper_window` drops below, after the wait).
    unsafe { initialize_with_window.Initialize(owner) }
        .map_err(|error| win("IInitializeWithWindow::Initialize", error))?;

    let operation = picker
        .PickSingleItemAsync()
        .map_err(|error| win("GraphicsCapturePicker::PickSingleItemAsync", error))?;

    // Pump this thread's messages until the operation completes: the dialog
    // is a real window on this thread and the async completion is marshalled
    // through the STA, so starving the queue would freeze the dialog.
    let picked = loop {
        pump_thread_messages();
        match operation.Status() {
            Ok(AsyncStatus::Completed) => {
                break match operation.GetResults() {
                    // A dismissed dialog completes with a null item, which
                    // the bindings surface as an empty error.
                    Ok(item) => Ok(item),
                    Err(error) => {
                        tracing::debug!(%error, "capture picker returned no item (user cancelled)");
                        Err(CaptureError::Cancelled)
                    }
                };
            }
            Ok(AsyncStatus::Canceled) => break Err(CaptureError::Cancelled),
            Ok(AsyncStatus::Error) => {
                let code = operation
                    .ErrorCode()
                    .map(|code| format!("{code:?}"))
                    .unwrap_or_else(|_| "unknown error".to_owned());
                break Err(start(format!(
                    "the screen picker failed ({code}); try recording again."
                )));
            }
            Ok(AsyncStatus::Started) => {}
            Ok(other) => {
                tracing::warn!(status = ?other, "unexpected capture picker status");
            }
            Err(error) => break Err(win("IAsyncOperation::Status", error)),
        }
        // SAFETY: QS_ALLINPUT waits on this thread's queue with no handles;
        // it wakes early for input/completion messages, then we re-poll.
        unsafe {
            MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
        }
    };
    // Destroy the helper window (if any) on this thread before uninitialising.
    drop(helper_window);
    picked
}

/// Dispatches every message currently queued on this thread.
fn pump_thread_messages() {
    loop {
        let mut message = MSG::default();
        // SAFETY: `message` is a valid out-parameter; `None` reads this
        // thread's own queue, removing each message for dispatch below.
        let has_message = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
        if !has_message.as_bool() || message.message == WM_QUIT {
            break;
        }
        // SAFETY: `message` was just filled by PeekMessageW on this thread.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// A hidden top-level window owned by the picker thread, used as the picker
/// dialog's owner when the app has no foreground window.
struct HelperWindow {
    hwnd: HWND,
    registered_class: bool,
    instance: HINSTANCE,
}

impl HelperWindow {
    fn create() -> Result<Self, CaptureError> {
        let class_name = helper_class_name();
        // SAFETY: a null module name asks for the current module, whose handle
        // is then only used as the window-class instance.
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }
            .map_err(|error| win("GetModuleHandleW", error))?;
        let instance = HINSTANCE(module.0);
        let window_class = WNDCLASSW {
            lpfnWndProc: Some(picker_window_proc),
            hInstance: instance,
            lpszClassName: class_name,
            ..WNDCLASSW::default()
        };
        // SAFETY: `window_class` is a fully initialised stack value for the call.
        let atom = unsafe { RegisterClassW(&window_class) };
        let registered_class = atom != 0;
        if !registered_class {
            // Most likely ERROR_CLASS_ALREADY_EXISTS from an earlier pick in
            // this process; CreateWindowExW below is the real test.
            tracing::debug!("picker helper window class was already registered");
        }
        // SAFETY: all handles are optional/owned here, the style constants are
        // valid, and the (invisible, unshown) window needs no parent or menu.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                windows::core::w!("ScreenFast capture picker"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .map_err(|error| win("CreateWindowExW(picker helper)", error))?;
        Ok(Self {
            hwnd,
            registered_class,
            instance,
        })
    }
}

impl Drop for HelperWindow {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            // SAFETY: the window was created by this thread and not yet destroyed.
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
        if self.registered_class {
            // SAFETY: the class was registered by `create` with this instance.
            let _ = unsafe { UnregisterClassW(helper_class_name(), Some(self.instance)) };
        }
    }
}

fn helper_class_name() -> PCWSTR {
    windows::core::w!("ScreenFastCapturePickerWindow")
}

unsafe extern "system" fn picker_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: forwarding unhandled messages to the default procedure is the
    // documented contract for a window procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn win(call: &'static str, error: windows::core::Error) -> CaptureError {
    tracing::debug!(call, %error, "Windows call failed");
    start(format!("the capture API failed in {call}: {error}"))
}

fn start(message: impl Into<String>) -> CaptureError {
    CaptureError::Start {
        message: message.into(),
    }
}
