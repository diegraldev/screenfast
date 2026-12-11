//! Phone camera over LAN: a local HTTPS + WSS server that turns a phone browser into a
//! synchronized webcam source.
//!
//! Mobile browsers only expose `getUserMedia` on secure origins, and they block
//! `ws://192.168.x.x` from an HTTPS page as mixed content, so the pairing page cannot be plain
//! HTTP. Instead the recorder serves its own page over TLS on the PC's LAN address
//! (`https://<lan-ip>:47471/camera?t=<token>`) with a persisted self-signed certificate in
//! `<app_data>/phone-camera/`: the user accepts the certificate warning once, and every later
//! pairing connects silently.
//!
//! The page streams JPEG frames (quality ~0.82) over `wss://<lan-ip>:<port>/ws?t=<token>` with
//! strict client backpressure (`bufferedAmount` gate), so frames never queue and latency stays
//! around one frame interval. On the receiving side each JPEG is decoded to an RGBA
//! [`CapturedFrame`](crate::CapturedFrame) with [`AssetKind::Webcam`](crate::AssetKind::Webcam)
//! and pushed into the recording session's frame sink; because the session attaches the sink with
//! its own clock before the countdown ends, the start gate rebases the take to the phone's first
//! frame and the phone camera begins at take-relative `t = 0` together with screen and audio.
//!
//! Before recording starts the server still decodes frames and tracks
//! [`PhoneCameraStatus`], so the setup dialog can show "Waiting for phone…" and then
//! "Phone connected · 1280×720 · 30 fps" as soon as the QR code is scanned.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::{AssetKind, CaptureError, CapturedFrame, Clock, FrameSink};

/// Device id of the virtual phone camera in the camera selector.
pub const PHONE_CAMERA_DEVICE_ID: &str = "phone-lan";

/// Label of the virtual phone camera in the camera selector.
pub const PHONE_CAMERA_LABEL: &str = "Phone (Wi-Fi / QR)";

/// Preferred TCP port for the pairing server; an ephemeral port is used when it is busy.
pub const PHONE_CAMERA_DEFAULT_PORT: u16 = 47471;

/// Largest JPEG frame accepted from the phone (a 1080p frame at quality 0.82 is far below this).
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Largest HTTP header block read from a pairing client before the connection is dropped.
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Window over which the live frame rate is measured.
const FPS_WINDOW: Duration = Duration::from_secs(2);
/// Per-read socket timeout for pairing clients.
///
/// `stop` normally wakes a blocked reader by shutting its socket down, but that is not
/// guaranteed to interrupt a read parked inside the TLS record layer on every platform (Windows
/// CI left the WebSocket thread blocked until the client disconnected). Reads retry this timeout
/// while the server is running, so an idle or slow phone link is never dropped; it only bounds
/// how long a stopped server waits for its connection threads.
const CLIENT_READ_TIMEOUT: Duration = Duration::from_millis(250);

/// Whether `device_id` names the virtual phone camera.
#[must_use]
pub fn is_phone_camera_id(device_id: Option<&str>) -> bool {
    device_id.is_some_and(|id| id.trim() == PHONE_CAMERA_DEVICE_ID)
}

/// The PC's primary LAN IPv4 address.
///
/// A UDP `connect` only records the route the kernel would use — no packet is sent — and the
/// socket's local address is exactly the address a phone on the same network must dial. This
/// works with no internet connection as long as a default route exists; otherwise `None` is
/// returned and the server falls back to a loopback URL (useful only for same-machine tests).
#[must_use]
pub fn lan_ipv4() -> Option<Ipv4Addr> {
    for target in ["8.8.8.8:80", "1.1.1.1:80"] {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        if socket.connect(target).is_err() {
            continue;
        }
        if let Ok(std::net::SocketAddr::V4(addr)) = socket.local_addr()
            && !addr.ip().is_unspecified()
            && !addr.ip().is_loopback()
        {
            return Some(*addr.ip());
        }
    }
    None
}

/// Builds the pairing URL a phone opens (also the QR code payload).
#[must_use]
pub fn format_phone_url(ip: Ipv4Addr, port: u16, token: &str) -> String {
    format!("https://{ip}:{port}/camera?t={token}")
}

/// Extracts the `t` pairing token from a URL query string (`a=1&t=x&b=2`).
#[must_use]
pub fn query_token(query: &str) -> Option<String> {
    let query = query.strip_prefix('?').unwrap_or(query);
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        if key == "t" && !value.is_empty() {
            // The token alphabet is lowercase hex, so no percent-decoding is ever needed.
            return Some(value.trim().to_owned());
        }
        if key == "t" {
            return None;
        }
    }
    None
}

