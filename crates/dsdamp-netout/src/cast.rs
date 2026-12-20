//! Chromecast and other Cast devices: found with mDNS (`_googlecast._tcp`), controlled
//! through the Cast v2 protocol (length-prefixed protobuf `CastMessage`s with JSON payloads
//! over TLS on port 8009), and fed a 24-bit FLAC file (up to 96 kHz) that the Default Media
//! Receiver pulls from [`crate::http::MediaServer`].
//!
//! Cast devices present self-signed certificates that only Google's device authentication
//! can check, so the TLS connection is encrypted but the device is not authenticated: the
//! same trust as the local network it is found on. The TLS session is opened before the
//! track is encoded. A failed connection, handshake or timeout stops the queue. The device
//! is told to load the track once its first seconds are encoded; the rest streams to it as
//! it is encoded ([`crate::stream`]). What the
//! device sends is untrusted: frames are capped at [`MAX_FRAME`], the protobuf and JSON
//! readers never panic and are fuzzed.

use crate::error::{Error, Result};
use crate::http::MediaServer;
use crate::sonos::HEAD_START;
use crate::stream::Encoding;
use crate::upnp::plain;
use crate::workdir::WorkDir;
use dsdamp_engine::renderer::{OutputInfo, Progress, Renderer};
use dsdamp_engine::source::{Source, khz};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What a Cast audio device plays: FLAC up to 96 kHz.
pub const MAX_RATE: u32 = 96_000;
/// The largest frame read from a device.
pub const MAX_FRAME: usize = 64 * 1024;
/// The Default Media Receiver: plays a URL without an app of our own.
const DEFAULT_RECEIVER: &str = "CC1AD845";
const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
const SENDER: &str = "sender-dsdamp";
const RECEIVER: &str = "receiver-0";
const SERVICE: &str = "_googlecast._tcp.local.";
const TIMEOUT: Duration = Duration::from_secs(20);
const PING_EVERY: Duration = Duration::from_secs(5);
const STATUS_EVERY: Duration = Duration::from_secs(1);

