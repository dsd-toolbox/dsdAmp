//! Minimal RFC 6455 unencrypted WebSocket (`ws://`) client over `std::net::TcpStream`.
//!
//! Used exclusively for Roon Core's extension API endpoint (`ws://<host>:<http_port>/api`).
//! Includes a self-contained FIPS 180-4 SHA-1 and base64 encoder for verifying
//! `Sec-WebSocket-Accept`, avoiding any extra crate dependency. All reads are bounded by
//! [`MAX_FRAME`] and never panic.

use crate::error::{Error, Result, unreachable_io};
use crate::http::random_u64;
use std::io::{BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// RFC 6455 GUID appended to `Sec-WebSocket-Key` when computing `Sec-WebSocket-Accept`.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// Maximum HTTP upgrade header length accepted.
const MAX_HANDSHAKE: usize = 8 * 1024;
/// Largest reassembled WebSocket message accepted.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
/// Largest control frame payload allowed by RFC 6455.
const MAX_CONTROL_PAYLOAD: usize = 125;

/// A WebSocket frame opcode.
const OP_CONT: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// An incoming WebSocket frame header parsed from a byte slice (exposed for fuzzing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// FIN bit.
    pub fin: bool,
    /// Opcode (low 4 bits).
    pub opcode: u8,
    /// Whether the payload is masked.
    pub masked: bool,
    /// Masking key, if `masked`.
    pub mask: [u8; 4],
    /// Payload length in bytes.
    pub payload_len: u64,
    /// Header length in bytes.
    pub header_len: usize,
}

/// Parses an RFC 6455 frame header from `buf`; `Ok(None)` if more bytes are needed.
pub fn parse_frame_header(buf: &[u8]) -> Result<Option<FrameHeader>> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let rsv = buf[0] & 0x70;
    if rsv != 0 {
        return Err(Error::Protocol("unexpected WebSocket RSV bits".to_owned()));
    }
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let len7 = buf[1] & 0x7f;
    let mut at = 2usize;
    let payload_len = match len7 {
        0..=125 => u64::from(len7),
        126 => {
            if buf.len() < at + 2 {
                return Ok(None);
            }
            let n = u16::from_be_bytes([buf[at], buf[at + 1]]);
            at += 2;
            u64::from(n)
        }
        127 => {
            if buf.len() < at + 8 {
                return Ok(None);
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&buf[at..at + 8]);
            at += 8;
            let n = u64::from_be_bytes(b);
            if n >> 63 != 0 {
                return Err(Error::Protocol("invalid 64-bit WebSocket length".to_owned()));
            }
            n
        }
        _ => return Err(Error::Protocol("invalid WebSocket length byte".to_owned())),
    };
    let mut mask = [0u8; 4];
    if masked {
        if buf.len() < at + 4 {
            return Ok(None);
        }
        mask.copy_from_slice(&buf[at..at + 4]);
        at += 4;
    }
    Ok(Some(FrameHeader { fin, opcode, masked, mask, payload_len, header_len: at }))
}

/// A message received from the WebSocket server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsEvent {
    /// Complete binary or text message payload.
    Message(Vec<u8>),
    /// Ping payload that should be echoed back as a pong.
    Ping(Vec<u8>),
    /// Clean close frame from the server.
    Close,
}

/// Reading half of a connected WebSocket.
#[derive(Debug)]
pub struct WsReader {
    stream: BufReader<TcpStream>,
}

/// Writing half of a connected WebSocket.
#[derive(Debug)]
pub struct WsWriter {
    stream: TcpStream,
}

