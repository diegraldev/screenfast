//! PipeWire screen capture: one worker thread, one stream, RGBA frames into the session sink.
//!
//! The portal hands over a node id and a remote fd. A dedicated thread owns the PipeWire main loop
//! (the loop types are `!Send`, so it cannot live on the caller's thread), negotiates the raw
//! format, converts each buffer to RGBA, and forwards it. Both CPU-mapped (`MemFd`/`MemPtr`) and
//! DMA-BUF buffers are supported; the manager is asked for 60 fps, but damage-driven compositors
//! simply deliver fewer frames, and the encoder interpolates timestamps.
//!
//! Cursor metadata (`SPA_META_Cursor`) is read on the same pass and pushed into
//! [`CursorTelemetry`]. Presses never come from here: the portal describes position only.
//!
//! Compositors that negotiate metadata mode but never send the meta leave the cursor
//! burned into the pixels (embedded mode), so converted frames are also handed to a
//! cursor-vision thread
//! (latest-frame mailbox, every frame) whose detections land in the same telemetry handle. Hand-off
//! stops permanently once a real SPA sample arrives, so compositors that do emit metadata pay
//! nothing beyond one emptiness check per frame. In embedded mode the editor draws its own
//! styled cursor, so the OS arrow must not survive in the pixels: with erase enabled the
//! capture thread detects inline on the frame itself and erases at that frame's tip before
//! forwarding (an earlier design erased at the vision thread's latest detection, which
//! lagged the moving cursor by the detector latency and left it visible trailing the styled
//! one), while the detection still lands in the telemetry handle for fusion.

use crate::platform::linux::cursor::{
    CursorMetadataMode, CursorSample, CursorTelemetry, normalize,
};
use crate::platform::linux::dmabuf::DmaBufMap;
use crate::platform::linux::pixel::{PixelFormat, to_rgba};
use crate::platform::linux::portal::{self, PortalSource};
use crate::{AssetKind, CaptureError, CapturedFrame, Clock, FrameSink};
use pipewire as pw;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tracing::{debug, info, warn};

/// How long `spawn` waits for the portal picker and the stream connection.
///
/// Matches the portal's own 180 s picker timeout plus room for PipeWire to negotiate.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(210);
/// How often the main loop checks for a stop request.
const STOP_POLL: Duration = Duration::from_millis(100);
/// Seconds between frames handed to the cursor-vision thread. Zero hands off every frame:
/// the capacity-one mailbox drops what the detector cannot keep up with, and tracking at
/// full rate is what lets the capture thread erase the native cursor frame-by-frame.
const VISION_INTERVAL: f64 = 0.0;

/// One message to the cursor-vision thread.
enum VisionMsg {
    /// A converted RGBA screen frame and its take-relative timestamp.
    Frame {
        /// Take epoch the frame belongs to; frames from before the last reset are dropped.
        epoch: u64,
        /// Seconds since the first recorded frame (the SPA sample clock).
        t: f64,
        /// Tightly packed RGBA pixels.
        rgba: Vec<u8>,
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
    },
    /// The take restarted: forget the previous frame and last detection.
    Reset {
        /// The new take epoch.
        epoch: u64,
    },
}

/// Builds the capture detector: strict 0.8 floor (see `vision_loop`), plus the
/// active theme's full Xcursor shape bank when one was loaded.
fn make_cursor_detector(
    bank: Option<Arc<ezdit_telemetry::TemplateBank>>,
) -> ezdit_telemetry::CursorDetector {
    let options = ezdit_telemetry::CursorVisionOptions {
        min_confidence: 0.8,
        ..ezdit_telemetry::CursorVisionOptions::default()
    };
    match bank {
        Some(bank) => ezdit_telemetry::CursorDetector::with_template_bank(options, bank),
        None => ezdit_telemetry::CursorDetector::new(options),
    }
}

/// Runs the cursor-vision detector until the hand-off sender drops.
fn vision_loop(
    receiver: Receiver<VisionMsg>,
    cursor: CursorTelemetry,
    bank: Option<Arc<ezdit_telemetry::TemplateBank>>,
) {
    // A strict floor: with the cursor hidden from the pixels (metadata mode on a compositor
    // that never sends the meta, e.g. niri) the detector otherwise happily locks onto
    // arrow-like artwork at ~0.65 confidence and would poison the track with static false
    // anchors. A real embedded cursor (white fill, dark outline) matches far above this.
    let mut detector = make_cursor_detector(bank);
    let mut epoch = 0_u64;
    while let Ok(message) = receiver.recv() {
        match message {
            VisionMsg::Reset { epoch: new_epoch } => {
                epoch = new_epoch;
                detector.reset();
            }
            VisionMsg::Frame {
                epoch: frame_epoch,
                t,
                rgba,
                width,
                height,
            } if frame_epoch == epoch => {
                let frame = ezdit_telemetry::Frame {
                    data: rgba,
                    width: width as usize,
                    height: height as usize,
                };
                if let Some(detection) = detector.detect(&frame) {
                    cursor.push_vision(CursorSample {
                        t,
                        x: detection.x,
                        y: detection.y,
                        screen_x: detection.x * f64::from(width),
                        screen_y: detection.y * f64::from(height),
                        visible: true,
                        shape: Some(detection.shape),
                    });
                }
            }
            // A frame from before the last reset: its timestamp belongs to the picker or a
            // previous take, so it must not leak detections into this one.
            VisionMsg::Frame { .. } => {}
        }
    }
}

