//! A small HTTP/1.1 server that lets devices on the local network pull published files
//! (GET and HEAD, single byte ranges, CORS), and a small client for device control.
//!
//! Everything a device sends is untrusted: headers are capped at [`MAX_HEAD`] bytes, response
//! bodies at [`MAX_BODY`], parsing never panics, and every parser here has a fuzz target
//! (`fuzz/`). Published files sit under unguessable paths; the server binds to the one local
//! address that reaches the device, never to every interface.

use crate::error::{Error, Result, unreachable_io};
use crate::stream::{Growth, STEP};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The largest request or response head accepted.
pub const MAX_HEAD: usize = 8 * 1024;
/// The largest response body the client reads.
pub const MAX_BODY: usize = 1 << 20;
/// Connections served at once.
const MAX_CONNECTIONS: usize = 32;
/// Connections served at once for one peer address.
const MAX_PER_PEER: usize = 4;
/// How long a client may take to send one whole request head, however it paces its bytes.
const HEAD_DEADLINE: Duration = Duration::from_secs(10);
/// Requests served on one connection.
const MAX_REQUESTS: usize = 1000;
/// How long a connection may sit idle before a request starts, or a device may take to read.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a request for part of a file that is still being written waits for its end.
const GROWING_WAIT: Duration = Duration::from_secs(300);

/// The request methods the server knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// GET.
    Get,
    /// HEAD.
    Head,
    /// Anything else (answered with 405).
    Other,
}

/// A byte range as the request gives it, before it is checked against a length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// `bytes=a-` or `bytes=a-b`.
    From(u64, Option<u64>),
    /// `bytes=-n`: the last `n` bytes.
    Suffix(u64),
}

impl ByteRange {
    /// The first and last byte for a body of `len` bytes, or `None` if unsatisfiable.
    pub fn resolve(self, len: u64) -> Option<(u64, u64)> {
        if len == 0 {
            return None;
        }
        match self {
            ByteRange::From(a, b) => {
                let last = b.unwrap_or(len - 1).min(len - 1);
                (a <= last).then_some((a, last))
            }
            ByteRange::Suffix(0) => None,
            ByteRange::Suffix(n) => Some((len.saturating_sub(n), len - 1)),
        }
    }
}

/// A parsed request head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The method.
    pub method: Method,
    /// The request target as sent.
    pub path: String,
    /// The one byte range asked for, if any (several ranges are served as the whole body).
    pub range: Option<ByteRange>,
    /// The client asked to close the connection (or speaks HTTP/1.0).
    pub close: bool,
}

/// Parses `bytes=...`; `None` for anything else or several ranges.
pub fn parse_range(v: &str) -> Option<ByteRange> {
    let spec = v.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        return b.parse().ok().map(ByteRange::Suffix);
    }
    let a: u64 = a.parse().ok()?;
    let b = if b.is_empty() { None } else { Some(b.parse().ok()?) };
    if b.is_some_and(|b| b < a) {
        return None;
    }
    Some(ByteRange::From(a, b))
}

/// Splits a head (everything before the blank line) into its first line and its headers.
/// Header names come back in lower case.
pub(crate) fn split_head(head: &str) -> Result<(&str, Vec<(String, &str)>)> {
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) =
            line.split_once(':').ok_or_else(|| Error::Protocol("header without a colon".to_owned()))?;
        if headers.len() >= 100 {
            return Err(Error::Protocol("too many headers".to_owned()));
        }
        headers.push((name.trim().to_ascii_lowercase(), value.trim()));
    }
    Ok((first, headers))
}

/// Where the head ends (the index after the blank line), if it is complete in `buf`.
pub(crate) fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