/// One Cast v2 message.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CastMessage {
    /// The sender id.
    pub source: String,
    /// The receiver id.
    pub destination: String,
    /// The channel, for example `urn:x-cast:com.google.cast.media`.
    pub namespace: String,
    /// The UTF-8 payload (JSON); empty for binary payloads, which are not used here.
    pub payload: String,
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_bytes(out: &mut Vec<u8>, field: u8, b: &[u8]) {
    out.push(field << 3 | 2);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// Encodes a message as the protobuf `CastMessage` (protocol version 0, string payload).
pub fn encode_message(m: &CastMessage) -> Vec<u8> {
    let mut out = vec![1 << 3, 0];
    put_bytes(&mut out, 2, m.source.as_bytes());
    put_bytes(&mut out, 3, m.destination.as_bytes());
    put_bytes(&mut out, 4, m.namespace.as_bytes());
    out.extend_from_slice(&[5 << 3, 0]);
    put_bytes(&mut out, 6, m.payload.as_bytes());
    out
}

fn get_varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Decodes a protobuf `CastMessage`; unknown fields are skipped, malformed input is an error.
pub fn decode_message(b: &[u8]) -> Result<CastMessage> {
    let bad = || Error::Protocol("malformed Cast message".to_owned());
    let mut m = CastMessage::default();
    let mut at = 0;
    while at < b.len() {
        let key = get_varint(b, &mut at).ok_or_else(bad)?;
        match key & 7 {
            0 => {
                get_varint(b, &mut at).ok_or_else(bad)?;
            }
            1 => at = at.checked_add(8).filter(|&e| e <= b.len()).ok_or_else(bad)?,
            5 => at = at.checked_add(4).filter(|&e| e <= b.len()).ok_or_else(bad)?,
            2 => {
                let len = usize::try_from(get_varint(b, &mut at).ok_or_else(bad)?).map_err(|_| bad())?;
                let end = at.checked_add(len).filter(|&e| e <= b.len()).ok_or_else(bad)?;
                let text = || String::from_utf8_lossy(&b[at..end]).into_owned();
                match key >> 3 {
                    2 => m.source = text(),
                    3 => m.destination = text(),
                    4 => m.namespace = text(),
                    6 => m.payload = text(),
                    _ => {}
                }
                at = end;
            }
            _ => return Err(bad()),
        }
    }
    Ok(m)
}

/// Takes one whole frame (4-byte big-endian length, then the message) off the front of
/// `buf`: `Ok(None)` if it is not complete yet, an error if it is longer than [`MAX_FRAME`].
pub fn take_frame(buf: &mut Vec<u8>) -> Result<Option<CastMessage>> {
    let Some(len) = buf.get(..4).map(|l| u32::from_be_bytes([l[0], l[1], l[2], l[3]]) as usize) else {
        return Ok(None);
    };
    if len > MAX_FRAME {
        return Err(Error::Protocol(format!("Cast frame of {len} bytes")));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let m = decode_message(&buf[4..4 + len]);
    buf.drain(..4 + len);
    m.map(Some)
}

/// What the device last said about our media.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MediaView {
    /// The media session the current track plays in.
    pub session: Option<i64>,
    /// `PLAYING`, `PAUSED`, `BUFFERING` or `IDLE`.
    pub state: String,
    /// Why it is idle: `FINISHED`, `CANCELLED`, `INTERRUPTED` or `ERROR`.
    pub idle_reason: String,
    /// Seconds played.
    pub time: f64,
    /// When `time` was reported.
    pub at: Option<Instant>,
    /// The device dropped our app or failed: why.
    pub error: Option<String>,
    /// Another sender took the device over.
    pub taken_over: bool,
}

/// Applies a media-channel payload to `view`; returns the request id it answers, if any.
pub fn apply_media(payload: &str, view: &mut MediaView) -> Option<i64> {
    let v: Value = serde_json::from_str(payload).ok()?;
    let request = v.get("requestId").and_then(Value::as_i64);
    match v.get("type").and_then(Value::as_str)? {
        "MEDIA_STATUS" => {
            for s in v.get("status").and_then(Value::as_array).into_iter().flatten() {
                let Some(id) = s.get("mediaSessionId").and_then(Value::as_i64) else { continue };
                if view.session.is_none() && request.is_some() {
                    view.session = Some(id);
                }
                if view.session != Some(id) {
                    continue;
                }
                if let Some(st) = s.get("playerState").and_then(Value::as_str) {
                    view.state = plain(st);
                }
                view.idle_reason = plain(s.get("idleReason").and_then(Value::as_str).unwrap_or_default());
                if let Some(t) =
                    s.get("currentTime").and_then(Value::as_f64).filter(|t| t.is_finite() && *t >= 0.0)
                {
                    view.time = t;
                    view.at = Some(Instant::now());
                }
            }
        }
        t @ ("LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST") => {
            let reason = v.get("reason").and_then(Value::as_str).unwrap_or_default();
            view.error = Some(format!("{t} {}", plain(reason)).trim().to_owned());
        }
        _ => {}
    }
    request
}

/// In a receiver status payload, the transport id of the running `app`; `Some(None)` if the
/// payload is a status without it.
pub fn app_transport(payload: &str, app: &str) -> Option<Option<String>> {
    let v: Value = serde_json::from_str(payload).ok()?;
    if v.get("type").and_then(Value::as_str)? != "RECEIVER_STATUS" {
        return None;
    }
    let apps = v.pointer("/status/applications").and_then(Value::as_array);
    Some(
        apps.into_iter()
            .flatten()
            .find(|a| a.get("appId").and_then(Value::as_str) == Some(app))
            .and_then(|a| a.get("transportId").and_then(Value::as_str))
            .map(str::to_owned),
    )
}

/// Accepts any certificate: Cast devices present self-signed ones (see the module notes).
/// Signatures are still checked, so the session is with whoever holds the certificate's key.
#[derive(Debug)]
struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_error(e: rustls::Error) -> Error {
    Error::OutputUnavailable(format!("TLS: {e}"))
}

/// The byte stream to a device: TLS in use, plain TCP in tests.
trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// Opens the stream to a device.
type Connector = fn(SocketAddr) -> Result<Box<dyn Stream>>;

fn tcp(addr: SocketAddr) -> Result<TcpStream> {
    let tcp =
        TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(crate::error::unreachable_io)?;
    tcp.set_read_timeout(Some(Duration::from_millis(100)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(5)))?;
    tcp.set_nodelay(true)?;
    Ok(tcp)
}

/// Completes the TLS handshake before the caller encodes. A timeout here is the device
/// not answering, not a protocol fault.
fn finish_handshake(conn: &mut ClientConnection, tcp: &mut TcpStream) -> Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(5)))?;
    while conn.is_handshaking() {
        match conn.complete_io(tcp) {
            Ok((0, 0)) => {
                return Err(Error::OutputUnavailable("TLS: the device closed the connection".to_owned()));
            }
            Ok(_) => {}
            Err(e) => return Err(Error::OutputUnavailable(format!("TLS: {e}"))),
        }
    }
    tcp.set_read_timeout(Some(Duration::from_millis(100)))?;
    Ok(())
}

fn connect(addr: SocketAddr) -> Result<Box<dyn Stream>> {
    #[expect(
        deprecated,
        reason = "ring has no post-quantum key exchange, which Cast devices do not offer either; aws-lc would add cmake and NASM to every build"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(tls_error)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
        .with_no_client_auth();
    let mut tcp = tcp(addr)?;
    let mut conn = ClientConnection::new(Arc::new(config), ServerName::IpAddress(addr.ip().into()))
        .map_err(tls_error)?;
    finish_handshake(&mut conn, &mut tcp)?;
    Ok(Box::new(StreamOwned::new(conn, tcp)))
}