/// What the capture thread opens and how it timestamps the frames.
pub(crate) struct CaptureOptions {
    pub(crate) source: PortalSource,
    pub(crate) frame_rate: f64,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) cursor: CursorTelemetry,
    /// Erase the burned-in native cursor (embedded mode) once vision has located it.
    pub(crate) erase_native_cursor: bool,
    /// Active-theme Xcursor bank (all shapes, deduplicated) for the detectors.
    pub(crate) cursor_bank: Option<Arc<ezdit_telemetry::TemplateBank>>,
}

/// A running screen-capture thread.
pub(crate) struct CaptureControl {
    stop: Sender<()>,
    begin: Sender<()>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl CaptureControl {
    /// Starts the PipeWire worker and waits until the stream is connected.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when PipeWire cannot be initialised or the stream cannot be
    /// connected, and [`CaptureError::State`] when the worker thread cannot be spawned.
    pub(crate) fn spawn(options: CaptureOptions, sink: FrameSink) -> Result<Self, CaptureError> {
        let (stop_tx, stop_rx) = channel::<()>();
        let (begin_tx, begin_rx) = channel::<()>();
        let (ready_tx, ready_rx) = channel::<Result<(), CaptureError>>();
        let thread = std::thread::Builder::new()
            .name("ezdit-pipewire".to_owned())
            .spawn(move || run(options, sink, stop_rx, begin_rx, ready_tx))
            .map_err(|error| CaptureError::Start {
                message: format!("the screen capture thread could not start: {error}"),
            })?;

        match ready_rx.recv_timeout(CONNECT_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                stop: stop_tx,
                begin: begin_tx,
                join: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = stop_tx.send(());
                let _ = thread.join();
                Err(CaptureError::Start {
                    message:
                        "the screen stream did not start in time. Pick the screen again and try."
                            .to_owned(),
                })
            }
        }
    }

    /// Marks the take as started, resetting the frame and cursor origin.
    pub(crate) fn begin_recording(&self) {
        let _ = self.begin.send(());
    }

    /// A clone of the begin-recording channel, for callers that reset the origin when the
    /// webcam delivers its first frame (see `LinuxCaptureBackend::start`).
    pub(crate) fn begin_sender(&self) -> Sender<()> {
        self.begin.clone()
    }