/// Parses a request head from `buf`: `Ok(None)` if it is not complete yet, an error if it is
/// malformed or longer than [`MAX_HEAD`]. Returns the request and the bytes it used.
pub fn parse_request(buf: &[u8]) -> Result<Option<(Request, usize)>> {
    let Some(end) = head_end(&buf[..buf.len().min(MAX_HEAD)]) else {
        return if buf.len() >= MAX_HEAD {
            Err(Error::Protocol("request head too long".to_owned()))
        } else {
            Ok(None)
        };
    };
    let head =
        std::str::from_utf8(&buf[..end - 4]).map_err(|_| Error::Protocol("non-UTF-8 head".to_owned()))?;
    let (first, headers) = split_head(head)?;
    let mut parts = first.split(' ');
    let (Some(method), Some(path), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Error::Protocol("bad request line".to_owned()));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(Error::Protocol("not HTTP/1.x".to_owned()));
    }
    let method = match method {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        _ => Method::Other,
    };
    let mut close = version == "HTTP/1.0";
    let mut range = None;
    for (name, value) in headers {
        match name.as_str() {
            "range" => range = parse_range(value),
            "connection" => close = value.eq_ignore_ascii_case("close"),
            _ => {}
        }
    }
    Ok(Some((Request { method, path: path.to_owned(), range, close }, end)))
}

/// The limits on the clients of a [`MediaServer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most time a client may take to send one request head, from its first byte.
    pub head_deadline: Duration,
    /// Connections served at once for one peer address; more are closed at once.
    pub per_peer: usize,
    /// Connections served at once in all.
    pub total: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { head_deadline: HEAD_DEADLINE, per_peer: MAX_PER_PEER, total: MAX_CONNECTIONS }
    }
}

/// Counts the connections being served, in all and per peer address.
#[derive(Debug)]
struct Slots {
    limits: Limits,
    peers: Mutex<HashMap<IpAddr, usize>>,
}

/// A connection's place; it is given back on drop.
#[derive(Debug)]
struct Slot {
    slots: Arc<Slots>,
    ip: IpAddr,
}

impl Slots {
    fn take(self: &Arc<Slots>, ip: IpAddr) -> Option<Slot> {
        let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        let total: usize = peers.values().sum();
        let mine = peers.get(&ip).copied().unwrap_or(0);
        if total >= self.limits.total || mine >= self.limits.per_peer {
            return None;
        }
        peers.insert(ip, mine + 1);
        Some(Slot { slots: Arc::clone(self), ip })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut peers = self.slots.peers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = peers.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                peers.remove(&self.ip);
            }
        }
    }
}

/// A file the server offers.
#[derive(Debug)]
struct Media {
    path: PathBuf,
    mime: &'static str,
    /// Optional byte slice within `path` (offset, length); `None` serves the whole file.
    slice: Option<(u64, u64)>,
    /// Set while the file may still be growing.
    growth: Option<Arc<Growth>>,
}

type Catalogue = Arc<Mutex<HashMap<String, Arc<Media>>>>;

/// Serves published files to devices on the local network until dropped.
#[derive(Debug)]
pub struct MediaServer {
    addr: SocketAddr,
    files: Catalogue,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    counter: AtomicUsize,
}

impl MediaServer {
    /// Listens on `ip` (a free port) in a thread of its own.
    pub fn bind(ip: IpAddr) -> Result<MediaServer> {
        MediaServer::bind_with(ip, Limits::default())
    }

    /// Like [`MediaServer::bind`], with the given limits on its clients.
    pub fn bind_with(ip: IpAddr, limits: Limits) -> Result<MediaServer> {
        let listener = TcpListener::bind(SocketAddr::new(ip, 0))?;
        let addr = listener.local_addr()?;
        let files: Catalogue = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (files, stop) = (Arc::clone(&files), Arc::clone(&stop));
            std::thread::Builder::new()
                .name("dsdamp-media-server".to_owned())
                .spawn(move || accept_loop(&listener, &files, &stop, limits))?
        };
        Ok(MediaServer { addr, files, stop, thread: Some(thread), counter: AtomicUsize::new(0) })
    }

    /// Where the server listens.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Offers `path` as `mime` under a new unguessable URL, which it returns.
    pub fn publish(&self, path: PathBuf, mime: &'static str, ext: &str) -> String {
        self.publish_growing(path, mime, ext, None)
    }

    /// Offers bytes `offset..offset + len` of `path` as `mime` under a new unguessable URL,
    /// which it returns. Ranges are resolved relative to that slice.
    pub fn publish_slice(
        &self,
        path: PathBuf,
        mime: &'static str,
        ext: &str,
        offset: u64,
        len: u64,
    ) -> String {
        self.publish_entry(Media { path, mime, slice: Some((offset, len)), growth: None }, ext)
    }

    /// [`publish`](MediaServer::publish) for a file that is still being written: until
    /// `growth` says it is complete, a request for the whole file gets `200 OK` with no
    /// `Content-Length` and the bytes as they are written, then the connection closes. A
    /// request for any other range waits until the file is complete.
    pub fn publish_growing(
        &self,
        path: PathBuf,
        mime: &'static str,
        ext: &str,
        growth: Option<Arc<Growth>>,
    ) -> String {
        self.publish_entry(Media { path, mime, slice: None, growth }, ext)
    }

    fn publish_entry(&self, media: Media, ext: &str) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let token = format!("{:016x}{n:x}", random_u64());
        let key = format!("/m/{token}.{ext}");
        self.files.lock().unwrap_or_else(PoisonError::into_inner).insert(key.clone(), Arc::new(media));
        format!("http://{}{key}", self.addr)
    }

    /// Stops offering what `url` points to.
    pub fn withdraw(&self, url: &str) {
        if let Some(i) = url.find("/m/") {
            self.files.lock().unwrap_or_else(PoisonError::into_inner).remove(&url[i..]);
        }
    }
}

