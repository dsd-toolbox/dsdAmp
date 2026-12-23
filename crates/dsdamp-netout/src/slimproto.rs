//! SlimProto output: accepts connections from squeezelite-compatible players over TCP
//! (default port 3483), optionally answers UDP discovery probes on the same port, serves
//! FLAC and standard integer WAV files bit-perfect from [`crate::http::MediaServer`], and
//! drives playback with `strm` and `audg`.
//!
//! Ownership is split so one listener can serve multiple players:
//! - [`SlimprotoServer`] owns the TCP listener, optional UDP discovery responder, and the
//!   registry of connected players.
//! - [`SlimprotoRenderer`] holds a handle to a server and targets one connected player.
//!
//! Everything a player sends is untrusted: incoming frame lengths are capped before
//! allocation, connections are capped globally and per peer, UDP replies are rate-limited,
//! active MACs cannot be hijacked from a different IP address, and display strings are
//! stripped of control characters.

pub mod wire;

use crate::encode::{self, encode};
use crate::error::{Error, Result};
use crate::http::{self, MediaServer};
use crate::upnp::plain;
use crate::workdir::WorkDir;
use dsdamp_engine::renderer::{OutputInfo, Progress, Renderer};
use dsdamp_engine::source::{Container, Source, khz};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wire::{
    Packet, StrmStart, UNITY_GAIN, encode_aude, encode_audg, encode_discovery_reply, encode_setd_query,
    encode_strm_control, encode_strm_start, is_discovery_probe, parse_wav_data_slice, pcm_rate_code,
    pcm_size_code, take_packet, volume_to_gains,
};

/// Default SlimProto TCP and UDP discovery port.
pub const DEFAULT_PORT: u16 = wire::DEFAULT_PORT;
/// Maximum players connected at once.
const MAX_PLAYERS: usize = 16;
/// Maximum connections accepted from a single peer address at once.
const MAX_PER_PEER: usize = 4;
/// Maximum time allowed for a new connection to send its `HELO` greeting.
const HELO_DEADLINE: Duration = Duration::from_secs(10);
/// Interval between server-initiated `strm t` keepalive heartbeats.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);
/// Read poll interval inside each player connection thread.
const POLL_TICK: Duration = Duration::from_millis(50);
/// Largest UDP discovery datagram read.
const MAX_DISCOVERY_DGRAM: usize = 1024;
/// Minimum spacing between UDP discovery replies to the same IP address.
const DISCOVERY_PEER_COOLDOWN: Duration = Duration::from_secs(1);
/// Maximum UDP discovery replies sent per second globally.
const DISCOVERY_GLOBAL_PER_SEC: usize = 20;
/// Stream buffer threshold (KB) sent in `strm s`.
const STREAM_THRESHOLD_KB: u8 = 16;
/// Fallback sample rate limit when a player does not advertise `MaxSampleRate`.
const DEFAULT_MAX_RATE: u32 = 192_000;

/// A connected SlimProto player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlimprotoDevice {
    /// Lowercase colon-separated MAC address (`aa:bb:cc:dd:ee:ff`).
    pub mac: String,
    /// Player name (from `SETD` when available, otherwise model or MAC).
    pub name: String,
    /// Model string advertised in `HELO`.
    pub model: String,
    /// Peer socket address of the control connection.
    pub addr: SocketAddr,
    /// Maximum PCM sample rate advertised in `HELO`, if any.
    pub max_sample_rate: Option<u32>,
    /// Lowercase codec tokens advertised in `HELO`.
    pub codecs: Vec<String>,
}

impl SlimprotoDevice {
    /// True when the player advertises `codec` (or sent no codec list).
    pub fn supports(&self, codec: &str) -> bool {
        self.codecs.is_empty() || self.codecs.iter().any(|c| c.eq_ignore_ascii_case(codec))
    }
}

#[derive(Debug, Default)]
struct StreamState {
    active: bool,
    stream_connected: bool,
    seen_started: bool,
    decoder_done: bool,
    paused: bool,
    finished: bool,
    position: Duration,
    last_error: Option<String>,
}