/// A request to the session thread.
enum Req {
    Load { url: String, title: String, reply: Sender<Result<()>> },
    Media(&'static str),
}

/// The connection to one device, run by its own thread so heartbeats are answered while the
/// player waits.
struct Session {
    tx: Sender<Req>,
    view: Arc<Mutex<MediaView>>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    fn start(addr: SocketAddr, connector: Connector) -> Result<Session> {
        let tls = connector(addr)?;
        let (tx, rx) = mpsc::channel();
        let view = Arc::new(Mutex::new(MediaView::default()));
        let thread = {
            let view = Arc::clone(&view);
            std::thread::Builder::new().name("dsdamp-cast".to_owned()).spawn(move || {
                let mut c = Conn {
                    tls,
                    buf: Vec::new(),
                    request: 0,
                    transport: None,
                    view,
                    last_ping: Instant::now(),
                };
                if let Err(e) = c.run(&rx) {
                    c.set(|v| v.error = Some(e.to_string()));
                }
            })?
        };
        Ok(Session { tx, view, thread: Some(thread) })
    }

    fn view(&self) -> MediaView {
        self.view.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn send(&self, r: Req) -> Result<()> {
        self.tx.send(r).map_err(|_| Error::Protocol("the Cast connection has closed".to_owned()))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Dropping the sender ends the thread's loop.
        let (tx, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.tx, tx));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Conn {
    tls: Box<dyn Stream>,
    buf: Vec<u8>,
    request: i64,
    transport: Option<String>,
    view: Arc<Mutex<MediaView>>,
    last_ping: Instant,
}

impl Conn {
    fn set(&self, f: impl FnOnce(&mut MediaView)) {
        f(&mut self.view.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn send(&mut self, dest: &str, ns: &str, payload: &Value) -> Result<()> {
        let m = CastMessage {
            source: SENDER.to_owned(),
            destination: dest.to_owned(),
            namespace: ns.to_owned(),
            payload: payload.to_string(),
        };
        let body = encode_message(&m);
        let len = u32::try_from(body.len()).map_err(|_| Error::Protocol("message too long".to_owned()))?;
        self.tls.write_all(&len.to_be_bytes()).map_err(crate::error::unreachable_io)?;
        self.tls.write_all(&body).map_err(crate::error::unreachable_io)?;
        self.tls.flush().map_err(crate::error::unreachable_io)?;
        Ok(())
    }

    fn next_id(&mut self) -> i64 {
        self.request += 1;
        self.request
    }

    /// Reads what has arrived and handles each message: heartbeats, receiver and media
    /// status. Returns the request ids answered.
    fn pump(&mut self) -> Result<Vec<i64>> {
        let mut chunk = [0u8; 16 * 1024];
        match self.tls.read(&mut chunk) {
            Ok(0) => return Err(Error::Protocol("the device closed the connection".to_owned())),
            Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(crate::error::unreachable_io(e)),
        }
        let mut answered = Vec::new();
        while let Some(m) = take_frame(&mut self.buf)? {
            match m.namespace.as_str() {
                NS_HEARTBEAT if m.payload.contains("\"PING\"") => {
                    self.send(&m.source, NS_HEARTBEAT, &json!({"type": "PONG"}))?;
                }
                NS_RECEIVER => {
                    if let Some(t) = app_transport(&m.payload, DEFAULT_RECEIVER) {
                        if t.is_none() && self.transport.is_some() {
                            // The app has quit (idle timeout, another sender): its transport
                            // and media session are gone, so the next load launches it again.
                            self.transport = None;
                            self.set(|v| {
                                v.taken_over = true;
                                v.session = None;
                            });
                        }
                        if t.is_some() {
                            self.transport = t;
                        }
                    }
                    if let Some(id) = serde_json::from_str::<Value>(&m.payload)
                        .ok()
                        .and_then(|v| v.get("requestId").and_then(Value::as_i64))
                    {
                        answered.push(id);
                    }
                }
                NS_MEDIA => {
                    let mut view = self.view.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(id) = apply_media(&m.payload, &mut view) {
                        answered.push(id);
                    }
                }
                _ => {}
            }
        }
        if self.last_ping.elapsed() >= PING_EVERY {
            self.last_ping = Instant::now();
            self.send(RECEIVER, NS_HEARTBEAT, &json!({"type": "PING"}))?;
        }
        Ok(answered)
    }

    /// Pumps until request `id` is answered or [`TIMEOUT`] passes.
    fn wait(&mut self, id: i64) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if self.pump()?.contains(&id) {
                return Ok(());
            }
        }
        Err(Error::OutputUnavailable("the device did not answer".to_owned()))
    }

    fn load(&mut self, url: &str, title: &str) -> Result<()> {
        if self.transport.is_none() {
            let id = self.next_id();
            self.send(
                RECEIVER,
                NS_RECEIVER,
                &json!({"type": "LAUNCH", "appId": DEFAULT_RECEIVER, "requestId": id}),
            )?;
            self.wait(id)?;
        }
        let transport = self
            .transport
            .clone()
            .ok_or_else(|| Error::Protocol("the receiver app did not start".to_owned()))?;
        self.send(&transport, NS_CONNECTION, &json!({"type": "CONNECT"}))?;
        self.set(|v| *v = MediaView::default());
        let id = self.next_id();
        let load = json!({
            "type": "LOAD",
            "requestId": id,
            "autoplay": true,
            "currentTime": 0,
            "media": {
                "contentId": url,
                "contentType": "audio/flac",
                "streamType": "BUFFERED",
                "metadata": {"metadataType": 3, "title": title},
            },
        });
        self.send(&transport, NS_MEDIA, &load)?;
        self.wait(id)?;
        let view = self.view.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match (view.error, view.session) {
            (Some(e), _) => Err(Error::Refused { action: "LOAD".to_owned(), detail: e }),
            (None, None) => Err(Error::Protocol("no media session after LOAD".to_owned())),
            (None, Some(_)) => Ok(()),
        }
    }

    fn media(&mut self, kind: &str) -> Result<()> {
        let (Some(transport), Some(session)) =
            (self.transport.clone(), self.view.lock().unwrap_or_else(PoisonError::into_inner).session)
        else {
            return Ok(());
        };
        let id = self.next_id();
        self.send(&transport, NS_MEDIA, &json!({"type": kind, "mediaSessionId": session, "requestId": id}))
    }

    fn run(&mut self, rx: &Receiver<Req>) -> Result<()> {
        self.send(RECEIVER, NS_CONNECTION, &json!({"type": "CONNECT"}))?;
        let mut last_status = Instant::now();
        loop {
            match rx.try_recv() {
                Ok(Req::Load { url, title, reply }) => {
                    let r = self.load(&url, &title);
                    let _ = reply.send(r);
                }
                Ok(Req::Media(kind)) => self.media(kind)?,
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(t) = self.transport.clone() {
                        let _ = self.send(&t, NS_CONNECTION, &json!({"type": "CLOSE"}));
                    }
                    let _ = self.send(RECEIVER, NS_CONNECTION, &json!({"type": "CLOSE"}));
                    return Ok(());
                }
            }
            if last_status.elapsed() >= STATUS_EVERY {
                last_status = Instant::now();
                self.media("GET_STATUS")?;
            }
            self.pump()?;
        }
    }
}

/// A Cast device on the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastDevice {
    /// The name the Google Home app shows.
    pub name: String,
    /// The model, for example `Chromecast Audio`.
    pub model: String,
    /// Its Cast address (port 8009 usually).
    pub addr: SocketAddr,
}

/// Finds the Cast devices that answer within `wait`, sorted by name.
pub fn discover(wait: Duration) -> Result<Vec<CastDevice>> {
    let mdns = |e: mdns_sd::Error| Error::Protocol(format!("mDNS: {e}"));
    let daemon = mdns_sd::ServiceDaemon::new().map_err(mdns)?;
    let events = daemon.browse(SERVICE).map_err(mdns)?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<CastDevice> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else { break };
        if let mdns_sd::ServiceEvent::ServiceResolved(s) = event {
            let Some(ip) = s.get_addresses_v4().into_iter().next() else { continue };
            let txt = |k: &str| s.txt_properties.get_property_val_str(k).map(plain);
            let name = txt("fn").unwrap_or_else(|| plain(s.get_fullname()));
            let d = CastDevice {
                name,
                model: txt("md").unwrap_or_default(),
                addr: SocketAddr::new(IpAddr::V4(ip), s.get_port()),
            };
            if !found.iter().any(|f| f.addr == d.addr) && found.len() < 256 {
                found.push(d);
            }
        }
    }
    // The daemon's own thread stops with it; a failure here leaves nothing to clean.
    let _ = daemon.shutdown();
    found.sort_by_key(|d| d.name.to_lowercase());
    Ok(found)
}

