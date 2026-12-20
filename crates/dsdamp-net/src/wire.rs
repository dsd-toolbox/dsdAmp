//! Framing for version 1. Integers are little-endian.
//!
//! The layout is `docs/net-protocol.md`. The decoder never allocates more than one maximum
//! message, and a length above that cap is an error rather than a buffer.

use crate::error::{Error, Result};
use crate::format::{MAX_PAYLOAD, Packing};

/// Four bytes each side sends before the first message. The player sends them first.
pub const PREAMBLE: [u8; 4] = *b"DSNE";

/// Protocol version this crate speaks.
pub const VERSION: u16 = 1;

/// Header size in front of every payload.
const HEADER: usize = 6;

/// Reject reasons carried in `ServerHello`.
pub mod reject {
    /// `ClientHello` version is not 1.
    pub const VERSION: u16 = 1;
    /// Bit rate is not one of the ten protocol rates, or the output refused it.
    pub const RATE: u16 = 2;
    /// Channel count is outside 1..=8, or above the output's maximum.
    pub const CHANNELS: u16 = 3;
    /// Packing byte is unknown, or the output refused it.
    pub const PACKING: u16 = 4;
    /// The output could not be opened for the requested layout.
    pub const DEVICE: u16 = 5;
}

/// What an output reports it can play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapsReply {
    /// Packing bits.
    pub packing_mask: u8,
    /// Rate bits.
    pub rate_mask: u16,
    /// Maximum channels.
    pub channels_max: u8,
}

/// Player hello. Fields are raw; the session decides which ones to reject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    /// Protocol version.
    pub version: u16,
    /// DSD bit rate of one channel.
    pub bit_rate: u32,
    /// Channel count as sent.
    pub channels: u8,
    /// Packing byte as sent.
    pub packing: u8,
}

/// Accept or reject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerHello {
    /// Version. 1 when accepted.
    pub version: u16,
    /// Whether the stream may start.
    pub accept: bool,
    /// [`reject`] code, 0 when accepted.
    pub reject: u16,
    /// Largest audio length of one `Data` message. 0 on reject.
    pub max_audio: u32,
    /// Ring size in bytes. 0 on reject.
    pub buffer_bytes: u32,
    /// Packing bits, filled on accept and on reject.
    pub packing_mask: u8,
    /// Rate bits, filled on accept and on reject.
    pub rate_mask: u16,
    /// Maximum channels.
    pub channels_max: u8,
}

/// One `Data` message: a sequence number and the audio bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Data {
    /// Message index, starting at 0.
    pub sequence: u64,
    /// Packed audio. Not a byte offset.
    pub audio: Vec<u8>,
}

/// Underrun report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// Buffer underruns so far.
    pub buffer_underruns: u64,
    /// Clock underruns so far.
    pub clock_underruns: u64,
    /// Bytes still in the ring.
    pub buffer_fill: u32,
    /// Nominal audio bytes per second.
    pub byte_rate: u32,
}

/// End of a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finished {
    /// Audio bytes written. Silence and a discarded tail are not included.
    pub bytes: u64,
    /// Buffer underruns.
    pub buffer_underruns: u64,
    /// Clock underruns.
    pub clock_underruns: u64,
}

/// One decoded message.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Message {
    /// Player offers a layout.
    ClientHello(Hello),
    /// Endpoint accepts or rejects.
    ServerHello(ServerHello),
    /// Endpoint grants `credit` more audio bytes.
    Pull {
        /// Additional bytes the player may send.
        credit: u32,
    },
    /// Player audio.
    Data(Data),
    /// Underrun counts.
    Status(Status),
    /// Player has no more audio. The tail is played.
    Finish,
    /// Stream ended.
    Finished(Finished),
    /// Fatal code. The connection closes after it.
    Error {
        /// Protocol error code.
        code: u16,
    },
    /// Player asks what the output can take.
    Caps,
    /// Answer to [`Message::Caps`].
    CapsReply(CapsReply),
    /// Player drops the tail.
    Abort,
}

/// Streaming decoder. One fixed buffer; a payload longer than 65,536 bytes is refused.
#[derive(Debug)]
pub struct Decoder {
    buf: Vec<u8>,
    need: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    /// Empty decoder.
    pub fn new() -> Self {
        Self { buf: Vec::with_capacity(HEADER + MAX_PAYLOAD), need: 0 }
    }

    /// Decode every complete message in `input`. A partial message stays buffered.
    pub fn push(&mut self, mut input: &[u8]) -> Result<Vec<Message>> {
        let mut out = Vec::new();
        loop {
            if self.need == 0 {
                if self.buf.len() < HEADER {
                    let n = (HEADER - self.buf.len()).min(input.len());
                    if n == 0 {
                        break;
                    }
                    self.buf.extend_from_slice(&input[..n]);
                    input = &input[n..];
                    if self.buf.len() < HEADER {
                        break;
                    }
                }
                let plen = read_u32(&self.buf, 0)? as usize;
                if plen > MAX_PAYLOAD {
                    return Err(Error::Malformed);
                }
                self.need = HEADER + plen;
            }
            if self.buf.len() < self.need {
                let n = (self.need - self.buf.len()).min(input.len());
                if n == 0 {
                    break;
                }
                self.buf.extend_from_slice(&input[..n]);
                input = &input[n..];
            }
            if self.buf.len() >= self.need && self.need >= HEADER {
                let msg = decode_frame(&self.buf[..self.need])?;
                out.push(msg);
                self.buf.clear();
                self.need = 0;
                if input.is_empty() {
                    break;
                }
            }
        }
        Ok(out)
    }
}