struct PlayerHandle {
    info: Mutex<SlimprotoDevice>,
    tx: Sender<Vec<u8>>,
    local_ip: IpAddr,
    peer_ip: IpAddr,
    alive: AtomicBool,
    stream: Mutex<StreamState>,
}

impl PlayerHandle {
    fn device(&self) -> SlimprotoDevice {
        self.info.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn send_frame(&self, frame: Vec<u8>) -> Result<()> {
        self.tx.send(frame).map_err(|_| Error::OutputUnavailable("SlimProto player disconnected".to_owned()))
    }
}

struct Slots {
    total: AtomicUsize,
    peers: Mutex<HashMap<IpAddr, usize>>,
}

struct Slot {
    slots: Arc<Slots>,
    ip: IpAddr,
}

impl Slots {
    fn new() -> Arc<Slots> {
        Arc::new(Slots { total: AtomicUsize::new(0), peers: Mutex::default() })
    }

    fn take(self: &Arc<Slots>, ip: IpAddr) -> Option<Slot> {
        let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        let cur_total = self.total.load(Ordering::Relaxed);
        let mine = peers.get(&ip).copied().unwrap_or(0);
        if cur_total >= MAX_PLAYERS || mine >= MAX_PER_PEER {
            return None;
        }
        peers.insert(ip, mine + 1);
        self.total.fetch_add(1, Ordering::Relaxed);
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
        self.slots.total.fetch_sub(1, Ordering::Relaxed);
    }
}

struct DiscoveryLimiter {
    window_start: Instant,
    sent_in_window: usize,
    per_peer: HashMap<IpAddr, Instant>,
}

impl DiscoveryLimiter {
    fn new() -> DiscoveryLimiter {
        DiscoveryLimiter { window_start: Instant::now(), sent_in_window: 0, per_peer: HashMap::new() }
    }

    fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if now.duration_since(self.window_start) >= Duration::from_secs(1) {
            self.window_start = now;
            self.sent_in_window = 0;
            self.per_peer.retain(|_, t| now.duration_since(*t) < DISCOVERY_PEER_COOLDOWN);
        }
        if self.sent_in_window >= DISCOVERY_GLOBAL_PER_SEC {
            return false;
        }
        if self.per_peer.get(&ip).is_some_and(|t| now.duration_since(*t) < DISCOVERY_PEER_COOLDOWN) {
            return false;
        }
        if self.per_peer.len() >= 1024 {
            return false;
        }
        self.per_peer.insert(ip, now);
        self.sent_in_window += 1;
        true
    }
}

type Registry = Arc<Mutex<HashMap<String, Arc<PlayerHandle>>>>;

/// Owns the SlimProto TCP listener, optional UDP discovery responder, and player registry.
pub struct SlimprotoServer {
    addr: SocketAddr,
    discovery_addr: Option<SocketAddr>,
    players: Registry,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    discovery_thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for SlimprotoServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlimprotoServer")
            .field("addr", &self.addr)
            .field("discovery_addr", &self.discovery_addr)
            .finish_non_exhaustive()
    }
}

impl SlimprotoServer {
    /// Starts listening for SlimProto TCP connections on `addr` without UDP discovery.
    pub fn bind(addr: SocketAddr) -> Result<Arc<SlimprotoServer>> {
        Self::start(addr, None, "dsdamp")
    }

    /// Starts listening on `tcp_addr` and answering extended UDP discovery probes on `udp_addr`.
    pub fn bind_with_discovery(
        tcp_addr: SocketAddr,
        udp_addr: SocketAddr,
        server_name: &str,
    ) -> Result<Arc<SlimprotoServer>> {
        Self::start(tcp_addr, Some(udp_addr), server_name)
    }