/// The device named `name` (case-insensitive), or the only one if `name` is `None`.
pub fn find(name: Option<&str>, wait: Duration) -> Result<CastDevice> {
    let all = discover(wait)?;
    let names = || all.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
    match name {
        Some(n) => all
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(n))
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("{n:?} (found: {})", names()))),
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(Error::NotFound("no Cast device answered".to_owned())),
        None => Err(Error::NotFound(format!("several devices, name one with --device: {}", names()))),
    }
}

#[derive(Debug)]
struct Current {
    url: String,
    file: PathBuf,
    paused: bool,
    /// The encode, until the track is released.
    encoding: Option<Encoding>,
}

/// Plays through one Cast device.
pub struct CastRenderer {
    device: CastDevice,
    session: Option<Session>,
    server: Option<MediaServer>,
    dir: Option<WorkDir>,
    current: Option<Current>,
    tracks: u64,
    connector: Connector,
}

impl std::fmt::Debug for CastRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CastRenderer").field("device", &self.device).finish_non_exhaustive()
    }
}

impl CastRenderer {
    /// A renderer for `device`; it connects when the first track starts.
    pub fn new(device: CastDevice) -> CastRenderer {
        CastRenderer {
            device,
            session: None,
            server: None,
            dir: None,
            current: None,
            tracks: 0,
            connector: connect,
        }
    }

    fn session(&mut self) -> Result<&Session> {
        if !self.session.as_ref().is_some_and(Session::alive) {
            self.session = Some(Session::start(self.device.addr, self.connector)?);
        }
        self.session.as_ref().ok_or_else(|| Error::Protocol("Cast session".to_owned()))
    }