/// Append one message. Refuses a `Data` payload that does not fit.
pub fn encode(msg: &Message, out: &mut Vec<u8>) -> Result<()> {
    let start = out.len();
    out.extend_from_slice(&[0; HEADER]);
    match msg {
        Message::ClientHello(h) => {
            put_u16(out, h.version);
            put_u32(out, h.bit_rate);
            out.push(h.channels);
            out.push(h.packing);
        }
        Message::ServerHello(h) => {
            put_u16(out, h.version);
            out.push(u8::from(h.accept));
            put_u16(out, h.reject);
            put_u32(out, h.max_audio);
            put_u32(out, h.buffer_bytes);
            out.push(h.packing_mask);
            put_u16(out, h.rate_mask);
            out.push(h.channels_max);
        }
        Message::Pull { credit } => put_u32(out, *credit),
        Message::Data(d) => {
            if d.audio.len() + crate::format::DATA_HEADER > MAX_PAYLOAD {
                out.truncate(start);
                return Err(Error::Malformed);
            }
            put_u64(out, d.sequence);
            out.extend_from_slice(&d.audio);
        }
        Message::Status(s) => {
            put_u64(out, s.buffer_underruns);
            put_u64(out, s.clock_underruns);
            put_u32(out, s.buffer_fill);
            put_u32(out, s.byte_rate);
        }
        Message::Finish | Message::Caps | Message::Abort => {}
        Message::Finished(f) => {
            put_u64(out, f.bytes);
            put_u64(out, f.buffer_underruns);
            put_u64(out, f.clock_underruns);
        }
        Message::Error { code } => put_u16(out, *code),
        Message::CapsReply(c) => {
            out.push(c.packing_mask);
            put_u16(out, c.rate_mask);
            out.push(c.channels_max);
        }
    }
    let plen = out.len() - start - HEADER;
    if plen > MAX_PAYLOAD {
        out.truncate(start);
        return Err(Error::Malformed);
    }
    let len = (plen as u32).to_le_bytes();
    out[start..start + 4].copy_from_slice(&len);
    let typ = type_of(msg).to_le_bytes();
    out[start + 4..start + 6].copy_from_slice(&typ);
    Ok(())
}

fn type_of(msg: &Message) -> u16 {
    match msg {
        Message::ClientHello(_) => 1,
        Message::ServerHello(_) => 2,
        Message::Pull { .. } => 3,
        Message::Data(_) => 4,
        Message::Status(_) => 5,
        Message::Finish => 6,
        Message::Finished(_) => 7,
        Message::Error { .. } => 8,
        Message::Caps => 9,
        Message::CapsReply(_) => 10,
        Message::Abort => 11,
    }
}

fn decode_frame(frame: &[u8]) -> Result<Message> {
    let plen = read_u32(frame, 0)? as usize;
    let typ = read_u16(frame, 4)?;
    let payload = frame.get(HEADER..).ok_or(Error::Malformed)?;
    if payload.len() != plen {
        return Err(Error::Malformed);
    }
    match typ {
        1 => {
            if plen != 8 {
                return Err(Error::Malformed);
            }
            Ok(Message::ClientHello(Hello {
                version: read_u16(payload, 0)?,
                bit_rate: read_u32(payload, 2)?,
                channels: byte_at(payload, 6)?,
                packing: byte_at(payload, 7)?,
            }))
        }
        2 => {
            if plen != 17 {
                return Err(Error::Malformed);
            }
            let flag = byte_at(payload, 2)?;
            if flag > 1 {
                return Err(Error::Malformed);
            }
            Ok(Message::ServerHello(ServerHello {
                version: read_u16(payload, 0)?,
                accept: flag == 1,
                reject: read_u16(payload, 3)?,
                max_audio: read_u32(payload, 5)?,
                buffer_bytes: read_u32(payload, 9)?,
                packing_mask: byte_at(payload, 13)?,
                rate_mask: read_u16(payload, 14)?,
                channels_max: byte_at(payload, 16)?,
            }))
        }
        3 => {
            if plen != 4 {
                return Err(Error::Malformed);
            }
            Ok(Message::Pull { credit: read_u32(payload, 0)? })
        }
        4 => {
            if plen < crate::format::DATA_HEADER {
                return Err(Error::Malformed);
            }
            Ok(Message::Data(Data {
                sequence: read_u64(payload, 0)?,
                audio: payload[crate::format::DATA_HEADER..].to_vec(),
            }))
        }
        5 => {
            if plen != 24 {
                return Err(Error::Malformed);
            }
            Ok(Message::Status(Status {
                buffer_underruns: read_u64(payload, 0)?,
                clock_underruns: read_u64(payload, 8)?,
                buffer_fill: read_u32(payload, 16)?,
                byte_rate: read_u32(payload, 20)?,
            }))
        }
        6 => empty(plen).map(|()| Message::Finish),
        7 => {
            if plen != 24 {
                return Err(Error::Malformed);
            }
            Ok(Message::Finished(Finished {
                bytes: read_u64(payload, 0)?,
                buffer_underruns: read_u64(payload, 8)?,
                clock_underruns: read_u64(payload, 16)?,
            }))
        }
        8 => {
            if plen != 2 {
                return Err(Error::Malformed);
            }
            Ok(Message::Error { code: read_u16(payload, 0)? })
        }
        9 => empty(plen).map(|()| Message::Caps),
        10 => {
            if plen != 4 {
                return Err(Error::Malformed);
            }
            Ok(Message::CapsReply(CapsReply {
                packing_mask: byte_at(payload, 0)?,
                rate_mask: read_u16(payload, 1)?,
                channels_max: byte_at(payload, 3)?,
            }))
        }
        11 => empty(plen).map(|()| Message::Abort),
        _ => Err(Error::Malformed),
    }
}

