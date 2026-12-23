//! AirPlay 1 (RAOP) receivers: found with mDNS (`_raop._tcp`), controlled over RTSP/1.0
//! (TCP), and fed 16-bit/44.1 kHz stereo ALAC frames over RTP/UDP.
//!
//! Legacy and open-source RAOP receivers accept either unencrypted streams (`et=0`) or
//! RSA-OAEP-SHA1 wrapped AES-128-CBC session keys (`et=1`). When a receiver advertises
//! `et=1`, audio frames are encrypted per packet with AES-128-CBC over whole 16-byte blocks
//! (any trailing bytes stay unencrypted, per the RAOP protocol). Receivers that require
//! password authentication or AirPlay 2 / FairPlay pairing are rejected with an error.
//!
//! Audio is always converted to 16-bit/44.1 kHz stereo PCM and wrapped in valid verbatim
//! (uncompressed) ALAC frames (352 frames per packet, 1,412 bytes, fitting inside a single
//! 1,500-byte Ethernet MTU). DSD and hi-res PCM are resampled with the engine's resampler;
//! this path is never bit-perfect.
//!
//! Everything a device sends is untrusted input: RTSP heads are capped at [`MAX_HEAD`] bytes,
//! bodies at [`MAX_BODY`], resend counts are bounded, parsing never panics, and every parser
//! here has a fuzz target (`fuzz/`).

use crate::error::{Error, Result, unreachable_io};
use crate::http::{self, random_u64};
use crate::sonos::local_ip_for;
use crate::upnp::plain;
use aes::Aes128;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use cbc::Encryptor;
use cbc::cipher::{BlockEncryptMut, KeyIvInit};
use dsdamp_engine::player::VOLUME_MIN_DB;
use dsdamp_engine::renderer::{OutputInfo, Progress, Renderer};
use dsdamp_engine::resample::Resampler32;
use dsdamp_engine::source::{Source, khz};
use dsdamp_sink::pcm::Gain;
use rsa::rand_core::{OsRng, RngCore as _};
use rsa::{BigUint, Oaep, RsaPublicKey};
use sha1::Sha1;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// AirPlay 1 (RAOP) audio sample rate.
pub const SAMPLE_RATE: u32 = 44_100;
/// AirPlay 1 (RAOP) channel count.
pub const CHANNELS: u16 = 2;
/// Frames per ALAC/RTP packet (standard AirPlay 1 frame length).
pub const FRAMES_PER_PACKET: usize = 352;
/// Largest RTSP response head accepted.
pub const MAX_HEAD: usize = http::MAX_HEAD;
/// Largest RTSP response body accepted.
pub const MAX_BODY: usize = http::MAX_BODY;

const SERVICE: &str = "_raop._tcp.local.";
const DEFAULT_LATENCY_FRAMES: u32 = 88_200;
const MAX_LATENCY_FRAMES: u32 = 441_000;
const RESEND_RING: usize = 512;
const MAX_RESEND_COUNT: u16 = 64;
const SYNC_EVERY_PACKETS: u64 = 125;
const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
const TIMEOUT: Duration = Duration::from_secs(10);
const RAOP_MIN_DB: f32 = -30.0;
const RAOP_MUTE_DB: f32 = -144.0;
const MAX_DEVICES: usize = 256;

/// Well-known AirPort Express (RAOP) RSA-2048 public key modulus (`e = 65537`), documented in
/// the public AirPlay/RAOP protocol specification. No private key is used or stored.
const RAOP_MODULUS_HEX: &str = concat!(
    "E7D744F2A2E2788B6C1F55A08EB70544A8FA7945AA8BE6C62CE5F51CBDD4DC68",
    "42FE3D1083DD2EDEC1BFD4252DC02E6F398BDF0E6148EA84855E2E442DA6D626",
    "64F674A1F304929ADE4F6893EF2DF6E711A8C77A0D91C9D980822E50D12922AF",
    "EA40EA9F0E14C0F76938C5F3882FC0323DD9FE55155F51BB5921C201629FD733",
    "52D5E2EFAABF9BA048D7B813A2B6767F6C3CCF1EB4CE673D037B0D2EA30C5FFF",
    "EB06F8D08ADDE409571A9C689FEF10728855DD8CFB9A8BEF5C8943EF3B5FAA15",
    "DDE698BEDDF3599603EB3E6F61372BB628F6559F599A78BF500687AA7F4976C0",
    "562D412956F8989E18A6355BD81597825E0FC875343EC782117625CDBF98447B",
);

/// An AirPlay 1 (RAOP) receiver discovered on the local network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AirPlayDevice {
    /// Display name (the `<MAC>@` prefix stripped from the mDNS service instance).
    pub name: String,
    /// Model identifier from TXT `am`, if advertised.
    pub model: String,
    /// RTSP address and port (`_raop._tcp`).
    pub addr: SocketAddr,
    /// Supported encryption types from TXT `et` (`0` = none, `1` = RSA/AES, `3`/`4`/`5` = FairPlay).
    pub encryption: Vec<u8>,
    /// Supported codec types from TXT `cn` (`0` = PCM, `1` = ALAC, `2` = AAC, `3` = AAC-ELD).
    pub codecs: Vec<u8>,
    /// True when TXT `pw` is `true`.
    pub password_required: bool,
}