    fn start(
        tcp_addr: SocketAddr,
        udp_addr: Option<SocketAddr>,
        server_name: &str,
    ) -> Result<Arc<SlimprotoServer>> {
        let listener = TcpListener::bind(tcp_addr)?;
        let addr = listener.local_addr()?;
        let players: Registry = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let slots = Slots::new();
        let accept_thread = {
            let (players, stop) = (Arc::clone(&players), Arc::clone(&stop));
            std::thread::Builder::new()
                .name("dsdamp-slimproto-accept".to_owned())
                .spawn(move || accept_loop(listener, players, stop, slots))?
        };
        let (discovery_addr, discovery_thread) = match udp_addr {
            Some(ua) => {
                let sock = UdpSocket::bind(ua)?;
                let d_addr = sock.local_addr()?;
                let reply = encode_discovery_reply(&plain(server_name), env!("CARGO_PKG_VERSION"));
                let stop = Arc::clone(&stop);
                let th = std::thread::Builder::new()
                    .name("dsdamp-slimproto-disc".to_owned())
                    .spawn(move || discovery_loop(sock, reply, stop))?;
                (Some(d_addr), Some(th))
            }
            None => (None, None),
        };
        Ok(Arc::new(SlimprotoServer {
            addr,
            discovery_addr,
            players,
            stop,
            accept_thread: Some(accept_thread),
            discovery_thread,
        }))
    }

    /// Bound TCP address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Bound UDP discovery address, when enabled.
    pub fn discovery_addr(&self) -> Option<SocketAddr> {
        self.discovery_addr
    }

    /// Connected players, sorted by name then MAC.
    pub fn players(&self) -> Vec<SlimprotoDevice> {
        let mut out: Vec<SlimprotoDevice> = self
            .players
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|h| h.alive.load(Ordering::Relaxed))
            .map(|h| h.device())
            .collect();
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.mac.cmp(&b.mac)));
        out
    }

    /// Waits up to `wait` for a player matching `query` (or any single player if `None`).
    pub fn wait_for_player(&self, query: Option<&str>, wait: Duration) -> Result<SlimprotoDevice> {
        let deadline = Instant::now() + wait;
        loop {
            let all = self.players();
            match find_among(&all, query) {
                Ok(dev) => return Ok(dev),
                Err(err) if Instant::now() >= deadline => return Err(err),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    fn handle(&self, mac: &str) -> Option<Arc<PlayerHandle>> {
        self.players
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(mac)
            .filter(|h| h.alive.load(Ordering::Relaxed))
            .cloned()
    }
}

impl Drop for SlimprotoServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake the blocking TCP accept call.
        let wake = match self.addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::from(([127, 0, 0, 1], self.addr.port())),
            IpAddr::V6(ip) if ip.is_unspecified() => SocketAddr::from((
                [0u16; 7]
                    .into_iter()
                    .chain([1])
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap_or([0, 0, 0, 0, 0, 0, 0, 1]),
                self.addr.port(),
            )),
            _ => self.addr,
        };
        let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(200));
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.discovery_thread.take() {
            let _ = t.join();
        }
    }
}

/// Matches a player by name or MAC (case-insensitive), or returns the only player when `None`.
pub fn find_among(all: &[SlimprotoDevice], query: Option<&str>) -> Result<SlimprotoDevice> {
    let list = || all.iter().map(|d| format!("{} ({})", d.name, d.mac)).collect::<Vec<_>>().join(", ");
    match query {
        Some(q) => all
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(q) || d.mac.eq_ignore_ascii_case(q))
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("{q:?} (connected: {})", list()))),
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(Error::NotFound("no SlimProto player connected".to_owned())),
        None => Err(Error::NotFound(format!("several players, name one with --device: {}", list()))),
    }
}

fn discovery_loop(sock: UdpSocket, reply: Vec<u8>, stop: Arc<AtomicBool>) {
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let mut limiter = DiscoveryLimiter::new();
    let mut buf = [0u8; MAX_DISCOVERY_DGRAM];
    while !stop.load(Ordering::Relaxed) {
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        if is_discovery_probe(&buf[..n]) && limiter.allow(from.ip(), Instant::now()) {
            let _ = sock.send_to(&reply, from);
        }
    }
}