    /// Stops the worker and waits for the thread to exit.
    pub(crate) fn stop(&mut self) {
        if self.join.is_some() {
            let _ = self.stop.send(());
        }
        if let Some(thread) = self.join.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for CaptureControl {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Shared between the format and process callbacks; the loop is single-threaded, so a `RefCell` is
/// enough and avoids a lock in the frame path.
struct Shared {
    clock: Arc<dyn Clock>,
    cursor: CursorTelemetry,
    origin: (i32, i32),
    size_hint: (i32, i32),
    width: u32,
    height: u32,
    format: Option<PixelFormat>,
    modifier: u64,
    first_frame_at: Option<f64>,
    frames: u64,
    skipped: u64,
    logged_unmappable: bool,
    vision_tx: Option<std::sync::mpsc::SyncSender<VisionMsg>>,
    /// Inline detector for same-frame native-cursor erase (embedded mode).
    cursor_detector: ezdit_telemetry::CursorDetector,
    erase_native_cursor: bool,
    /// Last forwarded (already erased) frame, kept so the next frame's masked erase can
    /// restore the exact clean pixels from it when the scene around the cursor is static.
    prev_erased_rgba: Vec<u8>,
    prev_erased_width: u32,
    prev_erased_height: u32,
    take_epoch: u64,
    last_vision_at: f64,
    logged_first_cursor: bool,
    logged_no_cursor_meta: bool,
    /// Theme bank for classifying `SPA_META_Cursor` bitmaps into shapes.
    cursor_bank: Option<Arc<ezdit_telemetry::TemplateBank>>,
    /// Most recent shape classified from a cursor bitmap; carried onto
    /// position-only buffers (which arrive with `bitmap_offset == 0`).
    last_cursor_shape: Option<ezdit_core::CursorShape>,
    logged_first_bitmap: bool,
}

impl Shared {
    fn frame_timestamp(&mut self) -> f64 {
        let now = self.clock.now();
        self.first_frame_at.get_or_insert(now);
        now
    }

    fn cursor_time(&self) -> f64 {
        let now = self.clock.now();
        self.first_frame_at
            .map_or(0.0, |first| (now - first).max(0.0))
    }

    fn stream_size(&self) -> (i32, i32) {
        if self.size_hint.0 > 0 && self.size_hint.1 > 0 {
            self.size_hint
        } else {
            (self.width as i32, self.height as i32)
        }
    }
}

/// The one process-wide Tokio runtime every portal (ashpd/zbus) call runs on.
///
/// ashpd caches a single process-wide `zbus::Connection` in a static spawned on the
/// *first* runtime that touches it. A per-take runtime therefore poisoned the next
/// take: dropping Take 1's runtime killed zbus's background D-Bus I/O task, and
/// Take 2 reused the dead cached connection and hung forever waiting for the picker
/// dialog that never appeared. Keeping one runtime in a static for the process
/// lifetime means the cached connection's driver never dies. The runtime is never
/// dropped (a `static` has no destructor), only borrowed via [`portal_runtime`].
static PORTAL_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// The shared portal runtime, built on first use and kept alive for the process.
///
/// # Errors
///
/// Returns [`CaptureError::Start`] when the runtime cannot be built; nothing is
/// cached in that case, so a later take may retry.
fn portal_runtime() -> Result<&'static tokio::runtime::Runtime, CaptureError> {
    if let Some(runtime) = PORTAL_RUNTIME.get() {
        return Ok(runtime);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|error| CaptureError::Start {
            message: format!("the screen-sharing service could not start: {error}"),
        })?;
    // A racing first caller may have installed its runtime already; ours was
    // never used by ashpd/zbus, so dropping it here is safe and the winner
    // stays installed for the process lifetime.
    let _ = PORTAL_RUNTIME.set(runtime);
    PORTAL_RUNTIME.get().ok_or_else(|| CaptureError::Start {
        message: "the screen-sharing service could not start.".to_owned(),
    })
}

/// Owns the portal session for one take and closes it explicitly on drop.
///
/// ashpd caches one process-wide D-Bus connection and `Session`'s `Drop` does not send the
/// portal `Close` method — dropping the proxy therefore left the previous session
/// alive on the desktop side, tied to the still-open connection. The next take's `Start` then
/// reattached to that live session and the system screen-sharing dialog never appeared again.
/// Closing explicitly (on the shared [`portal_runtime`], which outlives every take) ends the
/// session server-side, so every take negotiates a fresh one and the dialog shows every time.
struct PortalSessionGuard {
    _proxy: ashpd::desktop::screencast::Screencast,
    session: ashpd::desktop::Session<ashpd::desktop::screencast::Screencast>,
}

impl Drop for PortalSessionGuard {
    fn drop(&mut self) {
        let runtime = match portal_runtime() {
            Ok(runtime) => runtime,
            Err(error) => {
                warn!(%error, "the portal runtime is unavailable; the session was not closed");
                return;
            }
        };
        match runtime.block_on(tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.session.close(),
        )) {
            Ok(Ok(())) => info!("portal screen-cast session closed"),
            Ok(Err(error)) => {
                warn!(%error, "the portal screen-cast session could not be closed cleanly");
            }
            Err(_) => {
                warn!("timed out waiting for the portal screen-cast session to close");
            }
        }
    }
}

/// Opens the portal, then runs the PipeWire loop until a stop request arrives.
///
/// All portal work runs on the shared process-wide [`portal_runtime`]: `zbus`
/// keeps the portal session's connection alive on the runtime that first
/// spawned it, so that runtime must outlive every take (see [`PORTAL_RUNTIME`]).
fn run(
    options: CaptureOptions,
    sink: FrameSink,
    stop: Receiver<()>,
    begin: Receiver<()>,
    ready: Sender<Result<(), CaptureError>>,
) {
    let runtime = match portal_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let portal = match runtime.block_on(portal::open(options.source)) {
        Ok(portal) => portal,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    options.cursor.set_mode(portal.cursor_mode);
    let portal::PortalStream {
        node_id,
        origin,
        size,
        fd,
        cursor_mode: _,
        _proxy: proxy,
        _session: session,
    } = portal;
    // Declared before the PipeWire objects below so it drops last on the success path, and on
    // every early return after this point: the guard sends the portal `Close` (see its docs).
    // It deliberately does not own the runtime — `portal_runtime()` outlives the guard.
    let portal_guard = PortalSessionGuard {
        _proxy: proxy,
        session,
    };
    let frame_rate = options.frame_rate;
    let clock = Arc::clone(&options.clock);
    let cursor = options.cursor;
    let vision_cursor = cursor.clone();

    pw::init();
    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(mainloop) => mainloop,
        Err(error) => {
            let _ = ready.send(Err(pipewire_error("the screen capture loop", &error)));
            return;
        }
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(context) => context,
        Err(error) => {
            let _ = ready.send(Err(pipewire_error("the screen capture context", &error)));
            return;
        }
    };
    let core = match context.connect_fd(fd, None) {
        Ok(core) => core,
        Err(error) => {
            let _ = ready.send(Err(pipewire_error("the screen stream", &error)));
            return;
        }
    };
    let stream = match pw::stream::StreamBox::new(
        &core,
        "ezdit-screen",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    ) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = ready.send(Err(pipewire_error("the screen stream", &error)));
            return;
        }
    };

    let shared = Rc::new(RefCell::new(Shared {
        clock,
        cursor,
        origin,
        size_hint: size,
        width: 0,
        height: 0,
        format: None,
        modifier: 0,
        first_frame_at: None,
        frames: 0,
        skipped: 0,
        logged_unmappable: false,
        vision_tx: None,
        cursor_detector: make_cursor_detector(options.cursor_bank.clone()),
        erase_native_cursor: options.erase_native_cursor,
        prev_erased_rgba: Vec::new(),
        prev_erased_width: 0,
        prev_erased_height: 0,
        take_epoch: 0,
        last_vision_at: f64::NEG_INFINITY,
        logged_first_cursor: false,
        logged_no_cursor_meta: false,
        cursor_bank: options.cursor_bank.clone(),
        last_cursor_shape: None,
        logged_first_bitmap: false,
    }));
    let sink = Arc::new(Mutex::new(sink));

    let format_state = Rc::clone(&shared);
    let process_state = Rc::clone(&shared);
    let process_sink = Arc::clone(&sink);
    let listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(|_, _, old, new| {
            debug!("pipewire stream state {old:?} -> {new:?}");
        })
        .param_changed(move |_, _, id, param| {
            if id != pw::spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Some(param) = param else { return };
            apply_format(&format_state, param);
        })
        .process(move |stream, _| {
            process_buffer(stream, &process_state, &process_sink);
        })
        .register();
    let listener = match listener {
        Ok(listener) => listener,
        Err(error) => {
            let _ = ready.send(Err(pipewire_error("the screen stream", &error)));
            return;
        }
    };

    let (Some(format_bytes), Some(meta_bytes)) = (build_format_pod(frame_rate), build_meta_pods())
    else {
        let _ = ready.send(Err(CaptureError::Start {
            message: "the screen stream could not describe its video format; try another screen."
                .to_owned(),
        }));
        return;
    };
    let Some(format_pod) = pw::spa::pod::Pod::from_bytes(&format_bytes) else {
        let _ = ready.send(Err(CaptureError::Start {
            message: "the screen stream could not describe its video format; try another screen."
                .to_owned(),
        }));
        return;
    };
    let meta_pods: Vec<&pw::spa::pod::Pod> = meta_bytes
        .iter()
        .filter_map(|bytes| pw::spa::pod::Pod::from_bytes(bytes))
        .collect();
    if meta_pods.len() != meta_bytes.len() {
        let _ = ready.send(Err(CaptureError::Start {
            message: "the screen stream could not describe its video format; try another screen."
                .to_owned(),
        }));
        return;
    }
    let mut connect_params: Vec<&pw::spa::pod::Pod> = vec![format_pod];
    connect_params.extend(meta_pods);
    if let Err(error) = stream.connect(
        pw::spa::utils::Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut connect_params,
    ) {
        let _ = ready.send(Err(pipewire_error("the screen stream", &error)));
        return;
    }
    info!(node = node_id, "pipewire screen stream connected");

    // Cursor vision runs on its own thread fed by a latest-frame mailbox of capacity one:
    // detection latency can never back-pressure the PipeWire loop, and a busy detector simply
    // drops hand-offs. It idles cheaply once SPA samples arrive (no more hand-off).
    let (vision_tx, vision_rx) = sync_channel::<VisionMsg>(1);
    let vision_bank = options.cursor_bank.clone();
    let mut vision_handle = std::thread::Builder::new()
        .name("ezdit-cursor-vision".to_owned())
        .spawn(move || vision_loop(vision_rx, vision_cursor, vision_bank))
        .ok();
    if vision_handle.is_some() {
        shared.borrow_mut().vision_tx = Some(vision_tx);
    }

    let quit = mainloop.clone();
    let timer_state = Rc::clone(&shared);
    let timer = mainloop.loop_().add_timer(move |_| {
        match stop.try_recv() {
            Ok(()) | Err(TryRecvError::Disconnected) => {
                quit.quit();
                return;
            }
            Err(TryRecvError::Empty) => {}
        }
        if begin.try_recv().is_ok() {
            // Drop frames and cursor samples from the picker/countdown so timeline and input
            // timestamps both start at the first recorded frame.
            let mut state = timer_state.borrow_mut();
            state.first_frame_at = None;
            state.frames = 0;
            state.last_vision_at = f64::NEG_INFINITY;
            state.logged_first_cursor = false;
            state.logged_no_cursor_meta = false;
            state.last_cursor_shape = None;
            state.logged_first_bitmap = false;
            state.cursor.begin_take();
            state.cursor_detector.reset();
            state.prev_erased_rgba.clear();
            state.prev_erased_width = 0;
            state.prev_erased_height = 0;
            state.take_epoch += 1;
            if let Some(tx) = state.vision_tx.as_ref() {
                let _ = tx.try_send(VisionMsg::Reset {
                    epoch: state.take_epoch,
                });
            }
        }
    });
    let _ = timer.update_timer(Some(STOP_POLL), Some(STOP_POLL));

    if ready.send(Ok(())).is_err() {
        return;
    }
    mainloop.run();

    drop(timer);
    drop(listener);
    drop(stream);
    // Dropping the hand-off sender ends the vision thread; join it so no detector outlives the take.
    shared.borrow_mut().vision_tx.take();
    if let Some(handle) = vision_handle.take() {
        let _ = handle.join();
    }
    let shared = shared.borrow();
    info!(
        frames = shared.frames,
        skipped = shared.skipped,
        "pipewire screen capture finished"
    );
    drop(shared);
    // Sends the portal `Close` on the shared runtime, then drops the proxy
    // (see PortalSessionGuard). The runtime itself is never dropped.
    drop(portal_guard);
}

