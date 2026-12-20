//! Player role: connect, offer a layout, and send audio only within the granted credit.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::{self, Error, Result};
use crate::format::StreamFormat;
use crate::serve::{QUIET, Report};
use crate::wire::{self, Data, Decoder, Message, PREAMBLE, VERSION};

/// Byte at `index` of the deterministic soak stream.
pub fn pattern_at(seed: u64, index: u64) -> u8 {
    let mut x = seed.wrapping_add(index).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x as u8
}

/// Compare `path` with [`pattern_at`] over `bytes` starting at offset 0.
pub fn check_pattern(path: &Path, seed: u64, bytes: u64) -> Result<()> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut index = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for (i, byte) in buf[..n].iter().enumerate() {
            let at = index + i as u64;
            if at >= bytes || *byte != pattern_at(seed, at) {
                return Err(Error::Mismatch(at));
            }
        }
        index += n as u64;
    }
    if index != bytes {
        return Err(Error::Mismatch(index));
    }
    Ok(())
}

/// Send `audio` and wait for `Finished`. The slice length must be a multiple of the stride.
pub fn play_slice(
    addr: SocketAddr,
    format: StreamFormat,
    audio: &[u8],
    cancel: &AtomicBool,
) -> Result<Report> {
    if audio.len() % format.stride() != 0 {
        return Err(Error::Format);
    }
    let mut off = 0usize;
    play_with(
        addr,
        format,
        |buf| {
            if off >= audio.len() {
                return 0;
            }
            let n = buf.len().min(audio.len() - off);
            buf[..n].copy_from_slice(&audio[off..off + n]);
            off += n;
            n
        },
        cancel,
        QUIET,
    )
}

/// Send `bytes` of [`pattern_at`] and wait for `Finished`.
pub fn play_pattern(
    addr: SocketAddr,
    format: StreamFormat,
    bytes: u64,
    seed: u64,
    cancel: &AtomicBool,
    quiet: Duration,
) -> Result<Report> {
    if bytes % format.stride() as u64 != 0 {
        return Err(Error::Format);
    }
    let mut index = 0u64;
    play_with(
        addr,
        format,
        |buf| {
            if index >= bytes {
                return 0;
            }
            let n = (buf.len() as u64).min(bytes - index) as usize;
            for (i, slot) in buf[..n].iter_mut().enumerate() {
                *slot = pattern_at(seed, index + i as u64);
            }
            index += n as u64;
            n
        },
        cancel,
        quiet,
    )
}