fn accept_loop(listener: TcpListener, players: Registry, stop: Arc<AtomicBool>, slots: Arc<Slots>) {
    for conn in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(conn) = conn else { continue };
        let Ok(peer) = conn.peer_addr() else { continue };
        let Some(slot) = slots.take(peer.ip()) else { continue };
        let (players, stop) = (Arc::clone(&players), Arc::clone(&stop));
        let _ = std::thread::Builder::new().name("dsdamp-slimproto-conn".to_owned()).spawn(move || {
            serve_player(conn, peer, players, stop);
            drop(slot);
        });
    }
}

fn register_player(
    players: &Registry,
    helo: &wire::Helo,
    peer: SocketAddr,
    local_ip: IpAddr,
    tx: Sender<Vec<u8>>,
) -> Option<Arc<PlayerHandle>> {
    let mac = helo.mac_string();
    let model = helo.model().unwrap_or("squeezelite").to_owned();
    let name = if helo.cap("ModelName").is_some() { model.clone() } else { format!("{model} {mac}") };
    let codecs =
        helo.capabilities.iter().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_ascii_lowercase()).collect();
    let handle = Arc::new(PlayerHandle {
        info: Mutex::new(SlimprotoDevice {
            mac: mac.clone(),
            name,
            model,
            addr: peer,
            max_sample_rate: helo.max_sample_rate(),
            codecs,
        }),
        tx,
        local_ip,
        peer_ip: peer.ip(),
        alive: AtomicBool::new(true),
        stream: Mutex::new(StreamState::default()),
    });
    let mut map = players.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = map.get(&mac) {
        // Refuse MAC takeover from a different IP while the original session is alive.
        if existing.alive.load(Ordering::Relaxed) && existing.peer_ip != peer.ip() {
            return None;
        }
        existing.alive.store(false, Ordering::Relaxed);
    }
    map.insert(mac, Arc::clone(&handle));
    Some(handle)
}

fn read_helo(conn: &mut TcpStream, buf: &mut Vec<u8>, stop: &AtomicBool) -> Option<wire::Helo> {
    let deadline = Instant::now() + HELO_DEADLINE;
    let mut chunk = [0u8; 4096];
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        match take_packet(buf) {
            Ok(Some(Packet::Helo(h))) => return Some(h),
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(_) => return None,
        }
        match conn.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => {
                if buf.len().saturating_add(n) > wire::MAX_PACKET + 8 {
                    return None;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return None,
        }
    }
    None
}

fn handle_packet(packet: Packet, handle: &PlayerHandle, conn: &mut TcpStream) -> bool {
    match packet {
        Packet::Stat(stat) => {
            let code = stat.event_str().unwrap_or("");
            let mut st = handle.stream.lock().unwrap_or_else(PoisonError::into_inner);
            match code {
                "STMc" => st.stream_connected = true,
                "STMs" => {
                    st.stream_connected = true;
                    st.seen_started = true;
                    st.paused = false;
                }
                "STMp" => st.paused = true,
                "STMr" => st.paused = false,
                "STMd" if st.active => {
                    st.decoder_done = true;
                    st.stream_connected = true;
                }
                "STMu"
                    if st.active
                        && !st.paused
                        && (st.stream_connected || st.seen_started || st.decoder_done) =>
                {
                    st.finished = true;
                }
                "STMt" => {
                    if st.active && (st.stream_connected || st.seen_started) {
                        let elapsed = Duration::from_millis(stat.elapsed_ms());
                        if elapsed >= st.position || !st.seen_started {
                            st.position = elapsed;
                        }
                    }
                    drop(st);
                    let reply = encode_strm_control(b't', stat.jiffies);
                    return conn.write_all(&reply).and_then(|()| conn.flush()).is_ok();
                }
                "STMn" if st.active => {
                    st.last_error =
                        Some(format!("player could not decode stream (code {})", stat.error_code));
                }
                _ => {}
            }
            true
        }
        Packet::Setd(setd) => {
            if let Some(name) = setd.name() {
                handle.info.lock().unwrap_or_else(PoisonError::into_inner).name = name;
            }
            true
        }
        Packet::Bye(_) => false,
        Packet::Helo(_) | Packet::Dsco(_) | Packet::Resp(_) | Packet::Other { .. } => true,
    }
}