    fn begin(&mut self, source: Box<dyn Source>) -> Result<OutputInfo> {
        self.session()?;
        if self.dir.is_none() {
            self.dir = Some(WorkDir::create("cast")?);
        }
        let dir = self.dir.as_ref().ok_or_else(|| Error::Protocol("work directory".to_owned()))?;
        self.tracks += 1;
        let (created, file) = dir.create_file(&format!("track-{}.flac", self.tracks))?;
        let title = source.info().title.clone();
        let started = Encoding::start(source, MAX_RATE, created).and_then(|e| {
            e.wait_head(HEAD_START)?;
            Ok(e)
        });
        let encoding = match started {
            Ok(e) => e,
            Err(e) => {
                let _ = std::fs::remove_file(&file);
                return Err(e);
            }
        };
        let enc = encoding.format;
        let growth = encoding.growth();
        // From here on `release` cancels the encode and removes the file.
        self.current =
            Some(Current { url: String::new(), file: file.clone(), paused: false, encoding: Some(encoding) });
        if self.server.is_none() {
            let ip = crate::sonos::local_ip_for(&self.device.addr.to_string())?;
            self.server = Some(MediaServer::bind(ip)?);
        }
        let url = self
            .server
            .as_ref()
            .map(|s| s.publish_growing(file, "audio/flac", "flac", Some(growth)))
            .unwrap_or_default();
        if let Some(c) = &mut self.current {
            c.url.clone_from(&url);
        }
        let (reply, answer) = mpsc::channel();
        self.session()?.send(Req::Load { url, title, reply })?;
        answer
            .recv_timeout(TIMEOUT * 2)
            .map_err(|_| Error::OutputUnavailable("the device did not load the track".to_owned()))??;
        Ok(OutputInfo::new(
            format!("Cast {}", self.device.name),
            format!("FLAC 24-bit {}, {} ch", khz(enc.rate), enc.channels),
        ))
    }

    fn release(&mut self) {
        if let Some(mut c) = self.current.take() {
            if let Some(s) = &self.server {
                s.withdraw(&c.url);
            }
            // Cancels the encode and ends any stream of the file still open.
            drop(c.encoding.take());
            let _ = std::fs::remove_file(&c.file);
        }
    }
}

impl Drop for CastRenderer {
    fn drop(&mut self) {
        self.stop();
        self.session = None;
    }
}

impl Renderer for CastRenderer {
    fn name(&self) -> String {
        format!("Cast {}", self.device.name)
    }

    fn engine_gain(&self) -> bool {
        false
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        self.release();
        self.begin(source).map_err(|e| {
            self.release();
            e.into()
        })
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        if let (Some(s), Some(c)) = (&self.session, &mut self.current) {
            s.send(Req::Media(if paused { "PAUSE" } else { "PLAY" }))?;
            c.paused = paused;
        }
        Ok(())
    }

    fn stop(&mut self) {
        if let (Some(s), Some(_)) = (&self.session, &self.current) {
            // The device may be gone already; stopping is best effort.
            let _ = s.send(Req::Media("STOP"));
        }
        self.release();
    }

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        let (Some(s), Some(c)) = (&self.session, &self.current) else { return Ok(Progress::default()) };
        if let Some(e) = &c.encoding {
            e.check()?;
        }
        let v = s.view();
        if let Some(e) = v.error {
            return Err(Error::Protocol(e).into());
        }
        if !s.alive() {
            return Err(Error::Protocol("the Cast connection has closed".to_owned()).into());
        }
        if v.state == "IDLE" && v.idle_reason == "ERROR" {
            return Err(Error::Protocol("the device could not play the track".to_owned()).into());
        }
        let extra = match v.at {
            Some(at) if v.state == "PLAYING" && !c.paused => at.elapsed(),
            _ => Duration::ZERO,
        };
        let position = Duration::from_secs_f64(v.time) + extra;
        let finished =
            v.taken_over || (v.session.is_some() && v.state == "IDLE" && !v.idle_reason.is_empty());
        Ok(Progress::new(position, finished))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn messages_round_trip() {
        let m = CastMessage {
            source: SENDER.to_owned(),
            destination: RECEIVER.to_owned(),
            namespace: NS_HEARTBEAT.to_owned(),
            payload: "{\"type\":\"PING\"}".to_owned(),
        };
        let body = encode_message(&m);
        assert_eq!(decode_message(&body).unwrap(), m);
        let mut framed = (body.len() as u32).to_be_bytes().to_vec();
        framed.extend_from_slice(&body);
        framed.extend_from_slice(&[0, 0]);
        assert_eq!(take_frame(&mut framed).unwrap(), Some(m));
        assert_eq!(framed, [0, 0]);
        assert_eq!(take_frame(&mut framed).unwrap(), None);
        let mut huge = vec![0xff, 0xff, 0xff, 0xff];
        assert!(take_frame(&mut huge).is_err());
        assert!(decode_message(&[0x12, 0x05, b'a']).is_err());
        assert!(decode_message(&[0x0b]).is_err());
    }