/// Applies a negotiated PipeWire format to the shared capture state.
fn apply_format(state: &Rc<RefCell<Shared>>, param: &pw::spa::pod::Pod) {
    use pw::spa::param::format::MediaSubtype;
    use pw::spa::param::format::MediaType;
    use pw::spa::param::video::VideoInfoRaw;

    let Ok((media_type, subtype)) = pw::spa::param::format_utils::parse_format(param) else {
        return;
    };
    if media_type != MediaType::Video || subtype != MediaSubtype::Raw {
        return;
    }
    let mut info = VideoInfoRaw::default();
    if let Err(error) = info.parse(param) {
        warn!(%error, "the screen stream sent an unreadable video format");
        return;
    }
    let Some(format) = pixel_format(info.format()) else {
        warn!(
            format = ?info.format(),
            "the screen stream uses a pixel format ezdit cannot convert"
        );
        return;
    };
    let size = info.size();
    let mut state = state.borrow_mut();
    state.width = size.width;
    state.height = size.height;
    state.format = Some(format);
    state.modifier = info.modifier();
    if state.size_hint.0 <= 0 {
        state.size_hint = (size.width as i32, size.height as i32);
    }
    info!(
        width = size.width,
        height = size.height,
        format = ?info.format(),
        modifier = state.modifier,
        "screen format negotiated"
    );
}