/// Connects to `ws://<authority><path>` and completes the RFC 6455 upgrade handshake.
pub fn connect(authority: &str, path: &str, timeout: Duration) -> Result<(WsReader, WsWriter)> {
    let deadline = Instant::now() + timeout;
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| Error::OutputUnavailable("WebSocket handshake timed out".to_owned()))
    };
    let addr = authority
        .to_socket_addrs()
        .map_err(unreachable_io)?
        .next()
        .ok_or_else(|| Error::OutputUnavailable(format!("no address for {authority}")))?;
    let mut stream = TcpStream::connect_timeout(&addr, left()?).map_err(unreachable_io)?;
    let _ = stream.set_nodelay(true);
    stream.set_write_timeout(Some(left()?))?;

    let mut nonce = [0u8; 16];
    nonce[..8].copy_from_slice(&random_u64().to_le_bytes());
    nonce[8..].copy_from_slice(&random_u64().to_le_bytes());
    let key = base64_encode(&nonce);
    let expected_accept = compute_accept(&key);

    let req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {authority}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).map_err(unreachable_io)?;
    stream.flush().map_err(unreachable_io)?;

    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    let head_end = loop {
        stream.set_read_timeout(Some(left()?))?;
        let n = stream.read(&mut byte).map_err(unreachable_io)?;
        if n == 0 {
            return Err(Error::Protocol("WebSocket handshake closed early".to_owned()));
        }
        buf.push(byte[0]);
        if buf.len() > MAX_HANDSHAKE {
            return Err(Error::Protocol("WebSocket handshake response too long".to_owned()));
        }
        if buf.ends_with(b"\r\n\r\n") {
            break buf.len() - 4;
        }
    };
    verify_handshake(&buf[..head_end], &expected_accept)?;

    let read_stream = stream.try_clone()?;
    Ok((WsReader { stream: BufReader::new(read_stream) }, WsWriter { stream }))
}

fn verify_handshake(head: &[u8], expected_accept: &str) -> Result<()> {
    let text =
        std::str::from_utf8(head).map_err(|_| Error::Protocol("non-UTF-8 WebSocket handshake".to_owned()))?;
    let mut lines = text.split("\r\n");
    let status = lines.next().unwrap_or_default();
    if !status.starts_with("HTTP/1.1 101") {
        return Err(Error::Protocol(format!("WebSocket upgrade rejected: {status}")));
    }
    let mut accept = None;
    let mut upgrade_ok = false;
    let mut conn_ok = false;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let kl = k.trim().to_ascii_lowercase();
        let vt = v.trim();
        match kl.as_str() {
            "sec-websocket-accept" => accept = Some(vt),
            "upgrade" => upgrade_ok = vt.eq_ignore_ascii_case("websocket"),
            "connection" => {
                conn_ok = vt.split(',').any(|p| p.trim().eq_ignore_ascii_case("upgrade"));
            }
            _ => {}
        }
    }
    if !upgrade_ok || !conn_ok || accept != Some(expected_accept) {
        return Err(Error::Protocol("invalid WebSocket upgrade headers".to_owned()));
    }
    Ok(())
}

impl WsReader {
    /// Sets the read timeout on the underlying TCP stream.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.stream.get_ref().set_read_timeout(timeout)?;
        Ok(())
    }

    /// Reads the next WebSocket event. Returns `Err(Error::Io)` with `WouldBlock`/`TimedOut`
    /// when a read timeout expires between frames.
    pub fn read_event(&mut self) -> Result<WsEvent> {
        let mut msg = Vec::new();
        let mut in_frag = false;
        loop {
            let hdr = self.read_header()?;
            if hdr.masked {
                return Err(Error::Protocol("server sent a masked WebSocket frame".to_owned()));
            }
            let is_ctrl = hdr.opcode >= 0x8;
            if is_ctrl && (!hdr.fin || hdr.payload_len > MAX_CONTROL_PAYLOAD as u64) {
                return Err(Error::Protocol("invalid WebSocket control frame".to_owned()));
            }
            let len = usize::try_from(hdr.payload_len)
                .ok()
                .filter(|&n| n <= MAX_FRAME)
                .ok_or_else(|| Error::Protocol("WebSocket frame too large".to_owned()))?;
            let mut payload = vec![0u8; len];
            if len > 0 {
                self.stream.read_exact(&mut payload).map_err(|e| {
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                        Error::Io(e)
                    } else {
                        unreachable_io(e)
                    }
                })?;
            }
            match hdr.opcode {
                OP_PING => return Ok(WsEvent::Ping(payload)),
                OP_PONG => continue,
                OP_CLOSE => return Ok(WsEvent::Close),
                OP_TEXT | OP_BINARY => {
                    if in_frag {
                        return Err(Error::Protocol("nested WebSocket data frame".to_owned()));
                    }
                    if hdr.fin {
                        return Ok(WsEvent::Message(payload));
                    }
                    msg = payload;
                    in_frag = true;
                }
                OP_CONT => {
                    if !in_frag {
                        return Err(Error::Protocol("unexpected WebSocket continuation".to_owned()));
                    }
                    if msg.len().saturating_add(payload.len()) > MAX_FRAME {
                        return Err(Error::Protocol("fragmented WebSocket message too large".to_owned()));
                    }
                    msg.extend_from_slice(&payload);
                    if hdr.fin {
                        return Ok(WsEvent::Message(msg));
                    }
                }
                _ => return Err(Error::Protocol(format!("unknown WebSocket opcode {}", hdr.opcode))),
            }
        }
    }

    fn read_header(&mut self) -> Result<FrameHeader> {
        let mut head = [0u8; 14];
        let mut filled = 0usize;
        let read_exact_at = |s: &mut BufReader<TcpStream>, buf: &mut [u8]| -> Result<()> {
            s.read_exact(buf).map_err(|e| {
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                    Error::Io(e)
                } else {
                    unreachable_io(e)
                }
            })
        };
        read_exact_at(&mut self.stream, &mut head[..2])?;
        filled += 2;
        let len7 = head[1] & 0x7f;
        let extra = match len7 {
            126 => 2,
            127 => 8,
            _ => 0,
        } + if head[1] & 0x80 != 0 { 4 } else { 0 };
        if extra > 0 {
            read_exact_at(&mut self.stream, &mut head[filled..filled + extra])?;
            filled += extra;
        }
        parse_frame_header(&head[..filled])?
            .ok_or_else(|| Error::Protocol("incomplete WebSocket header".to_owned()))
    }
}