    #[test]
    fn media_status() {
        let mut v = MediaView::default();
        let id = apply_media(
            r#"{"type":"MEDIA_STATUS","requestId":4,"status":[{"mediaSessionId":7,"playerState":"BUFFERING","currentTime":0}]}"#,
            &mut v,
        );
        assert_eq!((id, v.session, v.state.as_str()), (Some(4), Some(7), "BUFFERING"));
        apply_media(
            r#"{"type":"MEDIA_STATUS","requestId":0,"status":[{"mediaSessionId":9,"playerState":"PLAYING"}]}"#,
            &mut v,
        );
        assert_eq!(v.state, "BUFFERING", "another session is ignored");
        apply_media(
            r#"{"type":"MEDIA_STATUS","requestId":0,"status":[{"mediaSessionId":7,"playerState":"IDLE","idleReason":"FINISHED","currentTime":12.5}]}"#,
            &mut v,
        );
        assert_eq!((v.state.as_str(), v.idle_reason.as_str(), v.time), ("IDLE", "FINISHED", 12.5));
        let mut v = MediaView::default();
        apply_media(r#"{"type":"LOAD_FAILED","requestId":2}"#, &mut v);
        assert_eq!(v.error.as_deref(), Some("LOAD_FAILED"));
        assert_eq!(apply_media("not json", &mut v), None);

        // Escape sequences in a device's text never reach the terminal.
        let payload = serde_json::json!({
            "type": "LOAD_FAILED",
            "reason": "bad\u{1b}]52;c;QUJD\u{7}\u{1b}[2J\u{9b}x",
        })
        .to_string();
        let mut v = MediaView::default();
        apply_media(&payload, &mut v);
        assert_eq!(v.error.as_deref(), Some("LOAD_FAILED bad]52;c;QUJD[2Jx"));
        let payload = serde_json::json!({
            "type": "MEDIA_STATUS",
            "requestId": 1,
            "status": [{"mediaSessionId": 1, "playerState": "IDLE\u{1b}c", "idleReason": "ERR\u{1b}]0;x\u{7}"}],
        })
        .to_string();
        let mut v = MediaView::default();
        apply_media(&payload, &mut v);
        assert_eq!((v.state.as_str(), v.idle_reason.as_str()), ("IDLEc", "ERR]0;x"));
    }

    #[test]
    fn receiver_status() {
        let s = r#"{"type":"RECEIVER_STATUS","requestId":1,"status":{"applications":[{"appId":"CC1AD845","transportId":"web-5"}]}}"#;
        assert_eq!(app_transport(s, DEFAULT_RECEIVER), Some(Some("web-5".to_owned())));
        assert_eq!(app_transport(r#"{"type":"RECEIVER_STATUS","status":{}}"#, DEFAULT_RECEIVER), Some(None));
        assert_eq!(app_transport(r#"{"type":"PONG"}"#, DEFAULT_RECEIVER), None);
    }

    fn plain(addr: SocketAddr) -> Result<Box<dyn Stream>> {
        Ok(Box::new(tcp(addr)?))
    }

    fn write_frame(out: &mut TcpStream, ns: &str, payload: &Value) {
        let m = CastMessage {
            source: "web-1".to_owned(),
            destination: SENDER.to_owned(),
            namespace: ns.to_owned(),
            payload: payload.to_string(),
        };
        let body = encode_message(&m);
        out.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
        out.write_all(&body).unwrap();
    }

    /// Fetches the track and returns its FLAC STREAMINFO rate.
    fn fetched_rate(url: &str) -> u32 {
        let u = crate::http::parse_url(url).unwrap();
        let mut c = TcpStream::connect(&u.authority).unwrap();
        write!(c, "GET {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", u.path).unwrap();
        let mut all = Vec::new();
        c.read_to_end(&mut all).unwrap();
        let body = &all[all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4..];
        assert_eq!(&body[..4], b"fLaC");
        // STREAMINFO: the rate is the first 20 bits after min/max block and frame sizes.
        let si = &body[8..];
        (u32::from(si[10]) << 12) | (u32::from(si[11]) << 4) | (u32::from(si[12]) >> 4)
    }

    /// A fake device: answers LAUNCH, LOAD and GET_STATUS, pings once, and ends the track
    /// after a few status requests. With `app_quits`, the receiver app quits as each track
    /// ends, as it does after its idle timeout, and a later LOAD to its old transport id is
    /// never answered. Returns what it saw.
    fn fake_device(listener: std::net::TcpListener, seen: Arc<Mutex<Vec<String>>>, app_quits: bool) {
        let (mut conn, _) = listener.accept().unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write_frame(&mut conn, NS_HEARTBEAT, &json!({"type": "PING"}));
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut statuses = 0;
        let mut transport: Option<String> = None;
        let mut launches = 0;
        loop {
            let n = match conn.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some(m) = take_frame(&mut buf).unwrap() {
                let v: Value = serde_json::from_str(&m.payload).unwrap();
                let kind = v["type"].as_str().unwrap_or_default().to_owned();
                let id = v["requestId"].as_i64().unwrap_or(0);
                seen.lock().unwrap().push(kind.clone());
                match kind.as_str() {
                    "LAUNCH" => {
                        launches += 1;
                        let t = format!("web-{launches}");
                        write_frame(
                            &mut conn,
                            NS_RECEIVER,
                            &json!({"type": "RECEIVER_STATUS", "requestId": id,
                                    "status": {"applications": [{"appId": DEFAULT_RECEIVER, "transportId": t}]}}),
                        );
                        transport = Some(t);
                    }
                    "LOAD" if transport.as_deref() != Some(m.destination.as_str()) => {
                        seen.lock().unwrap().push(format!("LOAD to dead {}", m.destination));
                    }
                    "LOAD" => {
                        statuses = 0;
                        assert_eq!(v["media"]["metadata"]["title"], "sine");
                        let rate = fetched_rate(v["media"]["contentId"].as_str().unwrap());
                        seen.lock().unwrap().push(format!("rate {rate}"));
                        write_frame(
                            &mut conn,
                            NS_MEDIA,
                            &json!({"type": "MEDIA_STATUS", "requestId": id,
                                    "status": [{"mediaSessionId": 1, "playerState": "PLAYING", "currentTime": 0.0}]}),
                        );
                    }
                    "GET_STATUS" => {
                        statuses += 1;
                        let st = if statuses > 2 {
                            if app_quits && transport.take().is_some() {
                                write_frame(
                                    &mut conn,
                                    NS_RECEIVER,
                                    &json!({"type": "RECEIVER_STATUS", "status": {"applications": []}}),
                                );
                            }
                            json!({"mediaSessionId": 1, "playerState": "IDLE", "idleReason": "FINISHED"})
                        } else {
                            json!({"mediaSessionId": 1, "playerState": "PLAYING", "currentTime": 0.5})
                        };
                        write_frame(
                            &mut conn,
                            NS_MEDIA,
                            &json!({"type": "MEDIA_STATUS", "requestId": id, "status": [st]}),
                        );
                    }
                    _ => {}
                }
            }
        }
    }

    fn write_dsf(path: &std::path::Path) {
        use dsd2pcm::io::DsdWrite as _;
        let rate = 2_822_400u32;
        let samples = u64::from(rate);
        let bytes = usize::try_from(samples / 8).unwrap();
        let (mut integ, mut y) = (0.0f64, 0.0f64);
        let mut ch = vec![0u8; bytes];
        for (n, byte) in ch.iter_mut().enumerate() {
            for bit in 0..8 {
                let t = (n * 8 + bit) as f64 / f64::from(rate);
                integ += 0.5 * (std::f64::consts::TAU * 1000.0 * t).sin() - y;
                y = if integ >= 0.0 { 1.0 } else { -1.0 };
                if y > 0.0 {
                    *byte |= 0x80 >> bit;
                }
            }
        }
        let f = std::io::BufWriter::new(File::create(path).unwrap());
        let mut w = dsd2pcm::dsf::DsfWriter::new(f, 2, rate, None).unwrap();
        w.write_bytes(&[ch.clone(), ch]).unwrap();
        w.finish(samples).unwrap();
    }

    #[test]
    fn a_track_plays_to_its_end_on_a_fake_device() {
        use dsdamp_engine::player::{Command, Event, Player, Status};
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-cast-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dsf = dir.join("sine.dsf");
        write_dsf(&dsf);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || fake_device(listener, seen, false));
        }
        let device = CastDevice { name: "Test".to_owned(), model: "Fake".to_owned(), addr };
        let mut renderer = CastRenderer::new(device);
        renderer.connector = plain;
        let player = Player::spawn(Box::new(renderer)).unwrap();
        let events = player.subscribe();
        player.send(Command::Open(vec![dsf])).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut output = None;
        loop {
            assert!(Instant::now() < deadline, "timed out; device saw {:?}", seen.lock().unwrap());
            match events.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::QueueEnded) => break,
                Ok(Event::TrackFailed { error, .. }) => panic!("track failed: {error}"),
                Ok(Event::State(s)) if s.status == Status::Playing => output = s.output,
                _ => {}
            }
        }
        let out = output.unwrap();
        assert_eq!((out.device.as_str(), out.format.as_str()), ("Cast Test", "FLAC 24-bit 88.2 kHz, 2 ch"));
        let seen = seen.lock().unwrap().clone();
        assert!(seen.contains(&"PONG".to_owned()), "{seen:?}");
        let flow: Vec<&str> = seen.iter().map(String::as_str).filter(|k| *k != "PONG").take(5).collect();
        assert_eq!(flow, ["CONNECT", "LAUNCH", "CONNECT", "LOAD", "rate 88200"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The receiver app quits between two tracks: the second track launches it again instead
    /// of loading to the old transport id (#95).
    #[test]
    fn a_track_after_the_app_quit_launches_it_again() {
        use dsdamp_engine::player::{Command, Event, Player};
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-cast-quit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dsf = dir.join("sine.dsf");
        write_dsf(&dsf);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || fake_device(listener, seen, true));
        }
        let device = CastDevice { name: "Test".to_owned(), model: "Fake".to_owned(), addr };
        let mut renderer = CastRenderer::new(device);
        renderer.connector = plain;
        let player = Player::spawn(Box::new(renderer)).unwrap();
        let events = player.subscribe();
        player.send(Command::Open(vec![dsf.clone(), dsf])).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline, "timed out; device saw {:?}", seen.lock().unwrap());
            match events.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::QueueEnded) => break,
                Ok(Event::TrackFailed { error, .. }) => {
                    panic!("track failed: {error}; device saw {:?}", seen.lock().unwrap())
                }
                _ => {}
            }
        }
        let seen = seen.lock().unwrap().clone();
        assert!(!seen.iter().any(|k| k.starts_with("LOAD to dead")), "{seen:?}");
        assert_eq!(seen.iter().filter(|k| *k == "LAUNCH").count(), 2, "{seen:?}");
        assert_eq!(seen.iter().filter(|k| *k == "LOAD").count(), 2, "{seen:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn tiny_wav(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-cast-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.wav");
        let data = [0u8; 4];
        let data_len = data.len() as u32;
        let mut body = Vec::new();
        body.extend(b"RIFF");
        body.extend((36 + data_len).to_le_bytes());
        body.extend(b"WAVEfmt ");
        body.extend(16u32.to_le_bytes());
        body.extend(1u16.to_le_bytes());
        body.extend(2u16.to_le_bytes());
        body.extend(44_100u32.to_le_bytes());
        body.extend((44_100u32 * 4).to_le_bytes());
        body.extend(4u16.to_le_bytes());
        body.extend(16u16.to_le_bytes());
        body.extend(b"data");
        body.extend(data_len.to_le_bytes());
        body.extend(data);
        std::fs::write(&path, body).unwrap();
        (dir, path)
    }

    fn device() -> CastDevice {
        CastDevice { name: "Test".to_owned(), model: "Fake".to_owned(), addr: "127.0.0.1:9".parse().unwrap() }
    }

    fn refused(_: SocketAddr) -> Result<Box<dyn Stream>> {
        Err(Error::OutputUnavailable("connection refused".to_owned()))
    }

    fn timed_out(_: SocketAddr) -> Result<Box<dyn Stream>> {
        Err(Error::OutputUnavailable("timed out".to_owned()))
    }

    fn tls_failed(_: SocketAddr) -> Result<Box<dyn Stream>> {
        Err(Error::OutputUnavailable("TLS: handshake failed".to_owned()))
    }

    #[test]
    fn a_device_that_cannot_be_reached_is_not_encoded() {
        let (dir, path) = tiny_wav("down");
        for connector in [refused, timed_out, tls_failed] {
            let src = dsdamp_engine::source::open(&path).unwrap();
            let mut renderer = CastRenderer::new(device());
            renderer.connector = connector;
            let err = renderer.start(src).unwrap_err();
            assert!(err.is_output_level(), "{err}");
            assert_eq!(renderer.tracks, 0, "the track was encoded");
            assert!(renderer.dir.is_none());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A plain listener is not a Cast device: the handshake fails before any audio is read.
    #[test]
    fn a_port_that_is_not_tls_is_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = listener.accept() {
                let mut b = [0u8; 128];
                let _ = c.read(&mut b);
            }
        });
        let err = match connect(addr) {
            Err(e) => e,
            Ok(_) => panic!("a plain port completed TLS"),
        };
        assert!(matches!(err, Error::OutputUnavailable(ref m) if m.starts_with("TLS:")), "{err}");
    }

    /// The device accepts the session and then refuses the track.
    #[test]
    fn a_device_that_answers_and_refuses_stays_a_track_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = match conn.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                while let Some(m) = take_frame(&mut buf).unwrap() {
                    let v: Value = serde_json::from_str(&m.payload).unwrap_or(json!({}));
                    let kind = v["type"].as_str().unwrap_or("");
                    let id = v["requestId"].as_i64().unwrap_or(0);
                    if kind == "LAUNCH" {
                        write_frame(
                            &mut conn,
                            NS_RECEIVER,
                            &json!({"type": "RECEIVER_STATUS", "requestId": id,
                                    "status": {"applications": [{"appId": DEFAULT_RECEIVER, "transportId": "web-1"}]}}),
                        );
                    } else if kind == "LOAD" {
                        write_frame(&mut conn, NS_MEDIA, &json!({"type": "LOAD_FAILED", "requestId": id}));
                    }
                }
            }
        });
        let (dir, path) = tiny_wav("refuse");
        let src = dsdamp_engine::source::open(&path).unwrap();
        let mut renderer =
            CastRenderer::new(CastDevice { name: "Test".to_owned(), model: "Fake".to_owned(), addr });
        renderer.connector = plain;
        let err = renderer.start(src).unwrap_err();
        assert!(!err.is_output_level(), "{err}");
        assert!(err.to_string().contains("refused"), "{err}");
        assert!(renderer.tracks > 0, "the reachable device was not encoded");
        let _ = std::fs::remove_dir_all(dir);
    }
}
