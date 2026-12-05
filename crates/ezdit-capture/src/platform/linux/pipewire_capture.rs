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

use crate::platform::linux::cursor::{CursorSample, CursorTelemetry, normalize};
use crate::platform::linux::dmabuf::DmaBufMap;
use crate::platform::linux::pixel::{PixelFormat, to_rgba};
use crate::platform::linux::portal::{self, PortalSource};
use crate::{AssetKind, CaptureError, CapturedFrame, Clock, FrameSink};
use pipewire as pw;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{debug, info, warn};

/// How long `spawn` waits for the portal picker and the stream connection.
///
/// Matches the portal's own 180 s picker timeout plus room for PipeWire to negotiate.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(210);
/// How often the main loop checks for a stop request.
const STOP_POLL: Duration = Duration::from_millis(100);

/// What the capture thread opens and how it timestamps the frames.
pub(crate) struct CaptureOptions {
    pub(crate) source: PortalSource,
    pub(crate) frame_rate: f64,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) cursor: CursorTelemetry,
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

/// Opens the portal, then runs the PipeWire loop until a stop request arrives.
///
/// The Tokio runtime lives for the whole take: `zbus` keeps the portal session's connection alive
/// on it, and dropping the runtime early would close the remote node mid-take.
fn run(
    options: CaptureOptions,
    sink: FrameSink,
    stop: Receiver<()>,
    begin: Receiver<()>,
    ready: Sender<Result<(), CaptureError>>,
) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready.send(Err(CaptureError::Start {
                message: format!("the screen-sharing service could not start: {error}"),
            }));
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
        _proxy,
        _session,
    } = portal;
    let frame_rate = options.frame_rate;
    let clock = Arc::clone(&options.clock);
    let cursor = options.cursor;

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

    let (Some(format_bytes), Some(meta_bytes)) = (build_format_pod(frame_rate), build_meta_pod())
    else {
        let _ = ready.send(Err(CaptureError::Start {
            message: "the screen stream could not describe its video format; try another screen."
                .to_owned(),
        }));
        return;
    };
    let (Some(format_pod), Some(meta_pod)) = (
        pw::spa::pod::Pod::from_bytes(&format_bytes),
        pw::spa::pod::Pod::from_bytes(&meta_bytes),
    ) else {
        let _ = ready.send(Err(CaptureError::Start {
            message: "the screen stream could not describe its video format; try another screen."
                .to_owned(),
        }));
        return;
    };
    if let Err(error) = stream.connect(
        pw::spa::utils::Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut [format_pod, meta_pod],
    ) {
        let _ = ready.send(Err(pipewire_error("the screen stream", &error)));
        return;
    }
    info!(node = node_id, "pipewire screen stream connected");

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
            state.cursor.begin_take();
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
    let shared = shared.borrow();
    info!(
        frames = shared.frames,
        skipped = shared.skipped,
        "pipewire screen capture finished"
    );
    drop(shared);
    drop((_proxy, _session));
    drop(runtime);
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
            state.cursor.push(CursorSample {
                t,
                x,
                y,
                screen_x,
                screen_y,
                visible: meta.is_valid(),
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

    let rgba = match converted {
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
    drop(state);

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

/// Serialises the metadata pod that asks for cursor and PTS metadata on every buffer.
fn build_meta_pod() -> Option<Vec<u8>> {
    use pw::spa::pod::{Property, Value};
    use pw::spa::sys;
    use pw::spa::utils::{Id, SpaTypes};

    let metas = pw::spa::pod::object!(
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
        Property::new(
            sys::SPA_PARAM_META_type,
            Value::Id(Id(sys::SPA_META_Cursor))
        ),
        Property::new(
            sys::SPA_PARAM_META_size,
            Value::Int(std::mem::size_of::<sys::spa_meta_cursor>() as i32)
        ),
    );
    serialise_pod(pw::spa::pod::Value::Object(metas))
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
