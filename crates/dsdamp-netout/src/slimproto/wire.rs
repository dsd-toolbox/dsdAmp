//! SlimProto wire framing, packet parsers and encoders.
//!
//! Pure, allocation-bounded codecs with no I/O (except [`parse_wav_data_slice`]).
//! Everything from a player is untrusted: packet lengths are capped at [`MAX_PACKET`],
//! text fields have control characters stripped with [`plain`], and parsing never panics.
//!
//! Framing follows the public SlimProto TCP protocol:
//! - Player to server: 4-byte ASCII opcode, 4-byte big-endian payload length, payload.
//! - Server to player: 2-byte big-endian length (opcode + payload), 4-byte ASCII opcode, payload.

use crate::error::{Error, Result};
use crate::upnp::plain;
use std::io::{Read, Seek, SeekFrom};

/// Standard SlimProto TCP and UDP discovery port.
pub const DEFAULT_PORT: u16 = 3483;
/// Largest payload accepted from a player (bytes).
pub const MAX_PACKET: usize = 64 * 1024;
/// Largest outbound frame payload allowed by the 16-bit length prefix (including 4-byte opcode).
const MAX_OUT_FRAME: usize = u16::MAX as usize;
/// Unity gain in SlimProto 16.16 fixed-point format.
pub const UNITY_GAIN: u32 = 0x0001_0000;
/// Largest WAV chunk count walked while locating the `data` chunk.
const MAX_WAV_CHUNKS: usize = 128;

/// A decoded packet received from a SlimProto player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    /// Player greeting and capability advertisement.
    Helo(Helo),
    /// Playback status or heartbeat event.
    Stat(Stat),
    /// Player setting value or query reply (id 0 is the player name).
    Setd(Setd),
    /// Player shutting down or disconnecting cleanly.
    Bye(u8),
    /// Data stream disconnected.
    Dsco(u8),
    /// HTTP response headers forwarded by the player.
    Resp(Vec<u8>),
    /// Any other recognized-size frame not handled by this module.
    Other {
        /// 4-byte opcode.
        opcode: [u8; 4],
        /// Raw payload.
        payload: Vec<u8>,
    },
}

/// Player greeting (`HELO`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Helo {
    /// Player device type ID (12 for software players).
    pub device_id: u8,
    /// Firmware or protocol revision byte.
    pub revision: u8,
    /// 6-byte player MAC address.
    pub mac: [u8; 6],
    /// 16-byte player UUID (zero when omitted by older revisions).
    pub uuid: [u8; 16],
    /// Wireless channel list / reconnect flags.
    pub wlan_channellist: u16,
    /// Cumulative bytes received by the player.
    pub bytes_received: u64,
    /// Two-character language code, if present.
    pub lang: String,
    /// Parsed `key=value` and bare-flag capabilities.
    pub capabilities: Vec<(String, Option<String>)>,
}

impl Helo {
    /// Lowercase colon-separated MAC address.
    pub fn mac_string(&self) -> String {
        let m = self.mac;
        format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
    }

    /// The advertised capability value for `key` (case-insensitive), if any.
    pub fn cap(&self, key: &str) -> Option<&str> {
        self.capabilities.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).and_then(|(_, v)| v.as_deref())
    }

    /// Model or friendly model name reported in `HELO`.
    pub fn model(&self) -> Option<&str> {
        self.cap("ModelName").or_else(|| self.cap("Model"))
    }

    /// Maximum PCM sample rate in Hz advertised in `MaxSampleRate`.
    pub fn max_sample_rate(&self) -> Option<u32> {
        self.cap("MaxSampleRate").and_then(|v| v.parse::<u32>().ok()).filter(|&r| r > 0)
    }

    /// True when the player advertises support for `codec` (for example `flc` or `pcm`).
    pub fn supports_codec(&self, codec: &str) -> bool {
        self.capabilities.iter().any(|(k, _)| k.eq_ignore_ascii_case(codec))
    }
}