impl AirPlayDevice {
    /// Picks the AirPlay 1 encryption mode to use, or returns an error when the receiver only
    /// advertises unsupported encryption (such as FairPlay / AirPlay 2).
    fn encryption_mode(&self) -> Result<EncryptionMode> {
        if self.encryption.contains(&1) {
            Ok(EncryptionMode::RsaAes)
        } else if self.encryption.is_empty() || self.encryption.contains(&0) {
            Ok(EncryptionMode::None)
        } else {
            Err(Error::Refused {
                action: "ANNOUNCE".to_owned(),
                detail: format!(
                    "unsupported encryption types {:?} (AirPlay 2 / FairPlay pairing is not supported yet)",
                    self.encryption
                ),
            })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EncryptionMode {
    None,
    RsaAes,
}

/// Parses an mDNS `_raop._tcp` instance name (`<HEX_MAC>@<Name>._raop._tcp.local.`) into a
/// safe display name.
pub fn parse_instance_name(fullname: &str) -> String {
    let stripped = fullname
        .strip_suffix(SERVICE)
        .or_else(|| fullname.strip_suffix("_raop._tcp.local"))
        .or_else(|| fullname.strip_suffix("_raop._tcp"))
        .unwrap_or(fullname)
        .trim_end_matches('.');
    let display = match stripped.split_once('@') {
        Some((_, rest)) if !rest.is_empty() => rest,
        _ => stripped,
    };
    plain(display)
}

/// Parses a comma-separated list of small unsigned integers (TXT `et` or `cn`).
pub fn parse_u8_list(txt: &str) -> Vec<u8> {
    txt.split(',').filter_map(|p| p.trim().parse::<u8>().ok()).take(16).collect()
}

/// Finds AirPlay 1 (RAOP) receivers answering within `wait`, sorted by name.
pub fn discover(wait: Duration) -> Result<Vec<AirPlayDevice>> {
    let mut found: Vec<AirPlayDevice> = Vec::new();
    crate::mdns::browse(SERVICE, wait, |s| {
        let Some(ip) = s.get_addresses_v4().into_iter().next() else { return };
        let txt = |k: &str| s.txt_properties.get_property_val_str(k);
        let d = AirPlayDevice {
            name: parse_instance_name(s.get_fullname()),
            model: txt("am").map(plain).unwrap_or_default(),
            addr: SocketAddr::new(IpAddr::V4(ip), s.get_port()),
            encryption: txt("et").map(parse_u8_list).unwrap_or_default(),
            codecs: txt("cn").map(parse_u8_list).unwrap_or_default(),
            password_required: txt("pw").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        };
        if !found.iter().any(|f| f.addr == d.addr) && found.len() < MAX_DEVICES {
            found.push(d);
        }
    })?;
    found.sort_by_key(|d| d.name.to_lowercase());
    Ok(found)
}

/// The receiver named `name` (case-insensitive), or the only one if `name` is `None`.
pub fn find(name: Option<&str>, wait: Duration) -> Result<AirPlayDevice> {
    let all = discover(wait)?;
    find_among(&all, name)
}

/// The receiver in `all` named `name` (case-insensitive), or the only one if `name` is `None`.
pub fn find_among(all: &[AirPlayDevice], name: Option<&str>) -> Result<AirPlayDevice> {
    crate::mdns::select(all, name, |d| &d.name, "no AirPlay receiver answered")
}

/// Maps dsdamp's engine volume (`VOLUME_MIN_DB..=0.0`) and mute flag to AirPlay's RAOP
/// `volume:` scale (`-30.0..=0.0`, or `-144.0` for mute).
///
/// Rescaling linearly across `-80.0..=0.0` avoids stalling attenuation below `-30 dB` or
/// snapping abruptly to silence.
pub fn volume_to_raop_db(volume_db: f32, muted: bool) -> f32 {
    if muted || !volume_db.is_finite() {
        return RAOP_MUTE_DB;
    }
    if volume_db >= 0.0 {
        return 0.0;
    }
    if volume_db <= VOLUME_MIN_DB {
        return RAOP_MIN_DB;
    }
    volume_db * (RAOP_MIN_DB / VOLUME_MIN_DB)
}

/// A parsed RTSP/1.x response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtspResponse {
    /// Status code (e.g. `200`).
    pub status: u16,
    /// Lower-cased header names and trimmed values.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

impl RtspResponse {
    /// Returns the first header value matching the lower-case `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// Parses an RTSP/1.x response from `buf`, reusing the crate's HTTP head splitter.
/// Returns `Ok(None)` when more bytes are needed.
pub fn parse_rtsp_response(buf: &[u8], eof: bool) -> Result<Option<RtspResponse>> {
    let Some(end) = http::head_end(&buf[..buf.len().min(MAX_HEAD)]) else {
        return if buf.len() >= MAX_HEAD || eof {
            Err(Error::Protocol("incomplete or oversized RTSP response head".to_owned()))
        } else {
            Ok(None)
        };
    };
    let head = std::str::from_utf8(&buf[..end - 4])
        .map_err(|_| Error::Protocol("non-UTF-8 RTSP head".to_owned()))?;
    let (first, raw_headers) = http::split_head(head)?;
    let mut parts = first.splitn(3, ' ');
    let (Some(version), Some(code)) = (parts.next(), parts.next()) else {
        return Err(Error::Protocol("bad RTSP status line".to_owned()));
    };
    if !version.starts_with("RTSP/1.") {
        return Err(Error::Protocol("not RTSP/1.x".to_owned()));
    }
    let status: u16 = code.parse().map_err(|_| Error::Protocol("bad RTSP status code".to_owned()))?;
    let headers: Vec<(String, String)> = raw_headers.into_iter().map(|(k, v)| (k, v.to_owned())).collect();
    let content_len = match headers.iter().find(|(k, _)| k == "content-length").map(|(_, v)| v.as_str()) {
        Some(v) => {
            let len: usize = v.parse().map_err(|_| Error::Protocol("bad RTSP Content-Length".to_owned()))?;
            if len > MAX_BODY {
                return Err(Error::Protocol("RTSP response body too large".to_owned()));
            }
            len
        }
        None => 0,
    };
    let rest = &buf[end..];
    match rest.get(..content_len) {
        Some(body) => Ok(Some(RtspResponse { status, headers, body: body.to_vec() })),
        None if eof => Err(Error::Protocol("RTSP response body cut short".to_owned())),
        None => Ok(None),
    }
}

/// Server UDP ports returned by RTSP `SETUP`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerTransport {
    /// Receiver RTP audio port.
    pub server_port: u16,
    /// Receiver RTCP control/sync port.
    pub control_port: u16,
    /// Receiver NTP timing port.
    pub timing_port: u16,
}

/// Parses an RTSP `Transport:` reply header for `server_port`, `control_port` and
/// `timing_port`.
pub fn parse_transport(header: &str) -> Option<ServerTransport> {
    let mut server_port = None;
    let mut control_port = None;
    let mut timing_port = None;
    for part in header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            let v = v.trim();
            match k.trim() {
                "server_port" => server_port = v.parse::<u16>().ok(),
                "control_port" => control_port = v.parse::<u16>().ok(),
                "timing_port" => timing_port = v.parse::<u16>().ok(),
                _ => {}
            }
        }
    }
    Some(ServerTransport {
        server_port: server_port?,
        control_port: control_port?,
        timing_port: timing_port?,
    })
}

/// Parses the receiver's `Audio-Latency` header in frames, clamped to a safe range.
pub fn parse_audio_latency(header: &str) -> Option<u32> {
    header.trim().parse::<u32>().ok().map(|f| f.min(MAX_LATENCY_FRAMES))
}

/// Parses an RTCP resend request (`PT=0x55` / `0xD5`) arriving on the control UDP port.
/// Returns `(first_seq, count)` with `count` capped at 64.
pub fn parse_resend_request(packet: &[u8]) -> Option<(u16, u16)> {
    if packet.len() < 8 || (packet[1] & 0x7f) != 0x55 {
        return None;
    }
    let first_seq = u16::from_be_bytes([packet[4], packet[5]]);
    let count = u16::from_be_bytes([packet[6], packet[7]]).min(MAX_RESEND_COUNT);
    (count > 0).then_some((first_seq, count))
}

/// MSB-first bit writer used only for the compact verbatim ALAC frame header and trailer.
struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    bits: u32,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, acc: 0, bits: 0 }
    }

    fn write(&mut self, value: u32, width: u32) {
        let mask = if width == 32 { u64::from(u32::MAX) } else { (1u64 << width) - 1 };
        self.acc = (self.acc << width) | (u64::from(value) & mask);
        self.bits += width;
        while self.bits >= 8 {
            self.bits -= 8;
            self.out.push((self.acc >> self.bits) as u8);
        }
    }

    fn finish(self) {
        if self.bits > 0 {
            self.out.push((self.acc << (8 - self.bits)) as u8);
        }
    }
}