fn empty(plen: usize) -> Result<()> {
    if plen == 0 { Ok(()) } else { Err(Error::Malformed) }
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn byte_at(buf: &[u8], i: usize) -> Result<u8> {
    buf.get(i).copied().ok_or(Error::Malformed)
}
fn read_u16(buf: &[u8], i: usize) -> Result<u16> {
    let s = buf.get(i..i + 2).ok_or(Error::Malformed)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}
fn read_u32(buf: &[u8], i: usize) -> Result<u32> {
    let s = buf.get(i..i + 4).ok_or(Error::Malformed)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn read_u64(buf: &[u8], i: usize) -> Result<u64> {
    let s = buf.get(i..i + 8).ok_or(Error::Malformed)?;
    let mut b = [0u8; 8];
    b.copy_from_slice(s);
    Ok(u64::from_le_bytes(b))
}

/// Packing named in a hello, when the byte is one of the five layouts.
pub fn hello_packing(hello: &Hello) -> Option<Packing> {
    Packing::from_u8(hello.packing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(msg: &Message) {
        let mut buf = Vec::new();
        encode(msg, &mut buf).unwrap();
        let mut dec = Decoder::new();
        let got = dec.push(&buf).unwrap();
        assert_eq!(got, vec![msg.clone()]);
        let mut split = Decoder::new();
        if buf.len() > 3 {
            assert!(split.push(&buf[..3]).unwrap().is_empty());
            assert_eq!(split.push(&buf[3..]).unwrap(), vec![msg.clone()]);
        }
    }

    #[test]
    fn every_fixed_message_roundtrips() {
        roundtrip(&Message::ClientHello(Hello { version: 1, bit_rate: 11_289_600, channels: 2, packing: 1 }));
        roundtrip(&Message::ServerHello(ServerHello {
            version: 1,
            accept: true,
            reject: 0,
            max_audio: 65528,
            buffer_bytes: 1_411_200,
            packing_mask: 0b1_1111,
            rate_mask: (1 << 10) - 1,
            channels_max: 8,
        }));
        roundtrip(&Message::Pull { credit: 4096 });
        roundtrip(&Message::Data(Data { sequence: 3, audio: vec![1, 2, 3, 4] }));
        roundtrip(&Message::Status(Status {
            buffer_underruns: 2,
            clock_underruns: 1,
            buffer_fill: 10,
            byte_rate: 2_822_400,
        }));
        roundtrip(&Message::Finish);
        roundtrip(&Message::Finished(Finished {
            bytes: 20_321_280_000,
            buffer_underruns: 0,
            clock_underruns: 0,
        }));
        roundtrip(&Message::Error { code: 9 });
        roundtrip(&Message::Caps);
        roundtrip(&Message::CapsReply(CapsReply { packing_mask: 1, rate_mask: 4, channels_max: 2 }));
        roundtrip(&Message::Abort);
    }

    #[test]
    fn oversized_length_is_malformed() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&70000u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        let mut dec = Decoder::new();
        assert!(matches!(dec.push(&buf), Err(Error::Malformed)));
    }

    #[test]
    fn server_hello_flag_above_one_is_malformed() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&17u32.to_le_bytes());
        frame.extend_from_slice(&2u16.to_le_bytes());
        frame.extend_from_slice(&[0u8; 17]);
        frame[HEADER + 2] = 2;
        assert!(matches!(Decoder::new().push(&frame), Err(Error::Malformed)));
    }

    #[test]
    fn data_sequence_is_not_a_byte_offset() {
        let msg = Message::Data(Data { sequence: 4_000_000_000, audio: vec![9, 8] });
        let mut buf = Vec::new();
        encode(&msg, &mut buf).unwrap();
        let again = Decoder::new().push(&buf).unwrap();
        match &again[0] {
            Message::Data(d) => assert_eq!(d.sequence, 4_000_000_000),
            _ => panic!("data"),
        }
    }
}