/// Player status report (`STAT`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    /// 4-byte event code (`STMt`, `STMd`, `STMu`, `STMf`, `STMc`, `STMn`, ...).
    pub event: [u8; 4],
    /// Number of CRLFs in HTTP response headers.
    pub num_crlf: u8,
    /// Whether the decoder is initialized.
    pub mas_initialized: u8,
    /// Decoder mode byte.
    pub mas_mode: u8,
    /// Stream buffer capacity in bytes.
    pub stream_buffer_size: u32,
    /// Stream buffer bytes filled.
    pub stream_buffer_fullness: u32,
    /// Total stream bytes received.
    pub bytes_received: u64,
    /// Wireless signal strength.
    pub signal_strength: u16,
    /// Player millisecond clock.
    pub jiffies: u32,
    /// Output buffer capacity in bytes.
    pub output_buffer_size: u32,
    /// Output buffer bytes filled.
    pub output_buffer_fullness: u32,
    /// Elapsed track seconds.
    pub elapsed_seconds: u32,
    /// Power supply voltage (legacy).
    pub voltage: u16,
    /// Elapsed track milliseconds (0 when not supported).
    pub elapsed_milliseconds: u32,
    /// Echoed server timestamp.
    pub server_timestamp: u32,
    /// Decoder or stream error code.
    pub error_code: u16,
}

impl Stat {
    /// The 4-byte event code as ASCII text when valid UTF-8.
    pub fn event_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.event).ok()
    }

    /// Elapsed playback position in milliseconds, preferring the millisecond field.
    pub fn elapsed_ms(&self) -> u64 {
        if self.elapsed_milliseconds > 0 {
            u64::from(self.elapsed_milliseconds)
        } else {
            u64::from(self.elapsed_seconds).saturating_mul(1000)
        }
    }
}

/// Player setting reply (`SETD`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setd {
    /// Setting identifier (`0` is the player name).
    pub id: u8,
    /// Setting bytes.
    pub data: Vec<u8>,
}

impl Setd {
    /// The player name when `id == 0` and non-empty, sanitized for display.
    pub fn name(&self) -> Option<String> {
        if self.id != 0 {
            return None;
        }
        let trimmed = self.data.strip_suffix(&[0]).unwrap_or(&self.data);
        let s = plain(&String::from_utf8_lossy(trimmed));
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_owned())
    }
}

/// Stream start (`strm` command `'s'`) parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrmStart<'a> {
    /// Autostart flag (`b'1'` start after buffering, `b'3'` direct streaming).
    pub autostart: u8,
    /// Codec format byte (`b'f'` FLAC, `b'p'` raw PCM).
    pub format: u8,
    /// PCM sample size byte (`b'?'` for FLAC; `b'0'` 8-bit, `b'1'` 16, `b'2'` 24, `b'3'` 32).
    pub pcm_sample_size: u8,
    /// PCM sample rate byte (`b'?'` for FLAC; ASCII code from [`pcm_rate_code`]).
    pub pcm_sample_rate: u8,
    /// PCM channel byte (`b'?'` for FLAC; `b'1'` mono, `b'2'` stereo).
    pub pcm_channels: u8,
    /// PCM endianness byte (`b'?'` for FLAC; `b'1'` little-endian, `b'0'` big-endian).
    pub pcm_endianness: u8,
    /// Stream buffer threshold in KB before starting playback.
    pub threshold: u8,
    /// HTTP port serving the stream.
    pub server_port: u16,
    /// Big-endian IPv4 address, or `0` to pull from the SlimProto server's IP.
    pub server_ip: u32,
    /// HTTP request string (for example `GET /m/token.flac HTTP/1.0\r\n\r\n`).
    pub request: &'a str,
}

/// Raw PCM slice inside a WAV file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavSlice {
    /// Byte offset of the `data` chunk payload.
    pub data_offset: u64,
    /// Byte length of the `data` chunk payload.
    pub data_len: u64,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u16,
    /// Bits per sample.
    pub bits_per_sample: u16,
    /// WAVE format tag (`1` for integer PCM).
    pub audio_format: u16,
}