/// Encodes 1 to [`FRAMES_PER_PACKET`] interleaved stereo 16-bit PCM frames as a single
/// valid verbatim (uncompressed) ALAC frame (element `ID_CPE`, `escapeFlag = 1`, `ID_END`).
///
/// A full 352-frame packet is 1,412 bytes and preserves every 16-bit sample bit-identically.
/// Extra samples past [`FRAMES_PER_PACKET`] frames or an odd trailing sample are ignored.
pub fn encode_alac_verbatim(samples_i16_stereo: &[i16], out: &mut Vec<u8>) {
    let frames = (samples_i16_stereo.len() / 2).min(FRAMES_PER_PACKET);
    out.clear();
    if frames == 0 {
        return;
    }
    let has_size = u32::from(frames != FRAMES_PER_PACKET);
    out.reserve(frames * 4 + 8);
    let mut bw = BitWriter::new(out);
    bw.write(1, 3); // ID_CPE (channel pair element: stereo)
    bw.write(0, 4); // element instance tag
    bw.write(0, 12); // unused
    bw.write(has_size, 1); // partial frame length present
    bw.write(0, 2); // bytes shifted = 0
    bw.write(1, 1); // uncompressed (verbatim)
    if has_size != 0 {
        bw.write(frames as u32, 32);
    }
    for &sample in &samples_i16_stereo[..frames * 2] {
        bw.write(u32::from(sample as u16), 16);
    }
    bw.write(7, 3); // ID_END
    bw.finish();
}

/// Wraps a 16-byte AES-128 key with the AirPort Express RSA-2048 public key using
/// RSA-OAEP-SHA1 (`a=rsaaeskey`).
fn wrap_aes_key(aes_key: &[u8; 16]) -> Result<Vec<u8>> {
    let n = BigUint::parse_bytes(RAOP_MODULUS_HEX.as_bytes(), 16)
        .ok_or_else(|| Error::Protocol("invalid RAOP RSA modulus".to_owned()))?;
    let e = BigUint::from(65_537u32);
    let key = RsaPublicKey::new(n, e).map_err(|err| Error::Protocol(format!("RSA key: {err}")))?;
    let mut rng = OsRng;
    key.encrypt(&mut rng, Oaep::new::<Sha1>(), aes_key)
        .map_err(|err| Error::Protocol(format!("RSA-OAEP encrypt: {err}")))
}

/// Encrypts `payload` in place for RAOP AES-128-CBC: each packet uses the session key and IV
/// independently, encrypting only whole 16-byte blocks and leaving any tail bytes untouched.
fn encrypt_raop_payload(payload: &mut [u8], key: &[u8; 16], iv: &[u8; 16]) {
    let full = payload.len() & !15;
    if full == 0 {
        return;
    }
    let mut encryptor = Encryptor::<Aes128>::new(key.into(), iv.into());
    for block in payload[..full].chunks_exact_mut(16) {
        encryptor.encrypt_block_mut(block.into());
    }
}

#[derive(Debug)]
struct Crypto {
    key: [u8; 16],
    iv: [u8; 16],
    wrapped_key_b64: String,
    iv_b64: String,
}

impl Crypto {
    fn generate() -> Result<Self> {
        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        OsRng.fill_bytes(&mut key);
        OsRng.fill_bytes(&mut iv);
        let wrapped = wrap_aes_key(&key)?;
        Ok(Self {
            key,
            iv,
            wrapped_key_b64: STANDARD_NO_PAD.encode(wrapped),
            iv_b64: STANDARD_NO_PAD.encode(iv),
        })
    }
}

fn current_ntp() -> [u8; 8] {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs().wrapping_add(NTP_EPOCH_OFFSET) as u32;
    let frac = ((u64::from(now.subsec_nanos()) << 32) / 1_000_000_000) as u32;
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&secs.to_be_bytes());
    out[4..].copy_from_slice(&frac.to_be_bytes());
    out
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

#[derive(Debug)]
struct RtspClient {
    conn: TcpStream,
    local_ip: IpAddr,
    session_id: String,
    client_instance: String,
    dacp_id: String,
    active_remote: u32,
    cseq: u32,
    rtsp_session: Option<String>,
}