fn serve_player(mut conn: TcpStream, peer: SocketAddr, players: Registry, stop: Arc<AtomicBool>) {
    let _ = conn.set_nodelay(true);
    let _ = conn.set_read_timeout(Some(POLL_TICK));
    let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));
    let Ok(local_addr) = conn.local_addr() else { return };
    let mut buf = Vec::new();
    let Some(helo) = read_helo(&mut conn, &mut buf, &stop) else { return };
    let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::channel();
    let Some(handle) = register_player(&players, &helo, peer, local_addr.ip(), tx) else { return };
    let init_ok = conn
        .write_all(&encode_aude(true, true))
        .and_then(|()| conn.write_all(&encode_audg(UNITY_GAIN, UNITY_GAIN, true)))
        .and_then(|()| conn.write_all(&encode_setd_query(0)))
        .and_then(|()| conn.flush())
        .is_ok();
    if init_ok {
        run_player_loop(&mut conn, &mut buf, &rx, &handle, &stop);
    }
    handle.alive.store(false, Ordering::Relaxed);
    let _ = conn.shutdown(Shutdown::Both);
    let mac = handle.device().mac;
    let mut map = players.lock().unwrap_or_else(PoisonError::into_inner);
    if map.get(&mac).is_some_and(|cur| Arc::ptr_eq(cur, &handle)) {
        map.remove(&mac);
    }
}

fn run_player_loop(
    conn: &mut TcpStream,
    buf: &mut Vec<u8>,
    rx: &Receiver<Vec<u8>>,
    handle: &PlayerHandle,
    stop: &AtomicBool,
) {
    let mut last_hb = Instant::now();
    let mut chunk = [0u8; 4096];
    let epoch = Instant::now();
    while !stop.load(Ordering::Relaxed) && handle.alive.load(Ordering::Relaxed) {
        while let Ok(frame) = rx.try_recv() {
            if conn.write_all(&frame).and_then(|()| conn.flush()).is_err() {
                return;
            }
        }
        if last_hb.elapsed() >= HEARTBEAT_EVERY {
            let ts = epoch.elapsed().as_millis() as u32;
            if conn.write_all(&encode_strm_control(b't', ts)).and_then(|()| conn.flush()).is_err() {
                return;
            }
            last_hb = Instant::now();
        }
        loop {
            match take_packet(buf) {
                Ok(Some(pkt)) => {
                    if !handle_packet(pkt, handle, conn) {
                        return;
                    }
                }
                Ok(None) => break,
                Err(_) => return,
            }
        }
        match conn.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                if buf.len().saturating_add(n) > wire::MAX_PACKET + 8 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    }
}

struct CurrentTrack {
    url: String,
    temp_file: Option<PathBuf>,
    handle: Arc<PlayerHandle>,
}

struct PreparedStream {
    url: String,
    temp_file: Option<PathBuf>,
    format: u8,
    pcm_sample_size: u8,
    pcm_sample_rate: u8,
    pcm_channels: u8,
    pcm_endianness: u8,
    output_format: String,
    rate: u32,
    resampled_from: Option<u32>,
}

/// Plays through one connected SlimProto player.
pub struct SlimprotoRenderer {
    server: Arc<SlimprotoServer>,
    mac: String,
    display_name: String,
    media: Option<(IpAddr, MediaServer)>,
    dir: Option<WorkDir>,
    current: Option<CurrentTrack>,
    tracks: u64,
    volume_db: f32,
    balance: f32,
    muted: bool,
}

impl std::fmt::Debug for SlimprotoRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlimprotoRenderer")
            .field("mac", &self.mac)
            .field("display_name", &self.display_name)
            .finish_non_exhaustive()
    }
}

impl SlimprotoRenderer {
    /// Creates a renderer targeting `device` connected to `server`.
    pub fn new(server: Arc<SlimprotoServer>, device: &SlimprotoDevice) -> SlimprotoRenderer {
        SlimprotoRenderer {
            server,
            mac: device.mac.clone(),
            display_name: device.name.clone(),
            media: None,
            dir: None,
            current: None,
            tracks: 0,
            volume_db: 0.0,
            balance: 0.0,
            muted: false,
        }
    }