/// Whether `provided` matches the session `expected` token (constant-time-ish compare).
#[must_use]
pub fn validate_token(expected: &str, provided: Option<&str>) -> bool {
    let Some(provided) = provided else {
        return false;
    };
    let (expected, provided) = (expected.as_bytes(), provided.as_bytes());
    if expected.len() != provided.len() || expected.is_empty() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in expected.iter().zip(provided) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Live state of the phone pairing server, mirrored into the recorder UI.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneCameraStatus {
    /// The listener is bound and accepting connections.
    pub running: bool,
    /// A phone browser is streaming frames.
    pub connected: bool,
    /// Width of the latest frame, or 0 before the first frame.
    pub width: u32,
    /// Height of the latest frame, or 0 before the first frame.
    pub height: u32,
    /// Measured frame rate over the last [`FPS_WINDOW`].
    pub fps: f64,
    /// Total JPEG frames received by this server instance.
    pub frames_received: u64,
    /// The pairing URL (QR payload), when the listener is bound.
    pub url: Option<String>,
    /// Why the server is not running, when it failed to start.
    pub error: Option<String>,
}

impl Default for PhoneCameraStatus {
    fn default() -> Self {
        Self {
            running: false,
            connected: false,
            width: 0,
            height: 0,
            fps: 0.0,
            frames_received: 0,
            url: None,
            error: None,
        }
    }
}

impl PhoneCameraStatus {
    /// One-line human-readable state for the setup dialog status badge.
    #[must_use]
    pub fn label(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        if self.connected && self.width > 0 && self.height > 0 {
            format!(
                "Phone connected · {}×{} · {} fps",
                self.width,
                self.height,
                self.fps.round() as u64
            )
        } else if !self.running {
            "Phone camera server is off".to_owned()
        } else {
            "Waiting for phone…".to_owned()
        }
    }
}

/// One registered client socket, keyed by peer address so shutdown can find (and wake) it.
struct ClientSocket {
    peer: std::net::SocketAddr,
    stream: TcpStream,
}

/// Mutable server state shared between the accept loop, connection threads and the UI.
struct Shared {
    token: String,
    started: Instant,
    running: bool,
    url: Option<String>,
    connected: bool,
    width: u32,
    height: u32,
    frame_times: VecDeque<Instant>,
    frames_received: u64,
    sink: Option<FrameSink>,
    clock: Option<Arc<dyn Clock>>,
    /// Live client sockets, shut down synchronously by [`PhoneCameraServer::stop`] so threads
    /// blocked in `read` wake immediately instead of polling a stop flag.
    clients: Vec<ClientSocket>,
    /// Status subscribers: every meaningful transition is pushed here (event-driven UI updates,
    /// never polling). Dead receivers are pruned on the next notification.
    subscribers: Vec<std::sync::mpsc::Sender<PhoneCameraStatus>>,
    /// Optional wake callback invoked after a notification (the shell wires its frame waker).
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Last notified `(connected, width, height, rounded fps)` so steady-state frames at a
    /// stable rate do not spam subscribers.
    notified_key: Option<(bool, u32, u32, u64)>,
}

impl Shared {
    /// The timestamp a received frame carries: the recording session's clock when a take is
    /// attached (so the start gate can sync every source), otherwise seconds since server start
    /// (preview-only, where no sink consumes the value).
    fn now(&self) -> f64 {
        match &self.clock {
            Some(clock) => clock.now(),
            None => self.started.elapsed().as_secs_f64(),
        }
    }

    fn status(&self) -> PhoneCameraStatus {
        PhoneCameraStatus {
            running: self.running,
            connected: self.connected,
            width: self.width,
            height: self.height,
            fps: self.measured_fps(Instant::now()),
            frames_received: self.frames_received,
            url: self.url.clone(),
            error: None,
        }
    }

    /// The change-detection key for a status snapshot.
    fn status_key(&self, status: &PhoneCameraStatus) -> Option<(bool, u32, u32, u64)> {
        let _ = self;
        Some((
            status.connected,
            status.width,
            status.height,
            status.fps.round() as u64,
        ))
    }

    fn measured_fps(&self, now: Instant) -> f64 {
        let Some(first) = self.frame_times.front() else {
            return 0.0;
        };
        let span = now.duration_since(*first).as_secs_f64();
        if self.frame_times.len() < 2 || span < 0.2 {
            // Too little data for a rate; report the count so far rather than a wild estimate.
            return if span >= 0.2 {
                (self.frame_times.len() as f64 - 1.0) / span
            } else {
                0.0
            };
        }
        (self.frame_times.len() as f64 - 1.0) / span
    }

    /// Records one decoded frame in the status counters.
    fn observe(&mut self, frame: &CapturedFrame) {
        self.connected = true;
        self.width = frame.width;
        self.height = frame.height;
        self.frames_received += 1;
        let now = Instant::now();
        self.frame_times.push_back(now);
        while self
            .frame_times
            .front()
            .is_some_and(|first| now.duration_since(*first) > FPS_WINDOW)
        {
            self.frame_times.pop_front();
        }
        self.notify_if_changed();
    }

    /// Publishes the current status to subscribers (and the wake callback) when the visible
    /// state — connection, resolution or rounded frame rate — actually changed.
    fn notify_if_changed(&mut self) {
        let key = (
            self.connected,
            self.width,
            self.height,
            self.measured_fps(Instant::now()).round() as u64,
        );
        if self.notified_key == Some(key) {
            return;
        }
        self.notified_key = Some(key);
        self.publish();
    }

    /// Unconditionally publishes the current status (used for connect/disconnect transitions).
    fn publish(&mut self) {
        if self.subscribers.is_empty() && self.wake.is_none() {
            return;
        }
        let status = self.status();
        self.subscribers
            .retain(|tx| tx.send(status.clone()).is_ok());
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Registers a live client socket so `stop` can shut it down and wake its reader thread.
    fn register_client(&mut self, stream: &TcpStream) {
        if let (Ok(peer), Ok(clone)) = (stream.peer_addr(), stream.try_clone()) {
            self.clients.push(ClientSocket {
                peer,
                stream: clone,
            });
        }
    }

    /// Drops a finished client's registration.
    fn unregister_client(&mut self, peer: std::net::SocketAddr) {
        self.clients.retain(|client| client.peer != peer);
    }
}

/// The local HTTPS/WSS pairing server. One instance lives while "Phone (Wi-Fi / QR)" is picked
/// in the recorder dialog; dropping it (or calling [`stop`](Self::stop)) closes the listener and
/// every connection thread winds down within one read timeout.
pub struct PhoneCameraServer {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Live connection-thread count + condvar: `stop` waits on the condvar (event-driven, no
    /// polling) until every client thread has actually exited.
    client_count: Arc<(Mutex<usize>, Condvar)>,
}

impl PhoneCameraServer {
    /// Starts the pairing server on the PC's LAN address, persisting (or reusing) its TLS
    /// certificate in `cert_dir` (`<app_data>/phone-camera`).
    ///
    /// # Errors
    ///
    /// Returns a user-readable [`CaptureError::Start`] when no port can be bound or the
    /// certificate cannot be created or stored.
    pub fn start(cert_dir: impl Into<PathBuf>) -> Result<Arc<Self>, CaptureError> {
        Self::start_on_port(cert_dir, PHONE_CAMERA_DEFAULT_PORT)
    }

    /// Starts the pairing server preferring `preferred_port` (0 = ephemeral; used by tests).
    ///
    /// # Errors
    ///
    /// Returns a user-readable [`CaptureError::Start`] when the listener cannot be bound.
    // The ring provider lacks post-quantum key exchange; a LAN pairing page needs none.
    #[allow(deprecated)]
    pub fn start_on_port(
        cert_dir: impl Into<PathBuf>,
        preferred_port: u16,
    ) -> Result<Arc<Self>, CaptureError> {
        let cert_dir = cert_dir.into();
        let ip = lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
        let (certs, key) = load_or_create_cert(&cert_dir, ip)?;
        // The ring provider must be installed before the server config is built; a second
        // server in the same process finds one already installed and ignores the error.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = Arc::new(
            rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .map_err(|error| CaptureError::Start {
                    message: format!("the phone camera TLS configuration is invalid: {error}"),
                })?,
        );

        let listener = bind_listener(ip, preferred_port)?;
        let port = listener
            .local_addr()
            .map_err(|error| CaptureError::Start {
                message: format!("the phone camera listener address could not be read: {error}"),
            })?
            .port();
        let token = generate_token();
        let url = format_phone_url(ip, port, &token);
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Shared {
            token: token.clone(),
            started: Instant::now(),
            running: true,
            url: Some(url),
            connected: false,
            width: 0,
            height: 0,
            frame_times: VecDeque::new(),
            frames_received: 0,
            sink: None,
            clock: None,
            clients: Vec::new(),
            subscribers: Vec::new(),
            wake: None,
            notified_key: None,
        }));
        let client_count = Arc::new((Mutex::new(0_usize), Condvar::new()));
        let accept_shared = Arc::clone(&shared);
        let accept_stop = Arc::clone(&stop);
        let accept_clients = Arc::clone(&client_count);
        let join = std::thread::Builder::new()
            .name("ezdit-phone-camera".to_owned())
            .spawn(move || {
                accept_loop(listener, config, accept_shared, accept_stop, accept_clients)
            })
            .map_err(|error| CaptureError::Start {
                message: format!("the phone camera server thread could not start: {error}"),
            })?;
        Ok(Arc::new(Self {
            shared,
            stop,
            join: Mutex::new(Some(join)),
            client_count,
        }))
    }

    /// A server with no listener, for tests and for ingesting frames without a network.
    #[cfg(test)]
    fn detached(token: String, ip: Ipv4Addr, port: u16) -> Arc<Self> {
        Arc::new(Self {
            shared: Arc::new(Mutex::new(Shared {
                token,
                started: Instant::now(),
                running: false,
                url: Some(format_phone_url(ip, port, &generate_token())),
                connected: false,
                width: 0,
                height: 0,
                frame_times: VecDeque::new(),
                frames_received: 0,
                sink: None,
                clock: None,
                clients: Vec::new(),
                subscribers: Vec::new(),
                wake: None,
                notified_key: None,
            })),
            stop: Arc::new(AtomicBool::new(true)),
            join: Mutex::new(None),
            client_count: Arc::new((Mutex::new(0_usize), Condvar::new())),
        })
    }

    /// The pairing URL shown under the QR code, when the server is running.
    #[must_use]
    pub fn url(&self) -> Option<String> {
        self.shared
            .lock()
            .ok()
            .and_then(|shared| shared.url.clone())
    }

    /// A snapshot of the live pairing state for the setup dialog.
    #[must_use]
    pub fn status(&self) -> PhoneCameraStatus {
        self.shared
            .lock()
            .map_or_else(|_| PhoneCameraStatus::default(), |shared| shared.status())
    }

    /// Subscribes to status transitions (connecting / connected / resolution / FPS /
    /// disconnected): the receiver yields a fresh snapshot per change, so the UI never polls.
    /// The current status is delivered immediately.
    #[must_use]
    pub fn subscribe(&self) -> std::sync::mpsc::Receiver<PhoneCameraStatus> {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Ok(mut shared) = self.shared.lock() {
            let status = shared.status();
            shared.subscribers.push(tx);
            shared.notified_key = shared.status_key(&status);
            let _ = shared.subscribers.last().map(|sender| sender.send(status));
        }
        rx
    }

    /// Sets a callback invoked after every status publication — the shell wires its UI waker
    /// here so a phone connecting wakes the window without any polling timer.
    pub fn set_wake_callback(&self, wake: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.wake = Some(Arc::new(wake));
        }
    }

    /// Attaches the recording session's frame sink and clock: decoded phone frames become
    /// [`AssetKind::Webcam`] frames timestamped by the session clock, so the session start gate
    /// syncs them at take-relative `t = 0`.
    pub fn attach(&self, sink: FrameSink, clock: Arc<dyn Clock>) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.sink = Some(sink);
            shared.clock = Some(clock);
        }
    }

    /// Detaches the recording sink (take finished or cancelled). Frames keep updating the
    /// preview status but are no longer forwarded.
    pub fn detach(&self) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.sink = None;
            shared.clock = None;
        }
    }

    /// Stops the server immediately: sets the stop flag, wakes the blocking accept with a
    /// loopback connection, shuts down every live client socket (waking threads blocked in
    /// `read`), then joins the accept thread and waits on a condvar until the last client
    /// thread has exited. A client reader that survives its socket shutdown is bounded by
    /// [`CLIENT_READ_TIMEOUT`], so the wait normally ends in milliseconds. No leaked threads
    /// and no open port on return. Idempotent.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut shared) = self.shared.lock() {
            shared.running = false;
            shared.connected = false;
            for client in shared.clients.drain(..) {
                let _ = client.stream.shutdown(Shutdown::Both);
            }
            shared.publish();
        }
        if let Some(url) = self.url()
            && let Some(ip) = url_ip(&url)
            && let Some(port) = url_port(&url)
        {
            let _ = TcpStream::connect((ip, port));
        }
        if let Ok(mut join) = self.join.lock()
            && let Some(handle) = join.take()
        {
            let _ = handle.join();
        }
        // Event-driven wait for client threads (bounded so a wedged peer cannot hang stop).
        let (lock, condvar) = &*self.client_count;
        if let Ok(mut count) = lock.lock() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while *count > 0 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    tracing::debug!(
                        clients = *count,
                        "phone camera stopped with a connection thread still winding down"
                    );
                    break;
                }
                match condvar.wait_timeout(count, remaining) {
                    Ok((guard, _)) => count = guard,
                    Err(poisoned) => count = poisoned.into_inner().0,
                }
            }
        }
    }

    /// Ingests one JPEG sent by the phone page, timestamped by the attached session clock (or
    /// server-local monotonic time in preview) and forwarded to the attached sink, if any.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when the bytes are not a decodable JPEG.
    pub fn ingest_jpeg(&self, jpeg: &[u8]) -> Result<CapturedFrame, CaptureError> {
        let timestamp = self.shared.lock().map(|shared| shared.now()).unwrap_or(0.0);
        self.ingest_jpeg_at(jpeg, timestamp)
    }

    /// Ingests one JPEG with an explicit timestamp (tests, and the WebSocket pipeline).
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Start`] when the bytes are not a decodable JPEG.
    pub fn ingest_jpeg_at(
        &self,
        jpeg: &[u8],
        timestamp: f64,
    ) -> Result<CapturedFrame, CaptureError> {
        let frame = decode_jpeg_frame(jpeg, timestamp)?;
        self.ingest_decoded(frame.clone())?;
        Ok(frame)
    }

    /// Forwards one already-decoded frame: updates the status counters, then delivers it to the
    /// session sink outside the lock so a slow consumer never stalls `status()` readers.
    fn ingest_decoded(&self, frame: CapturedFrame) -> Result<(), CaptureError> {
        let mut sink = {
            let Ok(mut shared) = self.shared.lock() else {
                return Ok(());
            };
            shared.observe(&frame);
            shared.sink.take()
        };
        if let Some(attached) = sink.as_mut() {
            attached(frame);
        }
        if let Ok(mut shared) = self.shared.lock()
            && shared.sink.is_none()
        {
            shared.sink = sink.take();
        }
        Ok(())
    }
}

impl Drop for PhoneCameraServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Decodes one phone JPEG into an RGBA webcam frame at `timestamp`.
///
/// # Errors
///
/// Returns [`CaptureError::Start`] when the bytes are not a decodable JPEG image.
pub fn decode_jpeg_frame(jpeg: &[u8], timestamp: f64) -> Result<CapturedFrame, CaptureError> {
    let image = image::load_from_memory(jpeg).map_err(|error| CaptureError::Start {
        message: format!(
            "a phone camera frame could not be decoded ({error}); keep the phone on the same Wi-Fi and try again."
        ),
    })?;
    let rgba = image.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    if width == 0 || height == 0 {
        return Err(CaptureError::Start {
            message: "the phone sent an empty camera frame; reopen the pairing page on the phone."
                .to_owned(),
        });
    }
    Ok(CapturedFrame {
        timestamp,
        kind: AssetKind::Webcam,
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

/// Generates a 128-bit pairing token (32 lowercase hex chars) from system time, the process id
/// and a process-wide counter mixed through SplitMix64.
fn generate_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let mut state = nanos
        ^ (u64::from(std::process::id()) << 32)
        ^ COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    let mut token = String::with_capacity(32);
    for _ in 0..2 {
        // SplitMix64 step.
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        token.push_str(&format!("{z:016x}"));
    }
    token
}

/// Binds `preferred_port` on `ip`, falling back to an ephemeral port when it is taken.
fn bind_listener(ip: Ipv4Addr, preferred_port: u16) -> Result<TcpListener, CaptureError> {
    match TcpListener::bind((ip, preferred_port)) {
        Ok(listener) => Ok(listener),
        Err(error) if preferred_port != 0 && error.kind() == std::io::ErrorKind::AddrInUse => {
            tracing::info!(
                preferred_port,
                "phone camera port is busy; using an ephemeral port"
            );
            TcpListener::bind((ip, 0)).map_err(|error| CaptureError::Start {
                message: format!(
                    "the phone camera server could not bind a port on this network ({error}); check that no firewall blocks inbound LAN connections."
                ),
            })
        }
        Err(error) => Err(CaptureError::Start {
            message: format!(
                "the phone camera server could not bind port {preferred_port} ({error}); check that no firewall blocks inbound LAN connections."
            ),
        }),
    }
}

/// Loads the persisted certificate for `ip` from `dir`, or mints and stores a new self-signed
/// one. A stored certificate is only reused while its recorded IP still matches, so moving to
/// another network never serves a certificate for the wrong address.
fn load_or_create_cert(
    dir: &Path,
    ip: Ipv4Addr,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), CaptureError> {
    std::fs::create_dir_all(dir).map_err(|error| CaptureError::Start {
        message: format!(
            "the phone camera certificate folder could not be created ({error}); pick the phone again to retry."
        ),
    })?;
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let ip_path = dir.join("ip.txt");
    let stored_ip = std::fs::read_to_string(&ip_path)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default();
    if stored_ip == ip.to_string()
        && let (Ok(cert_pem), Ok(key_pem)) = (
            std::fs::read_to_string(&cert_path),
            std::fs::read_to_string(&key_path),
        )
        && let Some(cert) = pem_block(&cert_pem, "CERTIFICATE")
        && let Some(key) = pem_private_key(&key_pem)
    {
        return Ok((vec![CertificateDer::from(cert)], key));
    }

    let certified =
        rcgen::generate_simple_self_signed(vec![ip.to_string(), "localhost".to_owned()]).map_err(
            |error| CaptureError::Start {
                message: format!("the phone camera certificate could not be created: {error}"),
            },
        )?;
    let cert_pem = certified.cert.pem();
    let key_pem = certified.signing_key.serialize_pem();
    std::fs::write(&cert_path, &cert_pem).map_err(|error| CaptureError::Start {
        message: format!("the phone camera certificate could not be saved ({error})."),
    })?;
    std::fs::write(&key_path, &key_pem).map_err(|error| CaptureError::Start {
        message: format!("the phone camera key could not be saved ({error})."),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
    }
    let _ = std::fs::write(&ip_path, ip.to_string());
    let cert = pem_block(&cert_pem, "CERTIFICATE").ok_or_else(|| CaptureError::Start {
        message: "the phone camera certificate could not be read back.".to_owned(),
    })?;
    let key = pem_private_key(&key_pem).ok_or_else(|| CaptureError::Start {
        message: "the phone camera key could not be read back.".to_owned(),
    })?;
    Ok((vec![CertificateDer::from(cert)], key))
}

/// Extracts and base64-decodes the first PEM block labelled `label`.
fn pem_block(pem: &str, label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin)? + begin.len();
    let stop = pem[start..].find(&end)? + start;
    base64_decode(&pem[start..stop])
}

/// Extracts whichever private-key PEM block the stored file contains.
fn pem_private_key(pem: &str) -> Option<PrivateKeyDer<'static>> {
    for (label, kind) in [
        ("PRIVATE KEY", 0_u8),
        ("RSA PRIVATE KEY", 1_u8),
        ("EC PRIVATE KEY", 2_u8),
    ] {
        if let Some(der) = pem_block(pem, label) {
            return Some(match kind {
                0 => PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(der)),
                1 => PrivateKeyDer::Pkcs1(rustls::pki_types::PrivatePkcs1KeyDer::from(der)),
                _ => PrivateKeyDer::Sec1(rustls::pki_types::PrivateSec1KeyDer::from(der)),
            });
        }
    }
    None
}

/// Standard base64 encoder (RFC 4648, padded) — the WebSocket accept key needs one.
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Forgiving base64 decoder (whitespace ignored) for PEM bodies.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some(u32::from(byte - b'A')),
            b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut acc = 0_u32;
    let mut bits = 0_u32;
    for byte in text.bytes() {
        if byte.is_ascii_whitespace() || byte == b'=' {
            continue;
        }
        acc = (acc << 6) | value(byte)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// SHA-1 digest (FIPS 180-1), needed for the RFC 6455 `Sec-WebSocket-Accept` value. Implemented
/// locally so the capture crate needs no extra hash dependency for one handshake.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut block = Vec::with_capacity(data.len() + 72);
    block.extend_from_slice(data);
    block.push(0x80);
    while block.len() % 64 != 56 {
        block.push(0);
    }
    block.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in block.as_chunks::<64>().0 {
        let mut w = [0_u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate().take(16) {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999_u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0_u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// The RFC 6455 accept value for a client's `Sec-WebSocket-Key`.
fn websocket_accept(key: &str) -> String {
    let joined = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64_encode(&sha1(joined.as_bytes()))
}

/// Parses the IPv4 host back out of a pairing URL built by [`format_phone_url`].
fn url_ip(url: &str) -> Option<Ipv4Addr> {
    let host = url.strip_prefix("https://")?.split(':').next()?;
    host.parse().ok()
}

/// Parses the port back out of a pairing URL built by [`format_phone_url`].
fn url_port(url: &str) -> Option<u16> {
    let authority = url.strip_prefix("https://")?.split('/').next()?;
    authority.rsplit(':').next()?.parse().ok()
}

/// Accept loop: blocks in `accept` (no polling); `stop` wakes it with a loopback connection.
/// One thread per connection, counted so `stop` can wait for the last one to exit.
fn accept_loop(
    listener: TcpListener,
    config: Arc<rustls::ServerConfig>,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    client_count: Arc<(Mutex<usize>, Condvar)>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(mut count) = client_count.0.lock() {
                    *count += 1;
                }
                let shared = Arc::clone(&shared);
                let stop = Arc::clone(&stop);
                let config = Arc::clone(&config);
                let counter = Arc::clone(&client_count);
                let spawned = std::thread::Builder::new()
                    .name("ezdit-phone-client".to_owned())
                    .spawn(move || {
                        serve_connection(stream, config, shared, stop);
                        if let Ok(mut count) = counter.0.lock() {
                            *count = count.saturating_sub(1);
                        }
                        counter.1.notify_all();
                    });
                if let Err(error) = spawned {
                    if let Ok(mut count) = client_count.0.lock() {
                        *count = count.saturating_sub(1);
                    }
                    client_count.1.notify_all();
                    tracing::warn!(%error, "phone camera client thread could not start");
                }
            }
            Err(error) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                tracing::warn!(%error, "phone camera accept failed");
            }
        }
    }
}

/// Whether an I/O error is the configured [`CLIENT_READ_TIMEOUT`] firing.
///
/// Unix reports a socket read timeout as `WouldBlock`; Windows reports `TimedOut`. rustls passes
/// both through unchanged from the record layer.
fn is_read_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Reads one byte, retrying read timeouts until the server stops or the peer closes.
fn read_byte<S: Read>(stream: &mut S, stop: &AtomicBool) -> std::io::Result<Option<u8>> {
    let mut byte = [0_u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(1) => return Ok(Some(byte[0])),
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if is_read_timeout(&error) => {
                if stop.load(Ordering::SeqCst) {
                    return Ok(None);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Fills `buf` completely, retrying read timeouts until the server stops or the peer closes.
fn read_exact_until_stopped<S: Read>(
    stream: &mut S,
    buf: &mut [u8],
    stop: &AtomicBool,
) -> Option<()> {
    let mut filled = 0;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return None,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if is_read_timeout(&error) => {
                if stop.load(Ordering::SeqCst) {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
    Some(())
}

/// Serves one TLS connection: the pairing page, the WebSocket upgrade, or a plain rejection.
/// The socket is registered first so `stop` can shut it down and wake this thread's blocking
/// reads immediately; registration is dropped on every exit path via the wrapper below. A read
/// timeout additionally bounds how long a reader parked in the TLS layer can outlive `stop`.
fn serve_connection(
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
) {
    let peer = stream.peer_addr().ok();
    if let Ok(mut state) = shared.lock() {
        state.register_client(&stream);
    }
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT));
    serve_connection_inner(stream, config, &shared, &stop);
    if let (Some(peer), Ok(mut state)) = (peer, shared.lock()) {
        state.unregister_client(peer);
    }
}

/// The connection body (see [`serve_connection`]).
fn serve_connection_inner(
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
    shared: &Arc<Mutex<Shared>>,
    stop: &AtomicBool,
) {
    let Ok(tls) = rustls::ServerConnection::new(config) else {
        return;
    };
    let mut stream = rustls::StreamOwned::new(tls, stream);
    let Some(head) = read_http_head(&mut stream, stop) else {
        return;
    };
    let (request_line, headers) = parse_head(&head);
    let mut parts = request_line.split_whitespace();
    let _method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let token_ok = shared
        .lock()
        .is_ok_and(|shared| validate_token(&shared.token, query_token(query).as_deref()));

    match path {
        "/camera" => {
            let (status, body) = if token_ok {
                ("200 OK", PAGE_HTML.to_owned())
            } else {
                (
                    "403 Forbidden",
                    "<!doctype html><title>Phone camera</title><p style='font-family:sans-serif'>This pairing link is invalid or has expired. Scan the QR code again.</p>".to_owned(),
                )
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
        "/ws" if token_ok => {
            let Some(key) = headers.get("sec-websocket-key") else {
                return;
            };
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                websocket_accept(key)
            );
            if stream.write_all(response.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            websocket_loop(&mut stream, shared, stop);
        }
        "/ws" => {
            let _ = stream.write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
        _ => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
    if let Ok(mut shared) = shared.lock() {
        shared.connected = false;
        shared.publish();
    }
}

/// Reads one HTTP request head (request line + headers) up to the blank line.
fn read_http_head<S: Read>(stream: &mut S, stop: &AtomicBool) -> Option<String> {
    let mut head = Vec::with_capacity(1024);
    while head.len() < MAX_HEADER_BYTES {
        match read_byte(stream, stop) {
            Ok(Some(byte)) => {
                head.push(byte);
                if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
                    return String::from_utf8(head).ok();
                }
            }
            Ok(None) => return None,
            Err(_) => return None,
        }
    }
    None
}

/// Splits a request head into its request line and lower-cased header map.
fn parse_head(head: &str) -> (String, std::collections::HashMap<String, String>) {
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().trim().to_owned();
    let mut headers = std::collections::HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    (request_line, headers)
}

/// One parsed WebSocket frame header from the client (payload already unmasked in the buffer).
struct WsFrame {
    /// FIN bit: last fragment of a message.
    fin: bool,
    /// Opcode: 0 continuation, 1 text, 2 binary, 8 close, 9 ping, 10 pong.
    opcode: u8,
}

/// Reads one masked client frame into the reused `payload` buffer, or `None` on
/// EOF/shutdown/oversized payload. Reads block and only retry the configured timeout so `stop`
/// reclaims the thread even if the socket shutdown does not wake a reader parked in the TLS layer.
fn read_ws_frame<S: Read>(
    stream: &mut S,
    payload: &mut Vec<u8>,
    stop: &AtomicBool,
) -> Option<WsFrame> {
    let mut head = [0_u8; 2];
    read_exact_until_stopped(stream, &mut head, stop)?;
    let fin = head[0] & 0x80 != 0;
    let opcode = head[0] & 0x0F;
    let masked = head[1] & 0x80 != 0;
    let mut len = u64::from(head[1] & 0x7F);
    if len == 126 {
        let mut ext = [0_u8; 2];
        read_exact_until_stopped(stream, &mut ext, stop)?;
        len = u64::from(u16::from_be_bytes(ext));
    } else if len == 127 {
        let mut ext = [0_u8; 8];
        read_exact_until_stopped(stream, &mut ext, stop)?;
        len = u64::from_be_bytes(ext);
    }
    if len > MAX_FRAME_BYTES as u64 {
        return None;
    }
    let mut mask = [0_u8; 4];
    if masked {
        read_exact_until_stopped(stream, &mut mask, stop)?;
    }
    payload.clear();
    payload.resize(len as usize, 0);
    if !payload.is_empty() {
        read_exact_until_stopped(stream, payload, stop)?;
    }
    if masked {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
    }
    Some(WsFrame { fin, opcode })
}

/// Writes one unmasked server frame (`payload` must fit the 16-bit length form used here;
/// server frames on this path are pongs only).
fn write_ws_frame<S: Write>(stream: &mut S, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut head = vec![0x80 | opcode];
    if payload.len() < 126 {
        head.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        head.push(126);
        head.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        head.push(127);
        head.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    stream.write_all(&head)?;
    stream.write_all(payload)
}

/// The binary-message loop: reassembles fragments, answers pings, and hands each complete JPEG
/// message to the server's ingest path. Both the frame payload and the fragment staging buffer
/// are reused across frames (cleared, never reallocated in steady state). Connection state
/// flips back on exit (in the caller).
fn websocket_loop<S: Read + Write>(stream: &mut S, shared: &Arc<Mutex<Shared>>, stop: &AtomicBool) {
    if let Ok(mut shared) = shared.lock() {
        shared.connected = true;
        shared.publish();
    }
    let mut payload: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut fragments: Vec<u8> = Vec::with_capacity(64 * 1024);
    while !stop.load(Ordering::SeqCst) {
        let Some(frame) = read_ws_frame(stream, &mut payload, stop) else {
            break;
        };
        match frame.opcode {
            8 => break,
            9 => {
                if write_ws_frame(stream, 10, &payload).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            10 => {}
            0..=2 => {
                fragments.extend_from_slice(&payload);
                if fragments.len() > MAX_FRAME_BYTES {
                    break;
                }
                if frame.fin {
                    let timestamp = shared.lock().map_or(0.0, |shared| shared.now());
                    match decode_jpeg_frame(&fragments, timestamp) {
                        Ok(decoded) => {
                            forward_decoded(shared, decoded);
                        }
                        Err(error) => {
                            tracing::debug!(%error, "dropping an undecodable phone camera frame");
                        }
                    }
                    fragments.clear();
                }
            }
            _ => {}
        }
    }
}

/// Status bookkeeping + sink delivery for a frame decoded on a connection thread (the sink is
/// taken out from under the lock so `status()` readers never wait on the session).
fn forward_decoded(shared: &Arc<Mutex<Shared>>, frame: CapturedFrame) {
    let mut sink = {
        let Ok(mut shared) = shared.lock() else {
            return;
        };
        shared.observe(&frame);
        shared.sink.take()
    };
    if let Some(attached) = sink.as_mut() {
        attached(frame);
    }
    if let Ok(mut shared) = shared.lock()
        && shared.sink.is_none()
    {
        shared.sink = sink.take();
    }
}

/// The mobile pairing page. Dark, full-screen video, camera/resolution switches, wake lock, a
/// live status badge, and the backpressure-gated JPEG pump — everything inline (one file, no
/// requests beyond the WebSocket).
const PAGE_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>ScreenFast Phone Camera</title>
<style>
  html,body{margin:0;height:100%;background:#111;color:#eee;font-family:-apple-system,system-ui,sans-serif;overflow:hidden}
  #stage{position:fixed;inset:0;display:flex;align-items:center;justify-content:center;background:#000}
  video{width:100%;height:100%;object-fit:cover;background:#000}
  #bar{position:fixed;top:calc(env(safe-area-inset-top,0px) + 10px);left:10px;right:10px;display:flex;gap:8px;align-items:center;flex-wrap:wrap}
  #badge{padding:6px 10px;border-radius:999px;background:rgba(20,20,20,.78);border:1px solid rgba(255,255,255,.25);font-size:13px}
  #badge.on{border-color:#4caf7d;color:#b9f4d4}
  #controls{position:fixed;left:10px;right:10px;bottom:calc(env(safe-area-inset-bottom,0px) + 12px);display:flex;gap:8px;justify-content:center;flex-wrap:wrap}
  button{appearance:none;border:1px solid rgba(255,255,255,.35);background:rgba(28,28,28,.85);color:#eee;border-radius:999px;padding:10px 16px;font-size:15px}
  button:active{background:rgba(70,90,110,.9)}
  button[aria-pressed="true"]{background:#d8d8d8;color:#111}
  #hint{position:fixed;left:10px;right:10px;bottom:calc(env(safe-area-inset-bottom,0px) + 64px);text-align:center;font-size:13px;color:#bbb;text-shadow:0 1px 3px #000}
</style>
</head>
<body>
<div id="stage"><video id="v" autoplay playsinline muted></video></div>
<div id="bar"><span id="badge">Connecting…</span></div>
<div id="hint"></div>
<div id="controls">
  <button id="flip" type="button">Flip camera</button>
  <button id="res720" type="button" aria-pressed="true">720p</button>
  <button id="res1080" type="button" aria-pressed="false">1080p</button>
</div>
<script>
(function () {
  var video = document.getElementById('v');
  var badge = document.getElementById('badge');
  var hint = document.getElementById('hint');
  var canvas = document.createElement('canvas');
  var ctx = canvas.getContext('2d');
  var facing = 'user';
  var width = 1280, height = 720;
  var stream = null, ws = null, wakeLock = null, sent = 0, sentAt = performance.now();

  function setBadge(text, on) {
    badge.textContent = text;
    badge.className = on ? 'on' : '';
  }

  async function keepAwake() {
    try {
      if ('wakeLock' in navigator && !wakeLock) {
        wakeLock = await navigator.wakeLock.request('screen');
        wakeLock.addEventListener('release', function () { wakeLock = null; });
      }
    } catch (e) { /* wake lock is best-effort */ }
  }
  document.addEventListener('visibilitychange', function () {
    if (document.visibilityState === 'visible') keepAwake();
  });

  function pump() {
    // Strict backpressure: never let frames queue in the socket. Dropping a frame here keeps
    // end-to-end latency at roughly one frame interval instead of growing a stale backlog.
    if (ws && ws.readyState === 1 && ws.bufferedAmount <= 65536 && video.readyState >= 2 && video.videoWidth > 0) {
      canvas.width = video.videoWidth;
      canvas.height = video.videoHeight;
      ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
      canvas.toBlob(function (blob) {
        if (!blob || !ws || ws.readyState !== 1 || ws.bufferedAmount > 65536) return;
        blob.arrayBuffer().then(function (buf) {
          if (ws && ws.readyState === 1 && ws.bufferedAmount <= 65536) {
            ws.send(new Uint8Array(buf));
            sent += 1;
            var now = performance.now();
            if (now - sentAt >= 1000) {
              var fps = Math.round(sent * 1000 / (now - sentAt));
              setBadge('Connected · ' + video.videoWidth + '×' + video.videoHeight + ' · ' + fps + ' fps', true);
              sent = 0; sentAt = now;
            }
          }
        });
      }, 'image/jpeg', 0.82);
    }
    if ('requestVideoFrameCallback' in video) {
      video.requestVideoFrameCallback(pump);
    } else {
      setTimeout(pump, 33);
    }
  }

  function connectWs() {
    var url = (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws' + location.search;
    ws = new WebSocket(url);
    ws.binaryType = 'arraybuffer';
    ws.onopen = function () { setBadge('Connected · starting camera…', true); };
    ws.onmessage = function () {};
    ws.onclose = function () {
      setBadge('Disconnected — reopening…', false);
      setTimeout(connectWs, 1000);
    };
    ws.onerror = function () { try { ws.close(); } catch (e) {} };
  }

  async function startCamera() {
    if (stream) stream.getTracks().forEach(function (t) { t.stop(); });
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        video: { facingMode: facing, width: { ideal: width }, height: { ideal: height }, frameRate: { ideal: 30 } },
        audio: false
      });
      video.srcObject = stream;
      await video.play();
      hint.textContent = '';
    } catch (e) {
      setBadge('Camera blocked — allow access in the browser', false);
      hint.textContent = String(e && e.message ? e.message : e);
    }
  }

  document.getElementById('flip').addEventListener('click', function () {
    facing = facing === 'user' ? 'environment' : 'user';
    startCamera();
  });
  function setRes(w, h, btn) {
    width = w; height = h;
    document.getElementById('res720').setAttribute('aria-pressed', btn === 'res720' ? 'true' : 'false');
    document.getElementById('res1080').setAttribute('aria-pressed', btn === 'res1080' ? 'true' : 'false');
    startCamera();
  }
  document.getElementById('res720').addEventListener('click', function () { setRes(1280, 720, 'res720'); });
  document.getElementById('res1080').addEventListener('click', function () { setRes(1920, 1080, 'res1080'); });

  keepAwake();
  connectWs();
  startCamera().then(pump);
})();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManualClock;
    use std::sync::atomic::AtomicU32;

    fn test_jpeg(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([200, 40, 90]));
        let mut bytes = Vec::new();
        let encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
        use image::ImageEncoder;
        encoder
            .write_image(
                image.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgb8,
            )
            .expect("encode test jpeg");
        bytes
    }

    #[test]
    fn token_validation_accepts_only_the_exact_token() {
        assert!(validate_token("abc123", Some("abc123")));
        assert!(!validate_token("abc123", Some("abc124")));
        assert!(!validate_token("abc123", Some("abc12")));
        assert!(!validate_token("abc123", Some("abc1234")));
        assert!(!validate_token("abc123", None));
        assert!(!validate_token("abc123", Some("")));
        assert!(!validate_token("", Some("")));
    }

    #[test]
    fn token_is_extracted_from_the_query_string() {
        assert_eq!(query_token("t=deadbeef").as_deref(), Some("deadbeef"));
        assert_eq!(query_token("?t=x&a=1").as_deref(), Some("x"));
        assert_eq!(query_token("a=1&t=y&b=2").as_deref(), Some("y"));
        assert_eq!(query_token("a=1&b=2"), None);
        assert_eq!(query_token("t="), None);
        assert_eq!(query_token(""), None);
    }

    #[test]
    fn pairing_url_formats_the_lan_address_and_port() {
        assert_eq!(
            format_phone_url(Ipv4Addr::new(192, 168, 1, 42), 47471, "tok"),
            "https://192.168.1.42:47471/camera?t=tok"
        );
        assert_eq!(
            format_phone_url(Ipv4Addr::new(10, 0, 0, 8), 9, "t"),
            "https://10.0.0.8:9/camera?t=t"
        );
    }

    #[test]
    fn generated_tokens_are_hex_and_unique() {
        let a = generate_token();
        let b = generate_token();
        assert_eq!(a.len(), 32);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(a, b);
        assert!(validate_token(&a, Some(&a)));
    }

    #[test]
    fn websocket_accept_matches_the_rfc6455_example() {
        // RFC 6455 §1.3 worked example.
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn sha1_and_base64_match_known_vectors() {
        let digest = sha1(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_decode("aGVs\nbG8="), Some(b"hello".to_vec()));
        assert_eq!(base64_decode("!!!"), None);
    }

    #[test]
    fn jpeg_frames_decode_to_webcam_rgba() {
        let frame = decode_jpeg_frame(&test_jpeg(16, 12), 1.5).expect("jpeg decodes");
        assert_eq!(frame.kind, AssetKind::Webcam);
        assert_eq!((frame.width, frame.height), (16, 12));
        assert_eq!(frame.rgba.len(), 16 * 12 * 4);
        assert!((frame.timestamp - 1.5).abs() < f64::EPSILON);
        assert!(decode_jpeg_frame(b"not a jpeg", 0.0).is_err());
    }

    #[test]
    fn ingested_frames_update_status_and_reach_the_attached_sink() {
        let server = PhoneCameraServer::detached("tok".to_owned(), Ipv4Addr::LOCALHOST, 47471);
        let received = Arc::new(Mutex::new(Vec::<(u32, u32, f64)>::new()));
        let sink_received = Arc::clone(&received);
        server.attach(
            Box::new(move |frame| {
                sink_received.lock().expect("sink lock").push((
                    frame.width,
                    frame.height,
                    frame.timestamp,
                ));
            }),
            Arc::new(ManualClock::new(5.0)),
        );

        let frame = server
            .ingest_jpeg_at(&test_jpeg(8, 6), 5.25)
            .expect("ingest");
        assert_eq!((frame.width, frame.height), (8, 6));

        let status = server.status();
        assert!(status.connected);
        assert_eq!((status.width, status.height), (8, 6));
        assert_eq!(status.frames_received, 1);
        assert!(status.label().starts_with("Phone connected · 8×6"));
        assert_eq!(
            received.lock().expect("received").as_slice(),
            &[(8, 6, 5.25)]
        );

        server.detach();
        server
            .ingest_jpeg_at(&test_jpeg(8, 6), 5.5)
            .expect("ingest after detach");
        assert_eq!(received.lock().expect("received").len(), 1);
        assert_eq!(server.status().frames_received, 2);
    }

    #[test]
    fn status_label_covers_waiting_and_off_states() {
        assert_eq!(
            PhoneCameraStatus::default().label(),
            "Phone camera server is off"
        );
        let waiting = PhoneCameraStatus {
            running: true,
            ..PhoneCameraStatus::default()
        };
        assert_eq!(waiting.label(), "Waiting for phone…");
    }

    #[test]
    fn server_starts_on_an_ephemeral_port_and_stops_cleanly() {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ezdit-phone-camera-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let server = PhoneCameraServer::start_on_port(&dir, 0).expect("server starts");
        let url = server.url().expect("url");
        assert!(url.starts_with("https://"), "{url}");
        assert!(url.contains("/camera?t="), "{url}");
        let port = url_port(&url).expect("port");
        assert_ne!(port, 0);
        assert!(url_ip(&url).is_some());
        let status = server.status();
        assert!(status.running);
        assert_eq!(status.url.as_deref(), Some(url.as_str()));
        assert_eq!(status.label(), "Waiting for phone…");

        // The self-signed certificate was persisted for the next pairing.
        assert!(dir.join("cert.pem").is_file());
        assert!(dir.join("key.pem").is_file());
        assert!(dir.join("ip.txt").is_file());

        server.stop();
        assert!(!server.status().running);
        server.stop(); // idempotent
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Test-only TLS verifier that accepts the server's self-signed certificate. The phone
    /// accepts that same certificate once in the browser; here it lets the test act as a phone.
    #[derive(Debug)]
    struct AcceptAnyCert;

    #[allow(deprecated)]
    impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    #[allow(deprecated)]
    fn tls_client(
        ip: Ipv4Addr,
        port: u16,
    ) -> rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCert))
            .with_no_client_auth();
        let server_name = rustls::pki_types::ServerName::IpAddress(ip.into());
        let conn = rustls::ClientConnection::new(Arc::new(config), server_name).expect("client");
        let tcp = TcpStream::connect((ip, port)).expect("tcp connect");
        rustls::StreamOwned::new(conn, tcp)
    }

    fn read_until_head<S: Read>(stream: &mut S) -> String {
        let mut out = Vec::new();
        let mut buf = [0_u8; 512];
        while !out.windows(4).any(|w| w == b"\r\n\r\n") && out.len() < 64 * 1024 {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => out.extend_from_slice(&buf[..read]),
                // The server closes without close_notify after the page; the head we need is
                // already buffered by then.
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn live_pairing_page_and_websocket_round_trip() {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ezdit-phone-camera-live-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let server = PhoneCameraServer::start_on_port(&dir, 0).expect("server starts");
        let url = server.url().expect("url");
        let ip = url_ip(&url).expect("ip");
        let port = url_port(&url).expect("port");
        let token = query_token(url.split('?').nth(1).unwrap_or_default()).expect("token");
        let get = |target: &str| {
            let mut client = tls_client(ip, port);
            write!(
                client,
                "GET {target} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
            )
            .expect("write request");
            client.flush().expect("flush request");
            let head = read_until_head(&mut client);
            let mut body = String::new();
            let _ = client.read_to_string(&mut body);
            (head, body, client)
        };

        // Wrong token: rejected. Right token: the pairing page.
        let (head, _, _) = get("/camera?t=nope");
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        let (head, body, _) = get(&format!("/camera?t={token}"));
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let page = format!("{head}{body}");
        assert!(page.contains("getUserMedia"), "page streams the camera");
        assert!(page.contains("bufferedAmount"), "page applies backpressure");

        // WebSocket upgrade + one masked binary JPEG frame.
        let mut ws = tls_client(ip, port);
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        write!(
            ws,
            "GET /ws?t={token} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .expect("write upgrade");
        ws.flush().expect("flush upgrade");
        let head = read_until_head(&mut ws);
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        assert!(head.contains(&websocket_accept(key)), "{head}");

        let jpeg = test_jpeg(16, 12);
        let mask = [1_u8, 2, 3, 4];
        let mut frame_bytes = vec![0x82_u8];
        if jpeg.len() < 126 {
            frame_bytes.push(0x80 | jpeg.len() as u8);
        } else {
            frame_bytes.push(0x80 | 126);
            frame_bytes.extend_from_slice(&(jpeg.len() as u16).to_be_bytes());
        }
        frame_bytes.extend_from_slice(&mask);
        frame_bytes.extend(
            jpeg.iter()
                .enumerate()
                .map(|(index, byte)| byte ^ mask[index % 4]),
        );
        ws.write_all(&frame_bytes).expect("write frame");
        ws.flush().expect("flush frame");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = server.status();
            if status.frames_received >= 1 && status.connected {
                assert_eq!((status.width, status.height), (16, 12));
                break;
            }
            assert!(Instant::now() < deadline, "frame never arrived: {status:?}");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Stop with the client still connected: sockets shut down, threads exit, port freed.
        let stopped_at = Instant::now();
        server.stop();
        assert!(
            stopped_at.elapsed() < Duration::from_secs(2),
            "stop took {:?}",
            stopped_at.elapsed()
        );
        assert!(!server.status().running);
        drop(ws);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn busy_preferred_port_falls_back_to_ephemeral() {
        let blocker = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("blocker");
        let port = blocker.local_addr().expect("addr").port();
        let ip = lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
        // Binding the blocker was on loopback; the server prefers the LAN ip, so force the
        // conflict by binding the same ip through a listener held during start.
        let conflict = TcpListener::bind((ip, 0)).expect("conflict holder");
        let conflict_port = conflict.local_addr().expect("addr").port();
        drop(blocker);
        let _ = port;

        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ezdit-phone-camera-busy-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let server =
            PhoneCameraServer::start_on_port(&dir, conflict_port).expect("fallback port binds");
        let url = server.url().expect("url");
        assert_ne!(url_port(&url), Some(conflict_port));
        assert_ne!(url_port(&url), Some(0));
        server.stop();
        drop(conflict);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