impl RtspClient {
    fn connect(addr: SocketAddr) -> Result<Self> {
        let local_ip = local_ip_for(&addr.to_string()).unwrap_or(match addr {
            SocketAddr::V4(v4) if v4.ip().is_loopback() => IpAddr::from([127, 0, 0, 1]),
            SocketAddr::V6(v6) if v6.ip().is_loopback() => IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1]),
            _ => return Err(Error::OutputUnavailable(format!("no local route to {addr}"))),
        });
        let conn = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(unreachable_io)?;
        conn.set_nodelay(true)?;
        conn.set_read_timeout(Some(TIMEOUT))?;
        conn.set_write_timeout(Some(TIMEOUT))?;
        let rand = random_u64();
        Ok(Self {
            conn,
            local_ip,
            session_id: (rand as u32).max(1).to_string(),
            client_instance: format!("{rand:016X}"),
            dacp_id: format!("{rand:016X}"),
            active_remote: (random_u64() as u32).max(1),
            cseq: 0,
            rtsp_session: None,
        })
    }

    fn url(&self) -> String {
        format!("rtsp://{}/{}", self.local_ip, self.session_id)
    }

    fn request(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<RtspResponse> {
        if has_control(method)
            || has_control(uri)
            || headers.iter().any(|(k, v)| has_control(k) || has_control(v))
        {
            return Err(Error::Protocol("control character in RTSP request".to_owned()));
        }
        self.cseq = self.cseq.wrapping_add(1);
        let mut head = format!(
            "{method} {uri} RTSP/1.0\r\n\
             CSeq: {}\r\n\
             User-Agent: dsdamp/0.1\r\n\
             Client-Instance: {}\r\n\
             DACP-ID: {}\r\n\
             Active-Remote: {}\r\n",
            self.cseq, self.client_instance, self.dacp_id, self.active_remote
        );
        if let Some(s) = &self.rtsp_session {
            head.push_str(&format!("Session: {s}\r\n"));
        }
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        if !body.is_empty() {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");

        let deadline = Instant::now() + TIMEOUT;
        let left = || {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| Error::OutputUnavailable("the AirPlay receiver timed out".to_owned()))
        };
        self.conn.set_write_timeout(Some(left()?))?;
        self.conn.write_all(head.as_bytes()).map_err(unreachable_io)?;
        if !body.is_empty() {
            self.conn.write_all(body).map_err(unreachable_io)?;
        }
        self.conn.flush().map_err(unreachable_io)?;

        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            self.conn.set_read_timeout(Some(left()?))?;
            let n = self.conn.read(&mut chunk).map_err(|e| match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                    Error::OutputUnavailable("the AirPlay receiver timed out".to_owned())
                }
                _ => unreachable_io(e),
            })?;
            buf.extend_from_slice(&chunk[..n]);
            if let Some(resp) = parse_rtsp_response(&buf, n == 0)? {
                return Ok(resp);
            }
            if buf.len() > MAX_HEAD + MAX_BODY + 64 * 1024 {
                return Err(Error::Protocol("RTSP response too large".to_owned()));
            }
        }
    }

    fn require_ok(action: &str, resp: RtspResponse) -> Result<RtspResponse> {
        match resp.status {
            200 => Ok(resp),
            401 | 403 => Err(Error::Refused {
                action: action.to_owned(),
                detail: format!(
                    "HTTP/RTSP {} (receiver may require a password or AirPlay 2 pairing)",
                    resp.status
                ),
            }),
            453 => Err(Error::Refused {
                action: action.to_owned(),
                detail: "453 (not enough bandwidth / receiver busy)".to_owned(),
            }),
            code => Err(Error::Refused { action: action.to_owned(), detail: code.to_string() }),
        }
    }

    fn set_volume(&mut self, db: f32) -> Result<()> {
        let body = format!("volume: {db:.6}\r\n");
        let uri = self.url();
        let resp =
            self.request("SET_PARAMETER", &uri, &[("Content-Type", "text/parameters")], body.as_bytes())?;
        let _ = Self::require_ok("SET_PARAMETER", resp)?;
        Ok(())
    }

    fn flush(&mut self, seq: u16, rtptime: u32) -> Result<()> {
        let rtp_info = format!("seq={seq};rtptime={rtptime}");
        let uri = self.url();
        let resp = self.request("FLUSH", &uri, &[("RTP-Info", &rtp_info)], b"")?;
        let _ = Self::require_ok("FLUSH", resp)?;
        Ok(())
    }

    fn record(&mut self, seq: u16, rtptime: u32) -> Result<Option<u32>> {
        let rtp_info = format!("seq={seq};rtptime={rtptime}");
        let uri = self.url();
        let resp = self.request("RECORD", &uri, &[("Range", "npt=0-"), ("RTP-Info", &rtp_info)], b"")?;
        let resp = Self::require_ok("RECORD", resp)?;
        Ok(resp.header("audio-latency").and_then(parse_audio_latency))
    }

    fn teardown(&mut self) {
        let uri = self.url();
        let _ = self.request("TEARDOWN", &uri, &[], b"");
    }
}

fn bind_udp(ip: IpAddr) -> Result<UdpSocket> {
    let sock = UdpSocket::bind(SocketAddr::new(ip, 0))?;
    sock.set_nonblocking(true)?;
    Ok(sock)
}

fn build_sdp(rtsp: &RtspClient, remote_ip: IpAddr, crypto: Option<&Crypto>) -> String {
    let mut sdp = format!(
        "v=0\r\n\
         o=iTunes {} 0 IN IP4 {}\r\n\
         s=iTunes\r\n\
         c=IN IP4 {remote_ip}\r\n\
         t=0 0\r\n\
         m=audio 0 RTP/AVP 96\r\n\
         a=rtpmap:96 AppleLossless\r\n\
         a=fmtp:96 {FRAMES_PER_PACKET} 0 16 40 10 14 2 255 0 0 {SAMPLE_RATE}\r\n",
        rtsp.session_id, rtsp.local_ip
    );
    if let Some(c) = crypto {
        sdp.push_str(&format!("a=rsaaeskey:{}\r\na=aesiv:{}\r\n", c.wrapped_key_b64, c.iv_b64));
    }
    sdp
}

enum Cmd {
    Pause { paused: bool, reply: Sender<Result<()>> },
    Volume(f32),
    Stop,
}

#[derive(Debug, Default)]
struct SharedState {
    frames_sent: u64,
    finished: bool,
    error: Option<String>,
}

struct StreamCtx {
    rtsp: RtspClient,
    remote_ip: IpAddr,
    ports: ServerTransport,
    data_sock: UdpSocket,
    ctrl_sock: UdpSocket,
    timing_sock: UdpSocket,
    crypto: Option<Crypto>,
    latency_frames: u32,
    ssrc: u32,
    seq: u16,
    rtptime: u32,
    first_packet: bool,
    paused: bool,
    packets_since_sync: u64,
    ring: Vec<Option<(u16, Vec<u8>)>>,
    shared: Arc<Mutex<SharedState>>,
}