/// Extracts one buffer, records its cursor metadata, and forwards RGBA pixels.
fn process_buffer(
    stream: &pw::stream::Stream,
    state: &Rc<RefCell<Shared>>,
    sink: &Arc<Mutex<FrameSink>>,
) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };

    let mut state = state.borrow_mut();
    if state.width == 0 || state.height == 0 {
        return;
    }

    if let Some(meta) = buffer.find_meta::<pw::spa::buffer::meta::MetaCursor>() {
        let position = meta.position();
        if let Some((x, y, screen_x, screen_y)) =
            normalize((position.x, position.y), state.origin, state.stream_size())
        {
            let t = state.cursor_time();
            if !state.logged_first_cursor {
                state.logged_first_cursor = true;
                info!(x, y, "first SPA_META_Cursor sample received");
            }
            // A fresh bitmap (producer sets bitmap_offset only when the cursor
            // appearance changed) names the current shape; position-only
            // buffers carry the last classified shape forward.
            if let Some(shape) = classify_cursor_bitmap(state.cursor_bank.as_deref(), meta) {
                state.last_cursor_shape = Some(shape);
            }
            if meta.bitmap().is_some_and(|bitmap| bitmap.is_valid()) && !state.logged_first_bitmap {
                state.logged_first_bitmap = true;
                let hotspot = meta.hotspot();
                if let Some(bitmap) = meta.bitmap() {
                    let size = bitmap.size();
                    info!(
                        hotspot_x = hotspot.x,
                        hotspot_y = hotspot.y,
                        bitmap_w = size.width,
                        bitmap_h = size.height,
                        shape = ?state.last_cursor_shape,
                        "first SPA_META_Cursor bitmap received"
                    );
                }
            }
            state.cursor.push(CursorSample {
                t,
                x,
                y,
                screen_x,
                screen_y,
                visible: meta.is_valid(),
                shape: state.last_cursor_shape,
            });
        }
    }

    let Some(format) = state.format else {
        return;
    };
    let width = state.width;
    let height = state.height;
    let stride_hint = format.row_bytes(width) as i32;
    let datas = buffer.datas_mut();
    let Some(data) = datas.first_mut() else {
        return;
    };
    let fd = data.fd();
    let chunk_offset = data.chunk().offset() as usize;
    let chunk_size = data.chunk().size() as usize;
    let chunk_stride = data.chunk().stride();

    let converted = if let Some(bytes) = data.data() {
        let end = chunk_offset.saturating_add(chunk_size).min(bytes.len());
        let source = if chunk_offset < end {
            &bytes[chunk_offset..end]
        } else {
            &bytes[..0]
        };
        to_rgba(format, source, width, height, chunk_stride)
    } else {
        if state.modifier != 0 {
            state.skipped += 1;
            if !state.logged_unmappable {
                state.logged_unmappable = true;
                warn!(
                    modifier = state.modifier,
                    "the screen uses a tiled GPU buffer; ezdit cannot read it until a linear stream is offered"
                );
            }
            return;
        }
        let len = format.frame_len(width, height);
        match DmaBufMap::map(fd, len) {
            Ok(mapping) => to_rgba(format, mapping.as_slice(), width, height, stride_hint),
            Err(error) => {
                state.skipped += 1;
                if !state.logged_unmappable {
                    state.logged_unmappable = true;
                    warn!(%error, "mapping the screen's DMA-BUF failed");
                }
                return;
            }
        }
    };

    let mut rgba = match converted {
        Ok(rgba) => rgba,
        Err(error) => {
            state.skipped += 1;
            if state.skipped <= 3 {
                warn!(%error, "dropping an unconvertible screen frame");
            }
            return;
        }
    };

    let timestamp = state.frame_timestamp();
    state.frames += 1;
    let first = state.frames == 1;
    if state.frames == 180
        && !state.logged_no_cursor_meta
        && state.cursor.mode().uses_metadata()
        && !state.cursor.has_samples()
    {
        state.logged_no_cursor_meta = true;
        warn!(
            "the compositor negotiated cursor metadata but has sent none; \
             recovering the cursor from the captured pixels instead"
        );
    }
    // Hand this frame to cursor vision only while no SPA sample has ever arrived (every
    // frame; the capacity-one mailbox sheds what the detector cannot keep up with). The
    // clone is the price of keeping detection off the PipeWire loop.
    let vision_t = state.cursor_time();
    // Embedded mode with erase enabled (niri): detect inline on this very frame and erase
    // at this frame's tip before forwarding. The previous design erased at the vision
    // thread's *latest* detection, which lagged the moving cursor by the detector's whole
    // latency — the OS arrow stayed visible trailing the editor's cursor and the patch
    // smeared wherever the arrow used to be. Inline detection pushes the same telemetry
    // sample the vision thread would have, so the hand-off is skipped in this mode.
    let inline_erase = state.erase_native_cursor
        && state.cursor.mode() == CursorMetadataMode::Embedded
        && !state.cursor.has_samples();
    let vision_handoff = if !inline_erase
        && state.vision_tx.is_some()
        && !state.cursor.has_samples()
        && vision_t - state.last_vision_at >= VISION_INTERVAL
    {
        state.last_vision_at = vision_t;
        state
            .vision_tx
            .clone()
            .map(|tx| (tx, state.take_epoch, rgba.clone()))
    } else {
        None
    };
    if inline_erase {
        if let Some(detection) =
            state
                .cursor_detector
                .detect_rgba(&rgba, width as usize, height as usize)
        {
            let tip_x = detection.x * f64::from(width);
            let tip_y = detection.y * f64::from(height);
            state.cursor.push_vision(CursorSample {
                t: vision_t,
                x: detection.x,
                y: detection.y,
                screen_x: tip_x,
                screen_y: tip_y,
                visible: true,
                shape: Some(detection.shape),
            });
            // Size the mask to the matched glyph: template width/height are working-frame
            // pixels at the 960 px width, so full-res glyph ≈ working size × factor.
            // When the match came from the theme bank the mask is that glyph's exact
            // alpha (I-beam, resize arrows, busy clock…), not a built-in silhouette.
            // Erasure restores exact pixels from the previous erased frame when the
            // scene around the cursor is static.
            let factor = (f64::from(width) / 960.0).ceil().max(1.0);
            let dest_w = (detection.width_px * factor).round().clamp(8.0, 160.0) as usize;
            let dest_h = (detection.height_px * factor).round().clamp(8.0, 160.0) as usize;
            let exact_mask = state
                .cursor_detector
                .erasure_mask(&detection, dest_w, dest_h);
            let previous = (state.prev_erased_width == width
                && state.prev_erased_height == height
                && state.prev_erased_rgba.len() == rgba.len())
            .then_some(state.prev_erased_rgba.as_slice());
            match exact_mask {
                Some(glyph) => crate::session::erase_native_cursor_with_mask_temporal(
                    &mut rgba,
                    previous,
                    width,
                    height,
                    tip_x,
                    tip_y,
                    &glyph,
                    dest_w,
                    dest_h,
                    detection.hotspot_x,
                    detection.hotspot_y,
                    dest_w as f64,
                    dest_h as f64,
                ),
                None => crate::session::erase_native_cursor_masked_temporal(
                    &mut rgba,
                    previous,
                    width,
                    height,
                    tip_x,
                    tip_y,
                    detection.shape,
                    detection.hotspot_x,
                    detection.hotspot_y,
                    dest_w as f64,
                ),
            }
        }
    } else if state.erase_native_cursor
        && state.cursor.mode() == CursorMetadataMode::Embedded
        && let Some(tip) = state.cursor.latest_vision()
        && tip.t >= vision_t - 0.1
    {
        // Vision-thread detection from a just-received frame: erase there tight-masked
        // rather than leaving the OS arrow behind. The recency guard stops this from
        // erasing at a stale position forever once SPA samples take over (the previous
        // behaviour smeared a square at the frozen spot on every following frame).
        crate::session::erase_native_cursor_rgba(
            &mut rgba,
            width,
            height,
            tip.x * f64::from(width),
            tip.y * f64::from(height),
        );
    }
    if state.erase_native_cursor && state.cursor.mode() == CursorMetadataMode::Embedded {
        if state.prev_erased_width != width || state.prev_erased_height != height {
            state
                .prev_erased_rgba
                .resize((width as usize) * (height as usize) * 4, 0);
            state.prev_erased_width = width;
            state.prev_erased_height = height;
        }
        state.prev_erased_rgba.copy_from_slice(&rgba);
    }
    drop(state);

    if let Some((tx, epoch, frame_rgba)) = vision_handoff {
        let _ = tx.try_send(VisionMsg::Frame {
            epoch,
            t: vision_t,
            rgba: frame_rgba,
            width,
            height,
        });
    }
    if first {
        info!(width, height, "first screen frame captured");
    }
    let frame = CapturedFrame {
        timestamp,
        kind: AssetKind::Screen,
        width,
        height,
        rgba,
    };
    if let Ok(mut sink) = sink.lock() {
        sink(frame);
    }
}