/// Ask the endpoint what it can play, then close.
pub fn query_caps(addr: SocketAddr, cancel: &AtomicBool, quiet: Duration) -> Result<crate::format::Caps> {
    let mut stream = connect(addr, quiet)?;
    let mut player = Player::new(stream.try_clone()?, quiet)?;
    // `stream` stays open until this function returns so the server sees one connection.
    let _hold = &mut stream;
    player.queue(Message::Caps)?;
    let deadline = Instant::now() + quiet;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if Instant::now() > deadline {
            return Err(Error::Idle);
        }
        player.flush_some()?;
        if let Some(msg) = player.read_one()? {
            if let Message::CapsReply(caps) = msg {
                return Ok(crate::format::Caps {
                    packing_mask: caps.packing_mask,
                    rate_mask: caps.rate_mask,
                    channels_max: caps.channels_max,
                });
            }
            if let Message::Error { code } = msg {
                return Err(error::from_code(code));
            }
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn play_with(
    addr: SocketAddr,
    format: StreamFormat,
    mut next: impl FnMut(&mut [u8]) -> usize,
    cancel: &AtomicBool,
    quiet: Duration,
) -> Result<Report> {
    let mut stream = connect(addr, quiet)?;
    let mut player = Player::new(stream.try_clone()?, quiet)?;
    let _hold = &mut stream;
    player.queue(Message::ClientHello(wire::Hello {
        version: VERSION,
        bit_rate: format.bit_rate(),
        channels: format.channels(),
        packing: format.packing() as u8,
    }))?;
    let mut accepted = false;
    let mut max_audio = 0usize;
    let mut credit = 0u64;
    let mut sequence = 0u64;
    let mut finishing = false;
    let mut last_rx = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if last_rx.elapsed() > quiet {
            return Err(Error::Idle);
        }
        player.flush_some()?;
        if let Some(msg) = player.read_one()? {
            last_rx = Instant::now();
            match msg {
                Message::ServerHello(hello) => {
                    if !hello.accept {
                        return Err(Error::Rejected(hello.reject));
                    }
                    if hello.version != VERSION || hello.max_audio == 0 {
                        return Err(Error::Format);
                    }
                    max_audio = hello.max_audio as usize;
                    accepted = true;
                }
                Message::Pull { credit: more } => credit += u64::from(more),
                Message::Status(_) => {}
                Message::Finished(done) => {
                    return Ok(Report {
                        bytes: done.bytes,
                        buffer_underruns: done.buffer_underruns,
                        clock_underruns: done.clock_underruns,
                    });
                }
                Message::Error { code } => return Err(error::from_code(code)),
                Message::CapsReply(_) => {}
                _ => return Err(Error::Unexpected),
            }
        }
        if accepted && !finishing && player.outbuf.is_empty() && credit >= format.stride() as u64 {
            let sent = send_chunk(&mut player, &mut next, &format, &mut credit, &mut sequence, max_audio)?;
            if !sent {
                player.queue(Message::Finish)?;
                finishing = true;
            }
        } else if player.outbuf.is_empty() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Returns false when the source is exhausted.
fn send_chunk(
    player: &mut Player,
    next: &mut impl FnMut(&mut [u8]) -> usize,
    format: &StreamFormat,
    credit: &mut u64,
    sequence: &mut u64,
    max_audio: usize,
) -> Result<bool> {
    let stride = format.stride();
    let mut room = (*credit).min(max_audio as u64) as usize;
    room -= room % stride;
    if room == 0 {
        return Ok(true);
    }
    let mut buf = vec![0u8; room];
    let n = next(&mut buf);
    if n == 0 {
        return Ok(false);
    }
    if n > room || n % stride != 0 {
        return Err(Error::Malformed);
    }
    player.queue(Message::Data(Data { sequence: *sequence, audio: buf[..n].to_vec() }))?;
    *credit -= n as u64;
    *sequence += 1;
    Ok(true)
}

fn connect(addr: SocketAddr, quiet: Duration) -> Result<TcpStream> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(quiet))?;
    stream.set_read_timeout(Some(quiet))?;
    stream.write_all(&PREAMBLE)?;
    let mut mag = [0u8; 4];
    loop {
        match stream.read_exact(&mut mag) {
            Ok(()) => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::TimedOut => return Err(Error::Idle),
            Err(e) => return Err(e.into()),
        }
    }
    if mag != PREAMBLE {
        return Err(Error::Malformed);
    }
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    stream.set_nonblocking(true)?;
    Ok(stream)
}

struct Player {
    stream: TcpStream,
    outbuf: Vec<u8>,
    readbuf: Vec<u8>,
    dec: Decoder,
    pending: std::collections::VecDeque<Message>,
    quiet: Duration,
}

impl Player {
    fn new(stream: TcpStream, quiet: Duration) -> Result<Self> {
        Ok(Self {
            stream,
            outbuf: Vec::new(),
            readbuf: vec![0; 16 * 1024],
            dec: Decoder::new(),
            pending: std::collections::VecDeque::new(),
            quiet,
        })
    }

    fn queue(&mut self, msg: Message) -> Result<()> {
        wire::encode(&msg, &mut self.outbuf)
    }

    fn flush_some(&mut self) -> Result<()> {
        let deadline = Instant::now() + self.quiet;
        while !self.outbuf.is_empty() {
            match self.stream.write(&self.outbuf) {
                Ok(0) => {
                    return Err(Error::Io(std::io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "connection closed",
                    )));
                }
                Ok(n) => {
                    self.outbuf.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    if Instant::now() > deadline {
                        return Err(Error::Idle);
                    }
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn read_one(&mut self) -> Result<Option<Message>> {
        loop {
            if let Some(msg) = self.pending.pop_front() {
                return Ok(Some(msg));
            }
            match self.stream.read(&mut self.readbuf) {
                Ok(0) => {
                    return Err(Error::Io(std::io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "connection closed",
                    )));
                }
                Ok(n) => {
                    let msgs = self.dec.push(&self.readbuf[..n])?;
                    self.pending.extend(msgs);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}