impl StreamCtx {
    fn send_sync(&mut self, first: bool) {
        let mut pkt = [0u8; 20];
        pkt[0] = if first { 0x90 } else { 0x80 };
        pkt[1] = 0xD4;
        pkt[2..4].copy_from_slice(&7u16.to_be_bytes());
        pkt[4..8].copy_from_slice(&self.rtptime.wrapping_sub(self.latency_frames).to_be_bytes());
        pkt[8..16].copy_from_slice(&current_ntp());
        pkt[16..20].copy_from_slice(&self.rtptime.to_be_bytes());
        let dest = SocketAddr::new(self.remote_ip, self.ports.control_port);
        let _ = self.ctrl_sock.send_to(&pkt, dest);
        self.packets_since_sync = 0;
    }

    fn poll_control(&self) {
        let mut buf = [0u8; 128];
        while let Ok((n, from)) = self.ctrl_sock.recv_from(&mut buf) {
            if let Some((first_seq, count)) = parse_resend_request(&buf[..n]) {
                for i in 0..count {
                    let wanted = first_seq.wrapping_add(i);
                    let slot = usize::from(wanted) % RESEND_RING;
                    if let Some((seq, rtp)) = &self.ring[slot] {
                        if *seq == wanted {
                            let mut resend = Vec::with_capacity(4 + rtp.len());
                            resend.extend_from_slice(&[0x80, 0xD6]);
                            resend.extend_from_slice(&wanted.to_be_bytes());
                            resend.extend_from_slice(rtp);
                            let _ = self.ctrl_sock.send_to(&resend, from);
                        }
                    }
                }
            }
        }
    }

    fn poll_timing(&self) {
        let mut buf = [0u8; 128];
        while let Ok((n, from)) = self.timing_sock.recv_from(&mut buf) {
            if n >= 32 && (buf[1] & 0x7f) == 0x52 {
                let recv_ntp = current_ntp();
                let mut reply = [0u8; 32];
                reply[0] = 0x80;
                reply[1] = 0xD3;
                reply[2..4].copy_from_slice(&7u16.to_be_bytes());
                reply[8..16].copy_from_slice(&buf[24..32]);
                reply[16..24].copy_from_slice(&recv_ntp);
                reply[24..32].copy_from_slice(&current_ntp());
                let _ = self.timing_sock.send_to(&reply, from);
            }
        }
    }

    fn send_frame(&mut self, samples_i16: &[i16], alac: &mut Vec<u8>) {
        if self.packets_since_sync == 0 {
            self.send_sync(self.first_packet);
        }
        encode_alac_verbatim(samples_i16, alac);
        if let Some(c) = &self.crypto {
            encrypt_raop_payload(alac, &c.key, &c.iv);
        }
        let mut rtp = Vec::with_capacity(12 + alac.len());
        let pt = if self.first_packet { 0xE0 } else { 0x60 };
        rtp.extend_from_slice(&[0x80, pt]);
        rtp.extend_from_slice(&self.seq.to_be_bytes());
        rtp.extend_from_slice(&self.rtptime.to_be_bytes());
        rtp.extend_from_slice(&self.ssrc.to_be_bytes());
        rtp.extend_from_slice(alac);
        let dest = SocketAddr::new(self.remote_ip, self.ports.server_port);
        let _ = self.data_sock.send_to(&rtp, dest);

        let frames = (samples_i16.len() / 2) as u64;
        let slot = usize::from(self.seq) % RESEND_RING;
        self.ring[slot] = Some((self.seq, rtp));
        self.seq = self.seq.wrapping_add(1);
        self.rtptime = self.rtptime.wrapping_add(frames as u32);
        self.first_packet = false;
        self.packets_since_sync += 1;
        if self.packets_since_sync >= SYNC_EVERY_PACKETS {
            self.packets_since_sync = 0;
        }
        self.shared.lock().unwrap_or_else(PoisonError::into_inner).frames_sent += frames;
    }