fn read_u16_be(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn read_u32_be(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_be(b: &[u8], at: usize) -> Option<u64> {
    let s = b.get(at..at + 8)?;
    Some(u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

/// Takes one player-to-server frame from the front of `buf`.
///
/// Returns `Ok(None)` when more bytes are needed, and `Err(Error::Protocol(_))` when the
/// declared payload length exceeds [`MAX_PACKET`] or a known packet is malformed.
pub fn take_packet(buf: &mut Vec<u8>) -> Result<Option<Packet>> {
    if buf.len() < 8 {
        return Ok(None);
    }
    let opcode = [buf[0], buf[1], buf[2], buf[3]];
    let len = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    if len > MAX_PACKET {
        return Err(Error::Protocol(format!("SlimProto packet of {len} bytes exceeds limit")));
    }
    let total = 8usize.checked_add(len).ok_or_else(|| Error::Protocol("length overflow".to_owned()))?;
    if buf.len() < total {
        return Ok(None);
    }
    let packet = parse_packet(opcode, &buf[8..total]);
    buf.drain(..total);
    packet.map(Some)
}

/// Parses one complete player-to-server packet given its 4-byte opcode and payload.
pub fn parse_packet(opcode: [u8; 4], payload: &[u8]) -> Result<Packet> {
    match &opcode {
        b"HELO" => parse_helo(payload).map(Packet::Helo),
        b"STAT" => parse_stat(payload).map(Packet::Stat),
        b"SETD" => parse_setd(payload).map(Packet::Setd),
        b"BYE!" => Ok(Packet::Bye(payload.first().copied().unwrap_or(0))),
        b"DSCO" => Ok(Packet::Dsco(payload.first().copied().unwrap_or(0))),
        b"RESP" => Ok(Packet::Resp(payload.to_vec())),
        _ => Ok(Packet::Other { opcode, payload: payload.to_vec() }),
    }
}

fn parse_helo(p: &[u8]) -> Result<Helo> {
    if p.len() < 10 {
        return Err(Error::Protocol("HELO packet too short".to_owned()));
    }
    let device_id = p[0];
    let revision = p[1];
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&p[2..8]);
    // Revision 0/older players may omit the UUID (starts directly at wlan_channellist).
    let (uuid, rest) = if p.len() >= 36 {
        let mut u = [0u8; 16];
        u.copy_from_slice(&p[8..24]);
        (u, &p[24..])
    } else {
        ([0u8; 16], &p[8..])
    };
    let wlan_channellist = read_u16_be(rest, 0).unwrap_or(0);
    let bytes_received = read_u64_be(rest, 2).unwrap_or(0);
    let lang = rest.get(10..12).map(|b| plain(&String::from_utf8_lossy(b))).unwrap_or_default();
    let caps_bytes = rest.get(12..).unwrap_or(&[]);
    let caps_text = plain(&String::from_utf8_lossy(caps_bytes));
    let capabilities = parse_capabilities(&caps_text);
    Ok(Helo { device_id, revision, mac, uuid, wlan_channellist, bytes_received, lang, capabilities })
}

fn parse_capabilities(s: &str) -> Vec<(String, Option<String>)> {
    s.split(',')
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .take(128)
        .map(|tok| match tok.split_once('=') {
            Some((k, v)) => (k.trim().to_owned(), Some(v.trim().to_owned())),
            None => (tok.to_owned(), None),
        })
        .collect()
}

fn parse_stat(p: &[u8]) -> Result<Stat> {
    if p.len() < 47 {
        return Err(Error::Protocol("STAT packet too short".to_owned()));
    }
    let event = [p[0], p[1], p[2], p[3]];
    let num_crlf = p[4];
    let mas_initialized = p[5];
    let mas_mode = p[6];
    let stream_buffer_size = read_u32_be(p, 7).unwrap_or(0);
    let stream_buffer_fullness = read_u32_be(p, 11).unwrap_or(0);
    let bytes_received = read_u64_be(p, 15).unwrap_or(0);
    let signal_strength = read_u16_be(p, 23).unwrap_or(0);
    let jiffies = read_u32_be(p, 25).unwrap_or(0);
    let output_buffer_size = read_u32_be(p, 29).unwrap_or(0);
    let output_buffer_fullness = read_u32_be(p, 33).unwrap_or(0);
    let elapsed_seconds = read_u32_be(p, 37).unwrap_or(0);
    let voltage = read_u16_be(p, 41).unwrap_or(0);
    let elapsed_milliseconds = read_u32_be(p, 43).unwrap_or(0);
    let server_timestamp = read_u32_be(p, 47).unwrap_or(0);
    let error_code = read_u16_be(p, 51).unwrap_or(0);
    Ok(Stat {
        event,
        num_crlf,
        mas_initialized,
        mas_mode,
        stream_buffer_size,
        stream_buffer_fullness,
        bytes_received,
        signal_strength,
        jiffies,
        output_buffer_size,
        output_buffer_fullness,
        elapsed_seconds,
        voltage,
        elapsed_milliseconds,
        server_timestamp,
        error_code,
    })
}

fn parse_setd(p: &[u8]) -> Result<Setd> {
    let Some((&id, rest)) = p.split_first() else {
        return Err(Error::Protocol("SETD packet empty".to_owned()));
    };
    Ok(Setd { id, data: rest.to_vec() })
}

/// Wraps an opcode and payload in the server-to-player 2-byte big-endian length prefix.
pub fn encode_frame(opcode: [u8; 4], payload: &[u8]) -> Result<Vec<u8>> {
    let body_len = 4usize
        .checked_add(payload.len())
        .filter(|&n| n <= MAX_OUT_FRAME)
        .ok_or_else(|| Error::Protocol("outbound SlimProto frame too large".to_owned()))?;
    let mut out = Vec::with_capacity(2 + body_len);
    out.extend_from_slice(&(body_len as u16).to_be_bytes());
    out.extend_from_slice(&opcode);
    out.extend_from_slice(payload);
    Ok(out)
}

/// Encodes a `strm` `'s'` (start) frame.
pub fn encode_strm_start(cfg: &StrmStart<'_>) -> Result<Vec<u8>> {
    let mut p = Vec::with_capacity(24 + cfg.request.len());
    p.push(b's');
    p.push(cfg.autostart);
    p.push(cfg.format);
    p.push(cfg.pcm_sample_size);
    p.push(cfg.pcm_sample_rate);
    p.push(cfg.pcm_channels);
    p.push(cfg.pcm_endianness);
    p.push(cfg.threshold);
    p.push(0); // spdif_enable (auto)
    p.push(0); // transition_period
    p.push(b'0'); // transition_type (none)
    p.push(0); // flags
    p.push(0); // output_threshold
    p.push(0); // slaves
    p.extend_from_slice(&0u32.to_be_bytes()); // replay_gain
    p.extend_from_slice(&cfg.server_port.to_be_bytes());
    p.extend_from_slice(&cfg.server_ip.to_be_bytes());
    p.extend_from_slice(cfg.request.as_bytes());
    encode_frame(*b"strm", &p)
}

/// Encodes a `strm` control frame (`'q'` stop, `'f'` flush, `'p'` pause, `'u'` unpause, `'t'` timing).
pub fn encode_strm_control(command: u8, replay_gain: u32) -> Vec<u8> {
    let mut p = [0u8; 24];
    p[0] = command;
    p[1..7].fill(b'0');
    p[10] = b'0';
    p[14..18].copy_from_slice(&replay_gain.to_be_bytes());
    let mut out = Vec::with_capacity(30);
    out.extend_from_slice(&28u16.to_be_bytes());
    out.extend_from_slice(b"strm");
    out.extend_from_slice(&p);
    out
}

/// Encodes an `audg` (audio gain / volume) frame.
///
/// `gain_left` and `gain_right` are 16.16 fixed-point multipliers ([`UNITY_GAIN`] is 0 dB).
pub fn encode_audg(gain_left: u32, gain_right: u32, digital_volume: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(&22u16.to_be_bytes());
    out.extend_from_slice(b"audg");
    out.extend_from_slice(&0u32.to_be_bytes()); // old_gainL
    out.extend_from_slice(&0u32.to_be_bytes()); // old_gainR
    out.push(u8::from(digital_volume)); // adjust / dvc flag
    out.push(255); // preamp (0 dB / default)
    out.extend_from_slice(&gain_left.to_be_bytes());
    out.extend_from_slice(&gain_right.to_be_bytes());
    out
}

/// Encodes an `aude` (audio enable) frame enabling S/PDIF and DAC outputs.
pub fn encode_aude(spdif: bool, dac: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    out.extend_from_slice(&6u16.to_be_bytes());
    out.extend_from_slice(b"aude");
    out.push(u8::from(spdif));
    out.push(u8::from(dac));
    out
}

/// Encodes a `SETD` query frame asking the player for setting `id` (`0` = player name).
pub fn encode_setd_query(id: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(7);
    out.extend_from_slice(&5u16.to_be_bytes());
    out.extend_from_slice(b"SETD");
    out.push(id);
    out
}

/// Converts decibel volume, stereo balance (`-1.0..=1.0`), and mute into SlimProto 16.16 gains.
///
/// Unity (`0.0 dB`, centered, unmuted) yields exact `(UNITY_GAIN, UNITY_GAIN)`.
pub fn volume_to_gains(volume_db: f32, balance: f32, muted: bool) -> (u32, u32) {
    if muted || !volume_db.is_finite() {
        return (0, 0);
    }
    let bal = if balance.is_finite() { balance.clamp(-1.0, 1.0) } else { 0.0 };
    let db = f64::from(volume_db.min(0.0));
    let base = if db == 0.0 { 1.0 } else { 10.0f64.powf(db / 20.0) };
    let left_scale = if bal > 0.0 { 1.0 - f64::from(bal) } else { 1.0 };
    let right_scale = if bal < 0.0 { 1.0 + f64::from(bal) } else { 1.0 };
    let to_fp =
        |s: f64| -> u32 { (s * f64::from(UNITY_GAIN)).round().clamp(0.0, f64::from(UNITY_GAIN)) as u32 };
    (to_fp(base * left_scale), to_fp(base * right_scale))
}

/// SlimProto `pcm_sample_rate` ASCII code for standard raw PCM rates (`'0'`..`'9'`).
pub fn pcm_rate_code(rate: u32) -> Option<u8> {
    match rate {
        11_025 => Some(b'0'),
        22_050 => Some(b'1'),
        32_000 => Some(b'2'),
        44_100 => Some(b'3'),
        48_000 => Some(b'4'),
        8_000 => Some(b'5'),
        12_000 => Some(b'6'),
        16_000 => Some(b'7'),
        24_000 => Some(b'8'),
        96_000 => Some(b'9'),
        _ => None,
    }
}

/// SlimProto `pcm_sample_size` ASCII code for integer sample widths.
pub fn pcm_size_code(bits: u16) -> Option<u8> {
    match bits {
        8 => Some(b'0'),
        16 => Some(b'1'),
        24 => Some(b'2'),
        32 => Some(b'3'),
        _ => None,
    }
}

/// Returns true when `datagram` is an extended SlimProto UDP discovery probe (`'e'`).
pub fn is_discovery_probe(datagram: &[u8]) -> bool {
    datagram.first() == Some(&b'e')
}

/// Builds an extended SlimProto UDP discovery reply (`'E'`).
pub fn encode_discovery_reply(server_name: &str, version: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.push(b'E');
    let push_tlv = |buf: &mut Vec<u8>, tag: &[u8; 4], val: &str| {
        let bytes = val.as_bytes();
        let len = bytes.len().min(u8::MAX as usize);
        buf.extend_from_slice(tag);
        buf.push(len as u8);
        buf.extend_from_slice(&bytes[..len]);
    };
    push_tlv(&mut out, b"NAME", server_name);
    push_tlv(&mut out, b"VERS", version);
    out
}

/// Scans a RIFF/WAVE stream for integer PCM metadata and the `data` chunk byte slice.
///
/// Returns `None` for non-WAVE files, non-integer PCM, or malformed headers.
pub fn parse_wav_data_slice<R: Read + Seek>(reader: &mut R) -> Option<WavSlice> {
    let file_len = reader.seek(SeekFrom::End(0)).ok()?;
    reader.seek(SeekFrom::Start(0)).ok()?;
    let mut riff = [0u8; 12];
    reader.read_exact(&mut riff).ok()?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return None;
    }
    let mut fmt_info: Option<(u16, u16, u32, u16)> = None;
    let mut pos = 12u64;
    for _ in 0..MAX_WAV_CHUNKS {
        if pos.checked_add(8)? > file_len {
            break;
        }
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 8];
        reader.read_exact(&mut hdr).ok()?;
        let id = &hdr[0..4];
        let size = u64::from(u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]));
        let payload = pos.checked_add(8)?;
        if payload.checked_add(size)? > file_len {
            return None;
        }
        if id == b"fmt " && size >= 16 {
            let mut fmt = [0u8; 16];
            reader.read_exact(&mut fmt).ok()?;
            let audio_format = u16::from_le_bytes([fmt[0], fmt[1]]);
            let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
            let sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
            let bits_per_sample = u16::from_le_bytes([fmt[14], fmt[15]]);
            fmt_info = Some((audio_format, channels, sample_rate, bits_per_sample));
        } else if id == b"data" {
            let (audio_format, channels, sample_rate, bits_per_sample) = fmt_info?;
            return Some(WavSlice {
                data_offset: payload,
                data_len: size,
                sample_rate,
                channels,
                bits_per_sample,
                audio_format,
            });
        }
        // RIFF chunks are padded to an even byte boundary.
        pos = payload.checked_add(size)?.checked_add(size & 1)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_helo_with_uuid_and_caps() {
        let mut p = Vec::new();
        p.push(12); // device_id
        p.push(0); // revision
        p.extend_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01]);
        p.extend_from_slice(&[1u8; 16]); // uuid
        p.extend_from_slice(&0u16.to_be_bytes()); // wlan
        p.extend_from_slice(&0u64.to_be_bytes()); // bytes_received
        p.extend_from_slice(b"EN");
        p.extend_from_slice(b"Model=squeezelite,ModelName=Living Room,MaxSampleRate=192000,flc,pcm");
        let mut frame = Vec::new();
        frame.extend_from_slice(b"HELO");
        frame.extend_from_slice(&(p.len() as u32).to_be_bytes());
        frame.extend_from_slice(&p);
        let Packet::Helo(h) = take_packet(&mut frame).unwrap().unwrap() else {
            panic!("expected HELO");
        };
        assert_eq!(h.device_id, 12);
        assert_eq!(h.mac_string(), "aa:bb:cc:dd:ee:01");
        assert_eq!(h.model(), Some("Living Room"));
        assert_eq!(h.max_sample_rate(), Some(192_000));
        assert!(h.supports_codec("flc"));
        assert!(h.supports_codec("pcm"));
        assert!(!h.supports_codec("dsd"));
        assert!(frame.is_empty());
    }

    #[test]
    fn parses_stat_and_elapsed_ms() {
        let mut p = vec![0u8; 53];
        p[0..4].copy_from_slice(b"STMt");
        p[25..29].copy_from_slice(&12345u32.to_be_bytes());
        p[37..41].copy_from_slice(&12u32.to_be_bytes());
        p[43..47].copy_from_slice(&12_345u32.to_be_bytes());
        p[47..51].copy_from_slice(&999u32.to_be_bytes());
        let Packet::Stat(s) = parse_packet(*b"STAT", &p).unwrap() else {
            panic!("expected STAT");
        };
        assert_eq!(s.event_str(), Some("STMt"));
        assert_eq!(s.jiffies, 12345);
        assert_eq!(s.elapsed_ms(), 12_345);
        assert_eq!(s.server_timestamp, 999);
    }

    #[test]
    fn rejects_oversized_and_short_packets() {
        let mut big = Vec::new();
        big.extend_from_slice(b"RESP");
        big.extend_from_slice(&((MAX_PACKET + 1) as u32).to_be_bytes());
        assert!(take_packet(&mut big).is_err());
        assert!(parse_packet(*b"HELO", &[0; 4]).is_err());
        assert!(parse_packet(*b"STAT", &[0; 10]).is_err());
        assert!(parse_packet(*b"SETD", &[]).is_err());
    }

    #[test]
    fn encodes_strm_audg_and_unity_volume() {
        let start = encode_strm_start(&StrmStart {
            autostart: b'1',
            format: b'f',
            pcm_sample_size: b'?',
            pcm_sample_rate: b'?',
            pcm_channels: b'?',
            pcm_endianness: b'?',
            threshold: 16,
            server_port: 4000,
            server_ip: 0,
            request: "GET /m/abc.flac HTTP/1.0\r\n\r\n",
        })
        .unwrap();
        let len = u16::from_be_bytes([start[0], start[1]]) as usize;
        assert_eq!(len, start.len() - 2);
        assert_eq!(&start[2..6], b"strm");
        assert_eq!(&start[6..9], b"s1f");
        assert_eq!(u16::from_be_bytes([start[24], start[25]]), 4000);
        assert_eq!(u32::from_be_bytes([start[26], start[27], start[28], start[29]]), 0);
        assert_eq!(&start[30..], b"GET /m/abc.flac HTTP/1.0\r\n\r\n");

        let (l, r) = volume_to_gains(0.0, 0.0, false);
        assert_eq!((l, r), (UNITY_GAIN, UNITY_GAIN));
        assert_eq!(volume_to_gains(-6.0, 0.0, true), (0, 0));
        let (l6, r6) = volume_to_gains(-6.0206, 0.0, false);
        assert!((i64::from(l6) - 32768).abs() <= 4);
        assert_eq!(l6, r6);
        let (lb, rb) = volume_to_gains(0.0, 0.5, false);
        assert_eq!(rb, UNITY_GAIN);
        assert_eq!(lb, UNITY_GAIN / 2);

        let audg = encode_audg(UNITY_GAIN, UNITY_GAIN, true);
        assert_eq!(u16::from_be_bytes([audg[0], audg[1]]), 22);
        assert_eq!(&audg[2..6], b"audg");
        assert_eq!(audg.len(), 24);
    }

    #[test]
    fn setd_name_strips_control_chars_and_nul() {
        let s = Setd { id: 0, data: b"Kitchen\x1b[2J\0".to_vec() };
        assert_eq!(s.name().as_deref(), Some("Kitchen[2J"));
        assert_eq!(Setd { id: 1, data: b"ignored".to_vec() }.name(), None);
    }

    #[test]
    fn parses_wav_slice_and_handles_padding() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&0u32.to_le_bytes()); // filled below
        wav.extend_from_slice(b"WAVE");
        // Odd-sized junk chunk (must skip 1 pad byte)
        wav.extend_from_slice(b"JUNK");
        wav.extend_from_slice(&3u32.to_le_bytes());
        wav.extend_from_slice(b"abc\0");
        // fmt chunk (16 bytes, PCM 44100 Hz 2 ch 16-bit)
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        // data chunk
        let data_header = wav.len();
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&8u32.to_le_bytes());
        wav.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let riff_size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_size.to_le_bytes());

        let slice = parse_wav_data_slice(&mut Cursor::new(&wav)).unwrap();
        assert_eq!(slice.data_offset, (data_header + 8) as u64);
        assert_eq!(slice.data_len, 8);
        assert_eq!(slice.sample_rate, 44_100);
        assert_eq!(slice.channels, 2);
        assert_eq!(slice.bits_per_sample, 16);
        assert_eq!(slice.audio_format, 1);
    }

    #[test]
    fn discovery_probe_and_reply() {
        assert!(is_discovery_probe(b"eIPAD\0NAME\0"));
        assert!(!is_discovery_probe(b"d\0\x04\x01"));
        let r = encode_discovery_reply("dsdamp", "0.1");
        assert_eq!(r[0], b'E');
        assert_eq!(&r[1..6], b"NAME\x06");
        assert_eq!(&r[6..12], b"dsdamp");
    }

    #[test]
    fn pcm_codes_cover_standard_rates_and_widths() {
        assert_eq!(pcm_size_code(8), Some(b'0'));
        assert_eq!(pcm_size_code(16), Some(b'1'));
        assert_eq!(pcm_size_code(24), Some(b'2'));
        assert_eq!(pcm_size_code(32), Some(b'3'));
        assert_eq!(pcm_size_code(64), None);

        for (rate, code) in [
            (11_025, b'0'),
            (22_050, b'1'),
            (32_000, b'2'),
            (44_100, b'3'),
            (48_000, b'4'),
            (8_000, b'5'),
            (12_000, b'6'),
            (16_000, b'7'),
            (24_000, b'8'),
            (96_000, b'9'),
        ] {
            assert_eq!(pcm_rate_code(rate), Some(code), "{rate}");
        }
        assert_eq!(pcm_rate_code(88_200), None);
        assert_eq!(pcm_rate_code(192_000), None);
    }
}