impl Drop for MediaServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake the blocking accept; if that fails the thread ends with the process.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 64 random bits from the standard library's per-process random hash keys and the clock.
pub(crate) fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    h.write_u128(t.as_nanos());
    h.finish()
}

fn accept_loop(listener: &TcpListener, files: &Catalogue, stop: &AtomicBool, limits: Limits) {
    let slots = Arc::new(Slots { limits, peers: Mutex::default() });
    for conn in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(conn) = conn else { continue };
        let Some(slot) = conn.peer_addr().ok().and_then(|p| slots.take(p.ip())) else {
            // Too many from this peer (or in all): closed at once, the others are unaffected.
            continue;
        };
        let files = Arc::clone(files);
        // If the thread cannot start, the closure and with it the slot are dropped.
        let _ = std::thread::Builder::new().name("dsdamp-media-conn".to_owned()).spawn(move || {
            // A device that goes away mid-transfer is normal; nothing to report.
            let _ = serve(conn, &files, limits.head_deadline);
            drop(slot);
        });
    }
}

/// How long the next read may wait: the idle timeout before a head starts, the time left of
/// the head's deadline once it has. `None` when the deadline has passed.
fn read_wait(head_started: Option<Instant>, deadline: Duration) -> Option<Duration> {
    match head_started {
        None => Some(IO_TIMEOUT),
        Some(t) => deadline.checked_sub(t.elapsed()).filter(|d| !d.is_zero()).map(|d| d.min(IO_TIMEOUT)),
    }
}

fn serve(conn: TcpStream, files: &Catalogue, head_deadline: Duration) -> std::io::Result<()> {
    conn.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut out = conn;
    let mut buf = Vec::new();
    for _ in 0..MAX_REQUESTS {
        // One deadline for the whole head, counted from its first byte.
        let mut head_started = (!buf.is_empty()).then(Instant::now);
        let req = loop {
            match parse_request(&buf) {
                Ok(Some((req, used))) => {
                    buf.drain(..used);
                    break req;
                }
                Ok(None) => {
                    let Some(wait) = read_wait(head_started, head_deadline) else { return Ok(()) };
                    out.set_read_timeout(Some(wait))?;
                    let chunk = reader.fill_buf()?;
                    if chunk.is_empty() {
                        return Ok(());
                    }
                    head_started.get_or_insert_with(Instant::now);
                    let n = chunk.len().min(MAX_HEAD);
                    buf.extend_from_slice(&chunk[..n]);
                    reader.consume(n);
                }
                Err(_) => {
                    respond_status(&mut out, "400 Bad Request", true)?;
                    return Ok(());
                }
            }
        };
        let media = files.lock().unwrap_or_else(PoisonError::into_inner).get(&req.path).cloned();
        match (req.method, media) {
            (Method::Other, _) => respond_status(&mut out, "405 Method Not Allowed", req.close)?,
            (_, None) => respond_status(&mut out, "404 Not Found", req.close)?,
            (method, Some(m)) => {
                if !send_media(&mut out, &m, &req, method == Method::Head)? {
                    break;
                }
            }
        }
        if req.close {
            break;
        }
    }
    out.shutdown(Shutdown::Both)
}