    /// Handles commands and sleeps until `target` (or returns `true` when stopped).
    fn wait_until(&mut self, target: Instant, cmds: &Receiver<Cmd>) -> bool {
        loop {
            self.poll_control();
            self.poll_timing();
            if self.paused {
                match cmds.recv_timeout(Duration::from_millis(50)) {
                    Ok(cmd) => {
                        if self.handle_cmd(cmd) {
                            return true;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return true,
                }
                continue;
            }
            let Some(left) = target.checked_duration_since(Instant::now()) else { return false };
            if left.is_zero() {
                return false;
            }
            let wait = left.min(Duration::from_millis(10));
            match cmds.recv_timeout(wait) {
                Ok(cmd) => {
                    if self.handle_cmd(cmd) {
                        return true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return true,
            }
        }
    }

    fn handle_cmd(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Pause { paused, reply } => {
                let res = if paused == self.paused {
                    Ok(())
                } else if paused {
                    let r = self.rtsp.flush(self.seq, self.rtptime);
                    if r.is_ok() {
                        self.paused = true;
                        self.first_packet = true;
                        self.packets_since_sync = 0;
                    }
                    r
                } else {
                    self.rtsp.record(self.seq, self.rtptime).map(|lat| {
                        if let Some(l) = lat {
                            self.latency_frames = l;
                        }
                        self.paused = false;
                        self.first_packet = true;
                        self.packets_since_sync = 0;
                    })
                };
                let _ = reply.send(res);
                false
            }
            Cmd::Volume(db) => {
                if let Err(e) = self.rtsp.set_volume(db) {
                    self.shared.lock().unwrap_or_else(PoisonError::into_inner).error = Some(e.to_string());
                    return true;
                }
                false
            }
            Cmd::Stop => true,
        }
    }
}

/// Converts interleaved `f32` samples (any channel count) into interleaved stereo `i16`.
fn f32_to_stereo_i16(pcm: &[f32], in_channels: usize, out: &mut Vec<i16>) {
    let to_i16 = |s: f32| (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
    if in_channels == 1 {
        for &s in pcm {
            let v = to_i16(s);
            out.push(v);
            out.push(v);
        }
    } else {
        for frame in pcm.chunks_exact(in_channels) {
            out.push(to_i16(frame[0]));
            out.push(to_i16(frame[1]));
        }
    }
}

fn stream_worker(mut ctx: StreamCtx, mut source: Box<dyn Source>, cmds: Receiver<Cmd>) {
    let result = stream_loop(&mut ctx, source.as_mut(), &cmds);
    if let Err(e) = result {
        ctx.shared.lock().unwrap_or_else(PoisonError::into_inner).error = Some(e.to_string());
    }
    ctx.rtsp.teardown();
}

fn stream_loop(ctx: &mut StreamCtx, source: &mut dyn Source, cmds: &Receiver<Cmd>) -> Result<()> {
    let info = source.info().clone();
    let in_ch = usize::from(info.channels.max(1));
    let out_ch = in_ch.clamp(1, 2);
    let mut resampler =
        if info.rate == SAMPLE_RATE { None } else { Some(Resampler32::new(info.rate, SAMPLE_RATE, out_ch)?) };
    let (mut buf, mut mapped, mut resampled) = (Vec::new(), Vec::new(), Vec::new());
    let (mut pending, mut alac) = (Vec::<i16>::new(), Vec::<u8>::new());
    let mut origin = Instant::now();
    let mut frames_since_origin = 0u64;
    let mut was_paused = false;

    loop {
        buf.clear();
        let read = source.read(&mut buf)?;
        if read == 0 {
            if let Some(r) = &mut resampler {
                resampled.clear();
                r.finish(&mut resampled)?;
                f32_to_stereo_i16(&resampled, out_ch, &mut pending);
            }
            while !pending.is_empty() {
                let take = pending.len().min(FRAMES_PER_PACKET * 2);
                if was_paused {
                    origin = Instant::now();
                    frames_since_origin = 0;
                    was_paused = false;
                }
                let target = target_time(origin, frames_since_origin);
                if ctx.wait_until(target, cmds) {
                    return Ok(());
                }
                if ctx.paused {
                    was_paused = true;
                    continue;
                }
                ctx.send_frame(&pending[..take], &mut alac);
                pending.drain(..take);
                frames_since_origin += (take / 2) as u64;
            }
            // Wait for the receiver's latency buffer to play out before declaring EOF.
            let drain = target_time(origin, frames_since_origin + u64::from(ctx.latency_frames));
            let _ = ctx.wait_until(drain, cmds);
            ctx.shared.lock().unwrap_or_else(PoisonError::into_inner).finished = true;
            return Ok(());
        }
        mapped.clear();
        if in_ch == out_ch {
            mapped.extend_from_slice(&buf);
        } else {
            for f in buf.chunks_exact(in_ch) {
                mapped.extend_from_slice(&f[..out_ch]);
            }
        }
        match &mut resampler {
            Some(r) => {
                resampled.clear();
                r.push(&mapped, &mut resampled)?;
                f32_to_stereo_i16(&resampled, out_ch, &mut pending);
            }
            None => f32_to_stereo_i16(&mapped, out_ch, &mut pending),
        }
        while pending.len() >= FRAMES_PER_PACKET * 2 {
            if was_paused {
                origin = Instant::now();
                frames_since_origin = 0;
                was_paused = false;
            }
            let target = target_time(origin, frames_since_origin);
            if ctx.wait_until(target, cmds) {
                return Ok(());
            }
            if ctx.paused {
                was_paused = true;
                continue;
            }
            ctx.send_frame(&pending[..FRAMES_PER_PACKET * 2], &mut alac);
            pending.drain(..FRAMES_PER_PACKET * 2);
            frames_since_origin += FRAMES_PER_PACKET as u64;
        }
    }
}

fn target_time(origin: Instant, frames: u64) -> Instant {
    let nanos = (u128::from(frames) * 1_000_000_000) / u128::from(SAMPLE_RATE);
    origin + Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)
}

#[derive(Debug)]
struct Active {
    cmds: Sender<Cmd>,
    shared: Arc<Mutex<SharedState>>,
    thread: Option<JoinHandle<()>>,
}

/// Plays through one AirPlay 1 (RAOP) receiver.
///
/// Hardware volume changes from the engine are forwarded via RTSP `SET_PARAMETER`
/// (receivers with fixed line-out may ignore them). Balance and equalizer do not apply.
#[derive(Debug)]
pub struct AirPlayRenderer {
    device: AirPlayDevice,
    active: Option<Active>,
    last_volume_db: Option<f32>,
}

impl AirPlayRenderer {
    /// A renderer for `device`; connects when the first track starts.
    pub fn new(device: AirPlayDevice) -> Self {
        Self { device, active: None, last_volume_db: None }
    }

    fn begin(&mut self, source: Box<dyn Source>) -> Result<OutputInfo> {
        if self.device.password_required {
            return Err(Error::Refused {
                action: "OPTIONS".to_owned(),
                detail: "receiver requires a password".to_owned(),
            });
        }
        let enc_mode = self.device.encryption_mode()?;
        let source_rate = source.info().rate;
        let mut rtsp = RtspClient::connect(self.device.addr)?;
        let resp = rtsp.request("OPTIONS", "*", &[], b"")?;
        let _ = RtspClient::require_ok("OPTIONS", resp)?;

        let crypto = match enc_mode {
            EncryptionMode::RsaAes => Some(Crypto::generate()?),
            EncryptionMode::None => None,
        };
        let sdp = build_sdp(&rtsp, self.device.addr.ip(), crypto.as_ref());
        let uri = rtsp.url();
        let resp = rtsp.request("ANNOUNCE", &uri, &[("Content-Type", "application/sdp")], sdp.as_bytes())?;
        let _ = RtspClient::require_ok("ANNOUNCE", resp)?;

        let data_sock = bind_udp(rtsp.local_ip)?;
        let ctrl_sock = bind_udp(rtsp.local_ip)?;
        let timing_sock = bind_udp(rtsp.local_ip)?;
        let ctrl_port = ctrl_sock.local_addr()?.port();
        let timing_port = timing_sock.local_addr()?.port();
        let transport_hdr = format!(
            "RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port={ctrl_port};timing_port={timing_port}"
        );
        let resp = rtsp.request("SETUP", &uri, &[("Transport", &transport_hdr)], b"")?;
        let resp = RtspClient::require_ok("SETUP", resp)?;
        let session = resp
            .header("session")
            .ok_or_else(|| Error::Protocol("SETUP reply missing Session header".to_owned()))?
            .to_owned();
        let ports = resp
            .header("transport")
            .and_then(parse_transport)
            .ok_or_else(|| Error::Protocol("SETUP reply missing server UDP ports".to_owned()))?;
        rtsp.rtsp_session = Some(session);

        let r1 = random_u64();
        let seq = r1 as u16;
        let rtptime = (r1 >> 16) as u32;
        let ssrc = (random_u64() as u32).max(1);
        let latency_frames = rtsp.record(seq, rtptime)?.unwrap_or(DEFAULT_LATENCY_FRAMES);

        if let Some(db) = self.last_volume_db {
            let _ = rtsp.set_volume(db);
        }

        let shared = Arc::new(Mutex::new(SharedState::default()));
        let (tx, rx) = mpsc::channel();
        let ctx = StreamCtx {
            rtsp,
            remote_ip: self.device.addr.ip(),
            ports,
            data_sock,
            ctrl_sock,
            timing_sock,
            crypto,
            latency_frames,
            ssrc,
            seq,
            rtptime,
            first_packet: true,
            paused: false,
            packets_since_sync: 0,
            ring: vec![None; RESEND_RING],
            shared: Arc::clone(&shared),
        };
        let thread = std::thread::Builder::new()
            .name("dsdamp-airplay".to_owned())
            .spawn(move || stream_worker(ctx, source, rx))?;
        self.active = Some(Active { cmds: tx, shared, thread: Some(thread) });

        let mut info = OutputInfo::new(
            format!("AirPlay {}", self.device.name),
            format!("ALAC 16-bit {}, {} ch", khz(SAMPLE_RATE), CHANNELS),
        );
        info.rate = Some(SAMPLE_RATE);
        info.resampled_from = (source_rate != SAMPLE_RATE).then_some(source_rate);
        Ok(info)
    }
}

impl Drop for AirPlayRenderer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Renderer for AirPlayRenderer {
    fn name(&self) -> String {
        format!("AirPlay {}", self.device.name)
    }

    fn engine_gain(&self) -> bool {
        false
    }

    fn set_gain(&mut self, gain: Gain, _snap: bool) {
        let db = volume_to_raop_db(gain.volume_db, gain.muted);
        if self.last_volume_db.is_some_and(|prev| (prev - db).abs() < 0.05) {
            return;
        }
        self.last_volume_db = Some(db);
        if let Some(active) = &self.active {
            let _ = active.cmds.send(Cmd::Volume(db));
        }
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        self.stop();
        self.begin(source).map_err(Into::into)
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        let Some(active) = &self.active else { return Ok(()) };
        let (reply, rx) = mpsc::channel();
        active
            .cmds
            .send(Cmd::Pause { paused, reply })
            .map_err(|_| Error::OutputUnavailable("the AirPlay session has closed".to_owned()))?;
        rx.recv_timeout(TIMEOUT)
            .map_err(|_| Error::OutputUnavailable("the AirPlay receiver timed out".to_owned()))??;
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(mut active) = self.active.take() {
            let _ = active.cmds.send(Cmd::Stop);
            if let Some(t) = active.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        let Some(active) = &self.active else { return Ok(Progress::default()) };
        let state = active.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(err) = &state.error {
            return Err(Error::Protocol(err.clone()).into());
        }
        let pos = Duration::from_nanos(
            ((u128::from(state.frames_sent) * 1_000_000_000) / u128::from(SAMPLE_RATE)) as u64,
        );
        Ok(Progress::new(pos, state.finished))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockDecrypt;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[test]
    fn instance_names_and_lists() {
        assert_eq!(parse_instance_name("AABBCCDDEEFF@Living Room._raop._tcp.local."), "Living Room");
        assert_eq!(parse_instance_name("001122334455@Den\x1b[2J._raop._tcp.local."), "Den[2J");
        assert_eq!(parse_instance_name("Kitchen._raop._tcp.local."), "Kitchen");
        assert_eq!(parse_u8_list("0, 1, 3"), vec![0, 1, 3]);
        assert_eq!(parse_u8_list("bad,1,,5"), vec![1, 5]);
    }

    #[test]
    fn volume_mapping_rescales_without_cliff() {
        assert_eq!(volume_to_raop_db(0.0, false), 0.0);
        assert_eq!(volume_to_raop_db(5.0, false), 0.0);
        assert!((volume_to_raop_db(-40.0, false) + 15.0).abs() < 1e-4);
        assert_eq!(volume_to_raop_db(-80.0, false), -30.0);
        assert_eq!(volume_to_raop_db(-100.0, false), -30.0);
        assert_eq!(volume_to_raop_db(-10.0, true), -144.0);
    }

    #[test]
    fn parses_rtsp_transport_latency_and_resend() {
        let raw = b"RTSP/1.0 200 OK\r\nCSeq: 3\r\nSession: 42\r\nTransport: RTP/AVP/UDP;unicast;mode=record;server_port=6000;control_port=6001;timing_port=6002\r\nAudio-Latency: 88200\r\n\r\n";
        assert_eq!(parse_rtsp_response(&raw[..10], false).unwrap(), None);
        let r = parse_rtsp_response(raw, false).unwrap().unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.header("session"), Some("42"));
        let tr = parse_transport(r.header("transport").unwrap()).unwrap();
        assert_eq!(tr, ServerTransport { server_port: 6000, control_port: 6001, timing_port: 6002 });
        assert_eq!(r.header("audio-latency").and_then(parse_audio_latency), Some(88_200));
        assert!(parse_rtsp_response(b"HTTP/1.1 200 OK\r\n\r\n", true).is_err());

        let resend = [0x80, 0xD5, 0x00, 0x01, 0x00, 0x0A, 0x00, 0x03];
        assert_eq!(parse_resend_request(&resend), Some((10, 3)));
        assert_eq!(parse_resend_request(&[0x80, 0xD5, 0, 1, 0, 10, 0xFF, 0xFF]), Some((10, 64)));
        assert_eq!(parse_resend_request(&[0x80, 0xD4, 0, 1, 0, 10, 0, 1]), None);
    }

    #[test]
    fn alac_verbatim_frame_layout_is_bit_exact() {
        let mut samples = Vec::with_capacity(FRAMES_PER_PACKET * 2);
        for i in 0..FRAMES_PER_PACKET {
            samples.push((i as i16).wrapping_mul(17) - 3000);
            samples.push(-(i as i16).wrapping_mul(13) + 1234);
        }
        let mut out = Vec::new();
        encode_alac_verbatim(&samples, &mut out);
        assert_eq!(out.len(), 1412);
        // Header: 001 (CPE) 0000 000000000000 0 (full) 00 1 (verbatim) => 0x20, 0x00, 0x02 | first_bit
        assert_eq!(out[0], 0x20);
        assert_eq!(out[1], 0x00);
        assert_eq!(out[2] & 0xFE, 0x02);

        // Read back the 16-bit samples starting at bit offset 23 and verify exact equality.
        let read_bits = |buf: &[u8], start: usize, len: usize| -> u32 {
            let mut v = 0u32;
            for b in start..start + len {
                v = (v << 1) | u32::from((buf[b / 8] >> (7 - (b % 8))) & 1);
            }
            v
        };
        for (idx, &expected) in samples.iter().enumerate() {
            let got = read_bits(&out, 23 + idx * 16, 16) as u16 as i16;
            assert_eq!(got, expected, "sample {idx}");
        }
        assert_eq!(read_bits(&out, 23 + samples.len() * 16, 3), 7);
    }

    #[test]
    fn aes_cbc_encrypts_only_whole_blocks() {
        // Test vectors built at run time, not key material.
        let key: [u8; 16] = std::array::from_fn(|i| u8::try_from(i * 7 + 1).unwrap_or(0));
        let iv: [u8; 16] = std::array::from_fn(|i| u8::try_from(i * 13 + 5).unwrap_or(0));
        let orig: Vec<u8> = (0u8..37).collect();
        let mut enc = orig.clone();
        encrypt_raop_payload(&mut enc, &key, &iv);
        assert_ne!(&enc[..32], &orig[..32]);
        assert_eq!(&enc[32..], &orig[32..]);

        // Decrypt the two whole blocks independently to verify CBC chaining.
        let dec = <Aes128 as cbc::cipher::KeyInit>::new((&key).into());
        let mut prev = iv;
        let mut plain = Vec::new();
        for chunk in enc[..32].chunks_exact(16) {
            let mut block = [0u8; 16];
            block.copy_from_slice(chunk);
            let next_prev = block;
            dec.decrypt_block((&mut block).into());
            for (b, p) in block.iter_mut().zip(prev.iter()) {
                *b ^= p;
            }
            prev = next_prev;
            plain.extend_from_slice(&block);
        }
        assert_eq!(&plain, &orig[..32]);
    }

    #[test]
    fn loopback_raop_session_plays_pauses_sets_volume_and_stops() {
        let rtsp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let rtsp_addr = rtsp_listener.local_addr().unwrap();
        let audio_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        audio_sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let ctrl_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let timing_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (srv_a, srv_c, srv_t) = (
            audio_sock.local_addr().unwrap().port(),
            ctrl_sock.local_addr().unwrap().port(),
            timing_sock.local_addr().unwrap().port(),
        );

        let seen_methods = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_methods_srv = Arc::clone(&seen_methods);
        let server = std::thread::spawn(move || {
            let (stream, _) = rtsp_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let method = line.split_whitespace().next().unwrap_or("").to_owned();
                let mut cseq = String::from("1");
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("cseq") {
                            cseq = v.trim().to_owned();
                        } else if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body);
                }
                seen_methods_srv.lock().unwrap().push(if method == "SET_PARAMETER" {
                    format!("{method}:{}", String::from_utf8_lossy(&body).trim())
                } else {
                    method.clone()
                });
                let reply = match method.as_str() {
                    "SETUP" => format!(
                        "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 99\r\n\
                         Transport: RTP/AVP/UDP;unicast;mode=record;server_port={srv_a};control_port={srv_c};timing_port={srv_t}\r\n\r\n"
                    ),
                    "RECORD" => format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nAudio-Latency: 0\r\n\r\n"),
                    _ => format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\r\n"),
                };
                let _ = writer.write_all(reply.as_bytes());
                if method == "TEARDOWN" {
                    break;
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("dsdamp-airplay-test-{}", random_u64()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone.wav");
        // Ten seconds, so the track is still playing when the volume changes below.
        let frames = 441_000usize;
        let mut data = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let s = ((i as f32 * 0.1).sin() * 10_000.0) as i16;
            data.extend_from_slice(&s.to_le_bytes());
            data.extend_from_slice(&(-s).to_le_bytes());
        }
        let mut body = Vec::new();
        body.extend_from_slice(b"RIFF");
        body.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        body.extend_from_slice(b"WAVEfmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&2u16.to_le_bytes());
        body.extend_from_slice(&44_100u32.to_le_bytes());
        body.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
        body.extend_from_slice(&4u16.to_le_bytes());
        body.extend_from_slice(&16u16.to_le_bytes());
        body.extend_from_slice(b"data");
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&data);
        std::fs::write(&wav, body).unwrap();

        let device = AirPlayDevice {
            name: "Loopback".to_owned(),
            model: "Mock".to_owned(),
            addr: rtsp_addr,
            encryption: vec![1],
            codecs: vec![1],
            password_required: false,
        };
        let mut renderer = AirPlayRenderer::new(device);
        renderer.set_gain(Gain { volume_db: -40.0, ..Gain::default() }, true);
        let src = dsdamp_engine::source::open(&wav).unwrap();
        let info = renderer.start(src).unwrap();
        assert_eq!(info.rate, Some(SAMPLE_RATE));
        assert_eq!(info.resampled_from, None);

        let mut pkt = [0u8; 2048];
        let (n, _) = audio_sock.recv_from(&mut pkt).unwrap();
        assert_eq!(n, 12 + 1412);
        assert_eq!(pkt[0], 0x80);
        assert_eq!(pkt[1], 0xE0);

        renderer.set_paused(true).unwrap();
        renderer.set_paused(false).unwrap();
        renderer.set_gain(Gain { muted: true, ..Gain::default() }, true);
        // The stream thread sends the volume; stop once the speaker has it.
        let deadline = Instant::now() + Duration::from_secs(8);
        while !seen_methods.lock().unwrap().iter().any(|m| m == "SET_PARAMETER:volume: -144.000000") {
            assert!(Instant::now() < deadline, "saw {:?}", seen_methods.lock().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        renderer.stop();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);

        let methods = seen_methods.lock().unwrap();
        assert!(methods.contains(&"OPTIONS".to_owned()));
        assert!(methods.contains(&"ANNOUNCE".to_owned()));
        assert!(methods.contains(&"SETUP".to_owned()));
        assert!(methods.contains(&"RECORD".to_owned()));
        assert!(methods.contains(&"FLUSH".to_owned()));
        assert!(methods.contains(&"TEARDOWN".to_owned()));
        assert!(methods.iter().any(|m| m == "SET_PARAMETER:volume: -15.000000"));
        assert!(methods.iter().any(|m| m == "SET_PARAMETER:volume: -144.000000"));
    }

    #[test]
    fn rsa_wrap_produces_256_bytes() {
        let key = [0x42u8; 16];
        let wrapped = wrap_aes_key(&key).unwrap();
        assert_eq!(wrapped.len(), 256);
    }
}