/// Converts a `SPA_META_Cursor` bitmap to tightly packed straight RGBA.
/// Handles the 4-byte formats producers actually send (niri sends BGRA);
/// `x` padding bytes read as opaque. Returns `None` for other formats,
/// negative-stride (bottom-up) bitmaps, or implausible dimensions.
fn bitmap_to_rgba(bitmap: &pw::spa::buffer::meta::MetaBitmap) -> Option<(Vec<u8>, u32, u32)> {
    use pw::spa::param::video::VideoFormat;
    let size = bitmap.size();
    let (width, height) = (size.width, size.height);
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let stride = bitmap.stride();
    if stride <= 0 || (stride as u32) < width * 4 {
        return None;
    }
    // Channel indices of R, G, B, A within each 4-byte pixel, by format name
    // (SPA format names spell the in-memory byte order).
    let (r, g, b, a): (usize, usize, usize, Option<usize>) = match bitmap.format() {
        VideoFormat::BGRA => (2, 1, 0, Some(3)),
        VideoFormat::BGRx => (2, 1, 0, None),
        VideoFormat::RGBA => (0, 1, 2, Some(3)),
        VideoFormat::RGBx => (0, 1, 2, None),
        VideoFormat::ARGB => (1, 2, 3, Some(0)),
        VideoFormat::ABGR => (3, 2, 1, Some(0)),
        VideoFormat::xRGB => (1, 2, 3, None),
        VideoFormat::xBGR => (3, 2, 1, None),
        _ => return None,
    };
    let data = bitmap.bitmap_data()?;
    let stride = stride as usize;
    if data.len() < stride * height as usize {
        return None;
    }
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in data.chunks(stride).take(height as usize) {
        if row.len() < width as usize * 4 {
            break;
        }
        for pixel in row[..width as usize * 4].as_chunks::<4>().0 {
            rgba.push(pixel[r]);
            rgba.push(pixel[g]);
            rgba.push(pixel[b]);
            rgba.push(a.map_or(255, |alpha| pixel[alpha]));
        }
    }
    if rgba.len() == width as usize * height as usize * 4 {
        Some((rgba, width, height))
    } else {
        None
    }
}