    fn media_for(&mut self, bind_ip: IpAddr) -> Result<&MediaServer> {
        let needs_bind = self.media.as_ref().is_none_or(|(ip, _)| *ip != bind_ip);
        if needs_bind {
            self.media = Some((bind_ip, MediaServer::bind(bind_ip)?));
        }
        self.media
            .as_ref()
            .map(|(_, s)| s)
            .ok_or_else(|| Error::Protocol("media server unavailable".to_owned()))
    }

    fn prepare_stream(
        &mut self,
        source: &mut dyn Source,
        device: &SlimprotoDevice,
        bind_ip: IpAddr,
    ) -> Result<PreparedStream> {
        let info = source.info().clone();
        let max_rate = device.max_sample_rate.unwrap_or(DEFAULT_MAX_RATE);
        // The rest of a track (after an output change) is not the file: encode it.
        let whole = source.whole_file();
        let direct_flac = whole
            && !info.converted
            && info.container == Container::Flac
            && info.rate <= max_rate
            && device.supports("flc");
        if direct_flac {
            let media = self.media_for(bind_ip)?;
            let url = media.publish(info.path.clone(), "audio/flac", "flac");
            let depth = info.bit_depth.map_or_else(String::new, |d| format!("{d}-bit "));
            return Ok(PreparedStream {
                url,
                temp_file: None,
                format: b'f',
                pcm_sample_size: b'?',
                pcm_sample_rate: b'?',
                pcm_channels: b'?',
                pcm_endianness: b'?',
                output_format: format!("FLAC {depth}{}, {} ch", khz(info.rate), info.channels),
                rate: info.rate,
                resampled_from: None,
            });
        }
        if whole
            && !info.converted
            && info.container == Container::Wav
            && info.rate <= max_rate
            && device.supports("pcm")
        {
            if let Some(prep) = self.try_direct_wav(&info.path, bind_ip)? {
                return Ok(prep);
            }
        }
        self.encode_flac_fallback(source, max_rate, bind_ip)
    }

    fn try_direct_wav(&mut self, path: &std::path::Path, bind_ip: IpAddr) -> Result<Option<PreparedStream>> {
        let Ok(mut file) = File::open(path) else { return Ok(None) };
        let Some(slice) = parse_wav_data_slice(&mut file) else { return Ok(None) };
        if slice.audio_format != 1 || !(slice.channels == 1 || slice.channels == 2) {
            return Ok(None);
        }
        let (Some(rc), Some(sc)) = (pcm_rate_code(slice.sample_rate), pcm_size_code(slice.bits_per_sample))
        else {
            return Ok(None);
        };
        let media = self.media_for(bind_ip)?;
        let url =
            media.publish_slice(path.to_path_buf(), "audio/L16", "pcm", slice.data_offset, slice.data_len);
        Ok(Some(PreparedStream {
            url,
            temp_file: None,
            format: b'p',
            pcm_sample_size: sc,
            pcm_sample_rate: rc,
            pcm_channels: if slice.channels == 1 { b'1' } else { b'2' },
            pcm_endianness: b'1',
            output_format: format!(
                "PCM {}-bit {}, {} ch",
                slice.bits_per_sample,
                khz(slice.sample_rate),
                slice.channels
            ),
            rate: slice.sample_rate,
            resampled_from: None,
        }))
    }