impl WsWriter {
    /// Sends a masked binary WebSocket frame (used by Roon's MOO transport).
    pub fn send_binary(&mut self, payload: &[u8]) -> Result<()> {
        self.send_frame(OP_BINARY, payload)
    }

    /// Sends a masked pong frame echoing `payload`.
    pub fn send_pong(&mut self, payload: &[u8]) -> Result<()> {
        let end = payload.len().min(MAX_CONTROL_PAYLOAD);
        self.send_frame(OP_PONG, &payload[..end])
    }

    /// Sends a masked close frame.
    pub fn send_close(&mut self) -> Result<()> {
        self.send_frame(OP_CLOSE, &[])
    }

    /// Shuts down the underlying TCP socket to wake the reader thread.
    pub fn shutdown(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x80 | opcode);
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = (random_u64() as u32).to_ne_bytes();
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.stream.write_all(&frame).map_err(unreachable_io)?;
        self.stream.flush().map_err(unreachable_io)?;
        Ok(())
    }
}

/// Computes the RFC 6455 `Sec-WebSocket-Accept` value for `client_key`.
pub fn compute_accept(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    base64_encode(&sha1(&input))
}

/// Standard base64 encoder (RFC 4648, with `=` padding).
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3f) as usize] as char } else { '=' });
    }
    out
}

/// FIPS 180-4 SHA-1, used only for the RFC 6455 `Sec-WebSocket-Accept` handshake check.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for block in msg.chunks_exact(64) {
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            let o = i * 4;
            *slot = u32::from_be_bytes([block[o], block[o + 1], block[o + 2], block[o + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_vector() {
        assert_eq!(compute_accept("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn frame_header_variants() {
        let h = parse_frame_header(&[0x82, 5]).unwrap().unwrap();
        assert!(h.fin && h.opcode == OP_BINARY && !h.masked && h.payload_len == 5 && h.header_len == 2);
        let h = parse_frame_header(&[0x82, 126, 0x01, 0x00]).unwrap().unwrap();
        assert_eq!((h.payload_len, h.header_len), (256, 4));
        assert!(parse_frame_header(&[0x82, 126, 0x01]).unwrap().is_none());
        assert!(parse_frame_header(&[0xC2, 0]).is_err());
        assert!(parse_frame_header(&[0x82, 127, 0x80, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn sha1_standard_vectors() {
        assert_eq!(
            sha1(b""),
            [
                0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60, 0x18,
                0x90, 0xaf, 0xd8, 0x07, 0x09
            ]
        );
        assert_eq!(
            sha1(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50, 0xc2,
                0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ]
        );
    }
}