/// Names the cursor shape in a fresh `SPA_META_Cursor` bitmap by matching it
/// against the active theme bank. `None` when the buffer carries no new
/// bitmap, no bank is loaded, or the bitmap matches nothing confidently.
fn classify_cursor_bitmap(
    bank: Option<&ezdit_telemetry::TemplateBank>,
    meta: &pw::spa::buffer::meta::MetaCursor,
) -> Option<ezdit_core::CursorShape> {
    let bank = bank?;
    let bitmap = meta.bitmap()?;
    if !bitmap.is_valid() {
        return None;
    }
    let (rgba, width, height) = bitmap_to_rgba(bitmap)?;
    let (name, _error) = bank.classify_rgba(&rgba, width, height)?;
    Some(ezdit_telemetry::classify_cursor_name(&name))
}

/// Serialises the format pod that asks the manager for BGRx at the requested rate.
fn build_format_pod(frame_rate: f64) -> Option<Vec<u8>> {
    use pw::spa::param::format::FormatProperties;
    use pw::spa::param::video::VideoFormat;
    use pw::spa::pod::property;
    use pw::spa::utils::{Fraction, Rectangle, SpaTypes};

    let fps = frame_rate.clamp(1.0, 240.0).round() as u32;
    let format = pw::spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        pw::spa::param::ParamType::EnumFormat,
        property!(
            FormatProperties::MediaType,
            Id,
            pw::spa::param::format::MediaType::Video
        ),
        property!(
            FormatProperties::MediaSubtype,
            Id,
            pw::spa::param::format::MediaSubtype::Raw
        ),
        property!(FormatProperties::VideoFormat, Id, VideoFormat::BGRx),
        property!(FormatProperties::VideoModifier, Long, 0_i64),
        property!(
            FormatProperties::VideoMaxFramerate,
            Fraction,
            Fraction { num: fps, denom: 1 }
        ),
        property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 7680,
                height: 4320
            }
        ),
    );
    serialise_pod(pw::spa::pod::Value::Object(format))
}

/// Cursor meta size that holds the cursor struct, the bitmap struct and a
/// `width`×`height` RGBA bitmap — OBS Studio's `CURSOR_META_SIZE`.
/// The bitmap follows `spa_meta_cursor` in the same allocation, so asking for
/// merely `sizeof(spa_meta_cursor)` (the previous value) leaves no room for
/// it: producers that honour the negotiated size then never attach a usable
/// `SPA_META_Cursor`, which is why niri metadata mode showed no samples.
const fn cursor_meta_size(width: i32, height: i32) -> i32 {
    (std::mem::size_of::<pw::spa::sys::spa_meta_cursor>()
        + std::mem::size_of::<pw::spa::sys::spa_meta_bitmap>()
        + (width * height * 4) as usize) as i32
}