fn respond_status(out: &mut TcpStream, status: &str, close: bool) -> std::io::Result<()> {
    let conn = if close { "close" } else { "keep-alive" };
    write!(out, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: {conn}\r\n\r\n")
}

/// Answers a request for `m`; false if the connection must close afterwards.
fn send_media(out: &mut TcpStream, m: &Media, req: &Request, head_only: bool) -> std::io::Result<bool> {
    if let Some(g) = m.growth.as_deref() {
        if g.failed() {
            respond_status(out, "503 Service Unavailable", true)?;
            return Ok(false);
        }
        let whole = matches!(req.range, None | Some(ByteRange::From(0, None)));
        if whole && !g.complete() {
            send_growing(out, m, g, head_only)?;
            return Ok(false);
        }
        // A part of the file: wait for its final length.
        let waited = Instant::now();
        while !g.ended() && waited.elapsed() < GROWING_WAIT {
            std::thread::sleep(STEP);
        }
        if !g.complete() {
            respond_status(out, "503 Service Unavailable", true)?;
            return Ok(false);
        }
    }
    send_file(out, m, req, head_only)?;
    Ok(true)
}

/// Streams a file while it is written: no length, the connection closes at its end. A
/// failed writer cuts the stream short.
fn send_growing(out: &mut TcpStream, m: &Media, g: &Growth, head_only: bool) -> std::io::Result<()> {
    write!(
        out,
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        m.mime
    )?;
    if head_only {
        return out.flush();
    }
    let mut file = File::open(&m.path)?;
    let mut sent = 0u64;
    loop {
        // Read `ended` before `written`, so a complete file is sent to its final length.
        let ended = g.ended();
        if g.failed() {
            break;
        }
        let have = if ended { file.metadata()?.len() } else { g.written() };
        if have > sent {
            file.seek(SeekFrom::Start(sent))?;
            sent += std::io::copy(&mut (&mut file).take(have - sent), out)?;
        } else if ended {
            break;
        } else {
            out.flush()?;
            std::thread::sleep(STEP);
        }
    }
    out.flush()
}

fn send_file(out: &mut TcpStream, m: &Media, req: &Request, head_only: bool) -> std::io::Result<()> {
    let mut file = File::open(&m.path)?;
    let file_len = file.metadata()?.len();
    let (base, len) = match m.slice {
        Some((off, n)) => {
            let clamped = off.min(file_len);
            (clamped, n.min(file_len.saturating_sub(clamped)))
        }
        None => (0, file_len),
    };
    let conn = if req.close { "close" } else { "keep-alive" };
    let common = format!(
        "Content-Type: {}\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nConnection: {conn}\r\n",
        m.mime
    );
    let (status, first, last) = match req.range {
        None => ("200 OK", 0, len.saturating_sub(1)),
        Some(r) => match r.resolve(len) {
            Some((a, b)) => ("206 Partial Content", a, b),
            None => {
                return write!(
                    out,
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\n{common}\r\n"
                );
            }
        },
    };
    let body = if len == 0 { 0 } else { last - first + 1 };
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {body}\r\n{common}");
    if req.range.is_some() {
        head.push_str(&format!("Content-Range: bytes {first}-{last}/{len}\r\n"));
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())?;
    if !head_only && body > 0 {
        file.seek(SeekFrom::Start(base + first))?;
        std::io::copy(&mut file.take(body), out)?;
    }
    out.flush()
}

/// An HTTP response as the client reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// The status code.
    pub status: u16,
    /// The body (de-chunked).
    pub body: Vec<u8>,
}