    fn encode_flac_fallback(
        &mut self,
        source: &mut dyn Source,
        max_rate: u32,
        bind_ip: IpAddr,
    ) -> Result<PreparedStream> {
        if self.dir.is_none() {
            self.dir = Some(WorkDir::create("slimproto")?);
        }
        let dir = self.dir.as_ref().ok_or_else(|| Error::Protocol("work directory".to_owned()))?;
        self.tracks += 1;
        let (created, temp_path) = dir.create_file(&format!("track-{}.flac", self.tracks))?;
        let orig_rate = source.info().rate;
        let enc = match encode(source, max_rate, BufWriter::new(created), &AtomicBool::new(false)) {
            Ok((enc, _)) => enc,
            Err(e) => {
                let _ = std::fs::remove_file(&temp_path);
                return Err(e);
            }
        };
        let url = self.media_for(bind_ip)?.publish(temp_path.clone(), "audio/flac", "flac");
        let target = encode::target_rate(orig_rate, max_rate);
        Ok(PreparedStream {
            url,
            temp_file: Some(temp_path),
            format: b'f',
            pcm_sample_size: b'?',
            pcm_sample_rate: b'?',
            pcm_channels: b'?',
            pcm_endianness: b'?',
            output_format: format!("FLAC 24-bit {}, {} ch", khz(enc.rate), enc.channels),
            rate: enc.rate,
            resampled_from: (target != orig_rate).then_some(orig_rate),
        })
    }

    fn send_current_gain(&self, handle: &PlayerHandle) {
        let (l, r) = volume_to_gains(self.volume_db, self.balance, self.muted);
        let _ = handle.send_frame(encode_audg(l, r, true));
    }