/// `(default, min, max)` cursor meta sizes negotiated with the producer,
/// matching OBS Studio: prefer room for a 64×64 cursor, accept anything from
/// a 1×1 placeholder up to 1024×1024.
const fn cursor_meta_range() -> (i32, i32, i32) {
    (
        cursor_meta_size(64, 64),
        cursor_meta_size(1, 1),
        cursor_meta_size(1024, 1024),
    )
}

/// Serialises the metadata pods that ask for header and cursor metadata on
/// every buffer: one `ObjectParamMeta` per meta type, as OBS Studio sends.
/// (A single object carrying two `SPA_PARAM_META_type`/`size` pairs is not
/// reliably parsed by producers — property lookup finds the first pair.)
fn build_meta_pods() -> Option<Vec<Vec<u8>>> {
    use pw::spa::pod::{ChoiceValue, Property, Value};
    use pw::spa::sys;
    use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Id, SpaTypes};

    let header = pw::spa::pod::object!(
        SpaTypes::ObjectParamMeta,
        pw::spa::param::ParamType::Meta,
        Property::new(
            sys::SPA_PARAM_META_type,
            Value::Id(Id(sys::SPA_META_Header))
        ),
        Property::new(
            sys::SPA_PARAM_META_size,
            Value::Int(std::mem::size_of::<sys::spa_meta_header>() as i32)
        ),
    );
    let (default, min, max) = cursor_meta_range();
    let cursor = pw::spa::pod::object!(
        SpaTypes::ObjectParamMeta,
        pw::spa::param::ParamType::Meta,
        Property::new(
            sys::SPA_PARAM_META_type,
            Value::Id(Id(sys::SPA_META_Cursor))
        ),
        Property::new(
            sys::SPA_PARAM_META_size,
            Value::Choice(ChoiceValue::Int(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range { default, min, max },
            )))
        ),
    );
    Some(vec![
        serialise_pod(pw::spa::pod::Value::Object(header))?,
        serialise_pod(pw::spa::pod::Value::Object(cursor))?,
    ])
}

/// Serialises one pod, returning the raw bytes the connection call borrows.
fn serialise_pod(value: pw::spa::pod::Value) -> Option<Vec<u8>> {
    pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &value)
        .ok()
        .map(|(cursor, _)| cursor.into_inner())
}

/// Maps PipeWire's video format enum onto the converter.
fn pixel_format(format: pw::spa::param::video::VideoFormat) -> Option<PixelFormat> {
    use pw::spa::param::video::VideoFormat;
    match format {
        VideoFormat::BGRx => Some(PixelFormat::Bgrx),
        VideoFormat::BGRA => Some(PixelFormat::Bgra),
        VideoFormat::RGBx => Some(PixelFormat::Rgbx),
        VideoFormat::RGBA => Some(PixelFormat::Rgba),
        VideoFormat::RGB => Some(PixelFormat::Rgb),
        VideoFormat::I420 => Some(PixelFormat::I420),
        VideoFormat::YUY2 => Some(PixelFormat::Yuy2),
        _ => None,
    }
}

/// Wraps a PipeWire failure in an actionable capture error.
fn pipewire_error(action: &str, error: &pw::Error) -> CaptureError {
    CaptureError::Start {
        message: format!(
            "{action} could not start: {error}. Restart your desktop session and try again."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_runtime_is_one_shared_process_wide_runtime() {
        // ashpd/zbus caches its connection on the first runtime that spawns
        // it; every take (open and session close) must share that runtime,
        // or dropping Take 1's runtime would hang Take 2 forever.
        let first = portal_runtime().expect("portal runtime builds");
        let second = portal_runtime().expect("portal runtime builds again");
        assert!(
            std::ptr::eq(first, second),
            "both takes must borrow the same static runtime"
        );
        // The shared driver is still alive and drives futures after hand-off.
        assert_eq!(first.block_on(async { 42 }), 42);
    }

    #[test]
    fn cursor_meta_range_matches_obs_and_fits_niri() {
        // OBS Studio: CHOICE_RANGE(CURSOR_META_SIZE(64,64), (1,1), (1024,1024)).
        assert_eq!(cursor_meta_range().0, cursor_meta_size(64, 64));
        assert_eq!(cursor_meta_range().1, cursor_meta_size(1, 1));
        assert_eq!(cursor_meta_range().2, cursor_meta_size(1024, 1024));
        // niri 26.04 offers a fixed Int of cursor+bitmap+384*384*4; the
        // negotiated range must contain it so fixation can pick it.
        let niri = cursor_meta_size(384, 384);
        let (_, min, max) = cursor_meta_range();
        assert!(
            min <= niri && niri <= max,
            "niri meta {niri} outside {min}..={max}"
        );
        // And it must be far larger than the old struct-only request.
        assert!(niri > std::mem::size_of::<pw::spa::sys::spa_meta_cursor>() as i32);
    }

    #[test]
    fn meta_pods_are_separate_parseable_objects() {
        let pods = build_meta_pods().expect("meta pods serialise");
        assert_eq!(pods.len(), 2, "one pod per meta type, like OBS");
        for bytes in &pods {
            assert!(pw::spa::pod::Pod::from_bytes(bytes).is_some());
        }
        assert_ne!(pods[0], pods[1]);
    }
}