/// Parses a whole response (the connection was closed, or the body is complete): status
/// line, headers, and a body by `Content-Length`, chunked encoding or to the end.
/// `Ok(None)` if more bytes are needed.
pub fn parse_response(buf: &[u8], eof: bool) -> Result<Option<Response>> {
    let Some(end) = head_end(&buf[..buf.len().min(MAX_HEAD)]) else {
        return if buf.len() >= MAX_HEAD || eof {
            Err(Error::Protocol("incomplete or oversized response head".to_owned()))
        } else {
            Ok(None)
        };
    };
    let head =
        std::str::from_utf8(&buf[..end - 4]).map_err(|_| Error::Protocol("non-UTF-8 head".to_owned()))?;
    let (first, headers) = split_head(head)?;
    let mut parts = first.splitn(3, ' ');
    let (Some(version), Some(code)) = (parts.next(), parts.next()) else {
        return Err(Error::Protocol("bad status line".to_owned()));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(Error::Protocol("not HTTP/1.x".to_owned()));
    }
    let status: u16 = code.parse().map_err(|_| Error::Protocol("bad status code".to_owned()))?;
    let rest = &buf[end..];
    let header = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        return dechunk(rest, eof).map(|b| b.map(|body| Response { status, body }));
    }
    if let Some(len) = header("content-length") {
        let len: usize = len.parse().map_err(|_| Error::Protocol("bad Content-Length".to_owned()))?;
        if len > MAX_BODY {
            return Err(Error::Protocol("response body too large".to_owned()));
        }
        return match rest.get(..len) {
            Some(body) => Ok(Some(Response { status, body: body.to_vec() })),
            None if eof => Err(Error::Protocol("response body cut short".to_owned())),
            None => Ok(None),
        };
    }
    if !eof {
        return Ok(None);
    }
    Ok(Some(Response { status, body: rest.to_vec() }))
}

fn dechunk(mut rest: &[u8], eof: bool) -> Result<Option<Vec<u8>>> {
    let short = || if eof { Err(Error::Protocol("chunked body cut short".to_owned())) } else { Ok(None) };
    let mut body = Vec::new();
    loop {
        let Some(nl) = rest.windows(2).position(|w| w == b"\r\n") else { return short() };
        let line =
            std::str::from_utf8(&rest[..nl]).map_err(|_| Error::Protocol("bad chunk size".to_owned()))?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size =
            usize::from_str_radix(size, 16).map_err(|_| Error::Protocol("bad chunk size".to_owned()))?;
        rest = &rest[nl + 2..];
        if size == 0 {
            return Ok(Some(body));
        }
        if body.len().saturating_add(size) > MAX_BODY {
            return Err(Error::Protocol("response body too large".to_owned()));
        }
        let Some(chunk) = rest.get(..size) else { return short() };
        body.extend_from_slice(chunk);
        let Some(after) = rest.get(size..size + 2) else { return short() };
        if after != b"\r\n" {
            return Err(Error::Protocol("chunk without CRLF".to_owned()));
        }
        rest = &rest[size + 2..];
    }
}

/// An `http://host:port/path` URL split up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpUrl {
    /// `host:port` as written (port 80 when missing).
    pub authority: String,
    /// The path, starting with `/`.
    pub path: String,
}

/// True if `s` holds a control character (CR, LF, NUL, anything below 0x20, DEL, C1) or a
/// space: such text must never reach a request line or a header.
fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || c == ' ')
}

/// Splits an `http://` URL; `None` for anything else, and for a URL with a control character
/// or a space in it (it would split or smuggle a request).
pub fn parse_url(url: &str) -> Option<HttpUrl> {
    if has_control(url) {
        return None;
    }
    let rest = url.strip_prefix("http://")?;
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if auth.is_empty() || auth.contains('@') {
        return None;
    }
    let authority = if auth.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        auth.to_owned()
    } else {
        format!("{auth}:80")
    };
    Some(HttpUrl { authority, path: path.to_owned() })
}