    fn release(&mut self) {
        if let Some(cur) = self.current.take() {
            if let Some((_, media)) = &self.media {
                media.withdraw(&cur.url);
            }
            if let Some(tmp) = cur.temp_file {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }

    fn begin(&mut self, mut source: Box<dyn Source>) -> Result<OutputInfo> {
        let handle = self.server.handle(&self.mac).ok_or_else(|| {
            Error::OutputUnavailable(format!("SlimProto player {} is not connected", self.mac))
        })?;
        let device = handle.device();
        self.display_name = device.name.clone();
        let prep = self.prepare_stream(source.as_mut(), &device, handle.local_ip)?;
        let parsed = http::parse_url(&prep.url)
            .ok_or_else(|| Error::Protocol("invalid published media URL".to_owned()))?;
        let media_addr = self.media_for(handle.local_ip)?.addr();
        let server_ip = match media_addr.ip() {
            IpAddr::V4(v4) => u32::from_be_bytes(v4.octets()),
            IpAddr::V6(_) => 0,
        };
        let req = format!("GET {} HTTP/1.0\r\n\r\n", parsed.path);
        let strm = encode_strm_start(&StrmStart {
            autostart: b'1',
            format: prep.format,
            pcm_sample_size: prep.pcm_sample_size,
            pcm_sample_rate: prep.pcm_sample_rate,
            pcm_channels: prep.pcm_channels,
            pcm_endianness: prep.pcm_endianness,
            threshold: STREAM_THRESHOLD_KB,
            server_port: media_addr.port(),
            server_ip,
            request: &req,
        })?;
        {
            let mut st = handle.stream.lock().unwrap_or_else(PoisonError::into_inner);
            *st = StreamState { active: true, ..StreamState::default() };
        }
        self.current =
            Some(CurrentTrack { url: prep.url, temp_file: prep.temp_file, handle: Arc::clone(&handle) });
        self.send_current_gain(&handle);
        handle.send_frame(strm)?;
        let mut out = OutputInfo::new(format!("Slimproto {}", device.name), prep.output_format);
        out.rate = Some(prep.rate);
        out.resampled_from = prep.resampled_from;
        Ok(out)
    }
}

impl Drop for SlimprotoRenderer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Renderer for SlimprotoRenderer {
    fn name(&self) -> String {
        format!("Slimproto {}", self.display_name)
    }

    fn engine_gain(&self) -> bool {
        false
    }

    fn set_gain(&mut self, gain: dsdamp_sink::pcm::Gain, _snap: bool) {
        self.volume_db = gain.volume_db;
        self.balance = gain.balance;
        self.muted = gain.muted;
        if let Some(cur) = &self.current {
            self.send_current_gain(&cur.handle);
        } else if let Some(handle) = self.server.handle(&self.mac) {
            self.send_current_gain(&handle);
        }
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        self.stop();
        self.begin(source).map_err(|e| {
            self.release();
            e.into()
        })
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        let Some(cur) = &self.current else { return Ok(()) };
        let cmd = if paused { b'p' } else { b'u' };
        cur.handle.send_frame(encode_strm_control(cmd, 0))?;
        cur.handle.stream.lock().unwrap_or_else(PoisonError::into_inner).paused = paused;
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(cur) = &self.current {
            let mut st = cur.handle.stream.lock().unwrap_or_else(PoisonError::into_inner);
            st.active = false;
            drop(st);
            let _ = cur.handle.send_frame(encode_strm_control(b'q', 0));
        }
        self.release();
    }

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        let Some(cur) = &self.current else { return Ok(Progress::default()) };
        if !cur.handle.alive.load(Ordering::Relaxed) {
            return Err(Error::OutputUnavailable("SlimProto player disconnected".to_owned()).into());
        }
        let st = cur.handle.stream.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(err) = &st.last_error {
            return Err(Error::Protocol(err.clone()).into());
        }
        let progress = Progress::new(st.position, st.finished);
        drop(st);
        if progress.finished {
            self.release();
        }
        Ok(progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_limiter_caps_per_peer_and_globally() {
        let mut lim = DiscoveryLimiter::new();
        let now = Instant::now();
        let a: IpAddr = [10, 0, 0, 1].into();
        assert!(lim.allow(a, now));
        assert!(!lim.allow(a, now + Duration::from_millis(200)));
        assert!(lim.allow(a, now + Duration::from_secs(2)));
        let base = now + Duration::from_secs(5);
        for i in 0..DISCOVERY_GLOBAL_PER_SEC {
            let ip: IpAddr = [10, 0, 1, i as u8].into();
            assert!(lim.allow(ip, base));
        }
        assert!(!lim.allow([10, 0, 2, 1].into(), base));
    }

    #[test]
    fn find_among_matches_name_mac_or_single() {
        let d1 = SlimprotoDevice {
            mac: "aa:bb:cc:dd:ee:01".to_owned(),
            name: "Kitchen".to_owned(),
            model: "squeezelite".to_owned(),
            addr: SocketAddr::from(([127, 0, 0, 1], 1234)),
            max_sample_rate: Some(192_000),
            codecs: vec!["flc".to_owned(), "pcm".to_owned()],
        };
        let d2 =
            SlimprotoDevice { mac: "aa:bb:cc:dd:ee:02".to_owned(), name: "Study".to_owned(), ..d1.clone() };
        assert_eq!(find_among(std::slice::from_ref(&d1), None).unwrap().name, "Kitchen");
        assert_eq!(find_among(&[d1.clone(), d2.clone()], Some("study")).unwrap().mac, d2.mac);
        assert_eq!(find_among(&[d1.clone(), d2.clone()], Some("AA:BB:CC:DD:EE:01")).unwrap().name, "Kitchen");
        assert!(find_among(&[d1, d2], None).is_err());
        assert!(find_among(&[], None).is_err());
    }

    #[test]
    fn rejects_mac_takeover_from_different_ip() {
        let registry: Registry = Arc::default();
        let (tx1, _rx1) = mpsc::channel();
        let (tx2, _rx2) = mpsc::channel();
        let (tx3, _rx3) = mpsc::channel();
        let helo = wire::Helo {
            device_id: 12,
            revision: 0,
            mac: [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x09],
            uuid: [0; 16],
            wlan_channellist: 0,
            bytes_received: 0,
            lang: "EN".to_owned(),
            capabilities: vec![],
        };
        let ip1: IpAddr = [10, 0, 0, 10].into();
        let ip2: IpAddr = [10, 0, 0, 99].into();
        let first = register_player(&registry, &helo, SocketAddr::new(ip1, 1111), ip1, tx1).unwrap();
        assert!(register_player(&registry, &helo, SocketAddr::new(ip2, 2222), ip2, tx2).is_none());
        assert!(first.alive.load(Ordering::Relaxed));
        // Same IP reconnecting is allowed and supersedes the previous session.
        let second = register_player(&registry, &helo, SocketAddr::new(ip1, 3333), ip1, tx3).unwrap();
        assert!(!first.alive.load(Ordering::Relaxed));
        assert!(second.alive.load(Ordering::Relaxed));
    }
}