/// True for an address on the local network: private (10/8, 172.16/12, 192.168/16), link-local
/// or unique-local IPv6. Loopback, unspecified, multicast and public addresses are not.
pub fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_private() || a.is_link_local(),
        IpAddr::V6(a) => {
            let first = a.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// The IP address a `host:port` authority names; `None` for a host name.
pub fn authority_ip(authority: &str) -> Option<IpAddr> {
    authority.parse::<SocketAddr>().ok().map(|a| a.ip())
}

/// Like [`parse_url`], but only for a URL whose host is an IP address on the local network:
/// what a device may point the player at.
pub fn lan_url(url: &str) -> Option<HttpUrl> {
    let u = parse_url(url)?;
    authority_ip(&u.authority).is_some_and(is_lan_ip).then_some(u)
}

/// Sends one request (`Connection: close`) and reads the whole response, all within
/// `timeout` (a slow trickle does not extend it). The method, path, authority and headers
/// must hold no control character or space, so nothing can be added to the request.
pub fn request(
    authority: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
) -> Result<Response> {
    let deadline = Instant::now() + timeout;
    let clean = has_control(method)
        || has_control(path)
        || has_control(authority)
        || headers.iter().any(|(k, v)| has_control(k) || v.chars().any(char::is_control));
    if clean {
        return Err(Error::Protocol("control character in a request".to_owned()));
    }
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| Error::OutputUnavailable("the device took too long to answer".to_owned()))
    };
    let addr = authority
        .to_socket_addrs()
        .map_err(unreachable_io)?
        .next()
        .ok_or_else(|| Error::OutputUnavailable(format!("no address for {authority}")))?;
    let mut conn = TcpStream::connect_timeout(&addr, left()?).map_err(unreachable_io)?;
    conn.set_write_timeout(Some(left()?))?;
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    conn.write_all(head.as_bytes()).map_err(unreachable_io)?;
    conn.write_all(body).map_err(unreachable_io)?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        conn.set_read_timeout(Some(left()?))?;
        let n = conn.read(&mut chunk).map_err(|e| match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                Error::OutputUnavailable("the device took too long to answer".to_owned())
            }
            _ => unreachable_io(e),
        })?;
        buf.extend_from_slice(&chunk[..n]);
        if let Some(r) = parse_response(&buf, n == 0)? {
            return Ok(r);
        }
        if buf.len() > MAX_HEAD + MAX_BODY + 64 * 1024 {
            return Err(Error::Protocol("response too large".to_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-"), Some(ByteRange::From(0, None)));
        assert_eq!(parse_range("bytes=10-19"), Some(ByteRange::From(10, Some(19))));
        assert_eq!(parse_range("bytes=-5"), Some(ByteRange::Suffix(5)));
        assert_eq!(parse_range("bytes=5-1"), None);
        assert_eq!(parse_range("bytes=0-1,4-5"), None);
        assert_eq!(parse_range("items=0-1"), None);
        assert_eq!(ByteRange::From(10, Some(99)).resolve(50), Some((10, 49)));
        assert_eq!(ByteRange::From(50, None).resolve(50), None);
        assert_eq!(ByteRange::Suffix(80).resolve(50), Some((0, 49)));
        assert_eq!(ByteRange::Suffix(0).resolve(50), None);
    }

    #[test]
    fn request_heads() {
        let r = b"GET /m/x.flac HTTP/1.1\r\nHost: a\r\nRange: bytes=4-\r\n\r\nextra";
        let (req, used) = parse_request(r).unwrap().unwrap();
        assert_eq!(used, r.len() - 5);
        assert_eq!(req.method, Method::Get);
        assert_eq!(req.path, "/m/x.flac");
        assert_eq!(req.range, Some(ByteRange::From(4, None)));
        assert!(!req.close);
        assert!(parse_request(b"GET / HTTP/1.1\r\nHost").unwrap().is_none());
        assert!(parse_request(b"GET  HTTP/1.1 x\r\n\r\n").is_err());
        assert!(parse_request(&vec![b'a'; MAX_HEAD + 1]).is_err());
        let (req, _) = parse_request(b"HEAD /a HTTP/1.0\r\n\r\n").unwrap().unwrap();
        assert!(req.close && req.method == Method::Head);
    }

    #[test]
    fn responses() {
        let r =
            parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcdef", false).unwrap().unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"abc"[..]));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc", false).unwrap().is_none());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc", true).is_err());
        let r = parse_response(
            b"HTTP/1.1 500 X\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n",
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!((r.status, r.body.as_slice()), (500, &b"abcde"[..]));
        let r = parse_response(b"HTTP/1.0 204 No\r\n\r\nzz", true).unwrap().unwrap();
        assert_eq!(r.body, b"zz");
        assert!(
            parse_response(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffff\r\n",
                true
            )
            .is_err()
        );
    }

    #[test]
    fn urls() {
        let u = parse_url("http://192.168.1.5:1400/xml/device_description.xml").unwrap();
        assert_eq!(
            (u.authority.as_str(), u.path.as_str()),
            ("192.168.1.5:1400", "/xml/device_description.xml")
        );
        assert_eq!(parse_url("http://host").unwrap().authority, "host:80");
        assert!(parse_url("https://host/").is_none());
        assert!(parse_url("http://user@host/").is_none());
        // Anything that could end the request line or add a header is refused.
        for bad in [
            "http://10.0.0.2:1400/a\r\nX: y",
            "http://10.0.0.2:1400/a\nGET /b",
            "http://10.0.0.2:1400/a b",
            "http://10.0.0.2:1400/a\0",
            "http://10.0.0.2:1400/a\x1b[2J",
            "http://10.0.0.2:1400/a\u{85}",
            "http://10.0.0.2 :1400/",
            "http://10.0.0.2:1400/a\x7f",
        ] {
            assert!(parse_url(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn only_lan_addresses_are_trusted() {
        for good in [
            "http://10.1.2.3:1400/d.xml",
            "http://172.16.0.9:1400/d.xml",
            "http://192.168.1.5/d.xml",
            "http://169.254.3.4:80/",
            "http://[fd00::1]:1400/",
            "http://[fe80::1]:1400/",
        ] {
            assert!(lan_url(good).is_some(), "{good}");
        }
        for bad in [
            "http://127.0.0.1:1400/",
            "http://[::1]:1400/",
            "http://0.0.0.0:1400/",
            "http://8.8.8.8:1400/",
            "http://172.32.0.1:1400/",
            "http://224.0.0.251:1400/",
            "http://[2001:db8::1]:1400/",
            "http://speaker.example:1400/",
            "http://192.168.1.5:1400/a b",
        ] {
            assert!(lan_url(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn requests_refuse_control_characters() {
        let t = Duration::from_secs(1);
        // Refused before any connection is made, so the address is never tried.
        let a = "10.255.255.1:9";
        for (m, p) in [("GET", "/a\r\nX: y"), ("GET", "/a b"), ("GE\nT", "/"), ("GET", "/\0")] {
            assert!(matches!(request(a, m, p, &[], b"", t), Err(Error::Protocol(_))), "{m:?} {p:?}");
        }
        let hdr = [("X-A", "b\r\nX-B: c")];
        assert!(matches!(request(a, "GET", "/", &hdr, b"", t), Err(Error::Protocol(_))));
        assert!(matches!(request("10.0.0.1:80\r\nX: y", "GET", "/", &[], b"", t), Err(Error::Protocol(_))));
    }

    #[test]
    fn a_request_has_one_deadline() {
        // A server that sends a byte every 100 ms never finishes its head.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            while c.write_all(b"H").is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let t = Instant::now();
        let r = request(&addr.to_string(), "GET", "/", &[], b"", Duration::from_millis(500));
        assert!(matches!(r, Err(Error::OutputUnavailable(_))), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
    }

    fn test_server(limits: Limits) -> (MediaServer, String) {
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-limits-{}", random_u64()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        std::fs::write(&path, b"0123456789").unwrap();
        let server = MediaServer::bind_with(IpAddr::from([127, 0, 0, 1]), limits).unwrap();
        let url = server.publish(path, "audio/flac", "flac");
        (server, url)
    }

    /// True if the server has closed `c` (end of stream or a reset) within `within`.
    fn closed_within(c: &mut TcpStream, within: Duration) -> bool {
        if let Err(e) = c.set_read_timeout(Some(within)) {
            // macOS refuses socket options with EINVAL once the connection is closed.
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{e}");
            return true;
        }
        let mut b = [0u8; 16];
        match c.read(&mut b) {
            Ok(n) => n == 0,
            Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
        }
    }

    #[test]
    fn a_slow_head_is_dropped_at_the_deadline() {
        let limits = Limits { head_deadline: Duration::from_millis(400), ..Limits::default() };
        let (server, _) = test_server(limits);
        let mut c = TcpStream::connect(server.addr()).unwrap();
        let t = Instant::now();
        // One byte every 100 ms keeps every single read well inside the 30 s idle timeout.
        while t.elapsed() < Duration::from_secs(5) {
            if c.write_all(b"G").is_err() || closed_within(&mut c, Duration::from_millis(100)) {
                break;
            }
        }
        let took = t.elapsed();
        assert!(
            took >= Duration::from_millis(300) && took < Duration::from_secs(2),
            "dropped after {took:?}"
        );
    }

    #[test]
    fn a_fifth_connection_from_one_peer_is_refused() {
        let (server, url) = test_server(Limits::default());
        let u = parse_url(&url).unwrap();
        let mut held: Vec<TcpStream> = (0..MAX_PER_PEER)
            .map(|_| {
                let mut c = TcpStream::connect(server.addr()).unwrap();
                c.write_all(b"G").unwrap();
                c
            })
            .collect();
        std::thread::sleep(Duration::from_millis(200));
        let mut fifth = TcpStream::connect(server.addr()).unwrap();
        assert!(closed_within(&mut fifth, Duration::from_secs(2)), "the fifth connection was kept");
        // Those held are still open, and a slot freed is served again.
        assert!(!closed_within(&mut held[0], Duration::from_millis(100)));
        held.pop();
        let t = Instant::now();
        let served = loop {
            match request(&u.authority, "GET", &u.path, &[], b"", Duration::from_secs(2)) {
                Ok(r) => break r,
                Err(_) if t.elapsed() < Duration::from_secs(5) => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                Err(e) => panic!("not served after a slot was freed: {e}"),
            }
        };
        assert_eq!(served.status, 200);
    }

    #[test]
    fn the_cap_is_per_peer() {
        let slots = Arc::new(Slots {
            limits: Limits { per_peer: 2, total: 5, ..Limits::default() },
            peers: Mutex::default(),
        });
        let (a, b) = (IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2]));
        let held: Vec<_> = (0..2).map(|_| slots.take(a).unwrap()).collect();
        assert!(slots.take(a).is_none());
        // Another peer is still served, until the total is reached.
        let others: Vec<_> = (0..2).map(|_| slots.take(b).unwrap()).collect();
        assert!(slots.take(b).is_none());
        let fifth = slots.take(IpAddr::from([10, 0, 0, 3]));
        assert!(fifth.is_some());
        assert!(slots.take(IpAddr::from([10, 0, 0, 4])).is_none(), "the total cap");
        drop(held);
        assert!(slots.take(a).is_some());
        drop(others);
    }

    #[test]
    fn serves_whole_files_ranges_and_404() {
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-http-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        std::fs::write(&path, b"0123456789").unwrap();
        let server = MediaServer::bind(IpAddr::from([127, 0, 0, 1])).unwrap();
        let url = server.publish(path, "audio/flac", "flac");
        let u = parse_url(&url).unwrap();
        let t = Duration::from_secs(5);
        let r = request(&u.authority, "GET", &u.path, &[], b"", t).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"0123456789"[..]));
        let r = request(&u.authority, "GET", &u.path, &[("Range", "bytes=3-5")], b"", t).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (206, &b"345"[..]));
        let r = request(&u.authority, "GET", &u.path, &[("Range", "bytes=20-")], b"", t).unwrap();
        assert_eq!(r.status, 416);
        let r = request(&u.authority, "GET", "/m/nothing.flac", &[], b"", t).unwrap();
        assert_eq!(r.status, 404);
        server.withdraw(&url);
        let r = request(&u.authority, "GET", &u.path, &[], b"", t).unwrap();
        assert_eq!(r.status, 404);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn serves_a_file_slice_with_relative_ranges() {
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-slice-{}", random_u64()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wav");
        std::fs::write(&path, b"HDR!0123456789END").unwrap();
        let server = MediaServer::bind(IpAddr::from([127, 0, 0, 1])).unwrap();
        let url = server.publish_slice(path, "audio/L16", "pcm", 4, 10);
        let u = parse_url(&url).unwrap();
        let t = Duration::from_secs(5);
        let r = request(&u.authority, "GET", &u.path, &[], b"", t).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"0123456789"[..]));
        let r = request(&u.authority, "GET", &u.path, &[("Range", "bytes=2-5")], b"", t).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (206, &b"2345"[..]));
        let r = request(&u.authority, "GET", &u.path, &[("Range", "bytes=10-")], b"", t).unwrap();
        assert_eq!(r.status, 416);
        let _ = std::fs::remove_dir_all(dir);
    }
}
