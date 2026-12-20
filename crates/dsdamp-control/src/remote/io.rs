//! Reading and writing frames on one TCP stream.

use super::wire::{Decoder, Frame, encode};
use super::{Error, Result};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;

/// Writes one frame and flushes.
pub(super) fn write_frame(stream: &mut TcpStream, frame: &Frame) -> Result<()> {
    let mut buf = Vec::new();
    encode(frame, &mut buf)?;
    stream.write_all(&buf)?;
    stream.flush()?;
    Ok(())
}

/// Reads whatever is available and returns the frames it completes.
///
/// A read timeout or a would-block is an empty list, not an error. A closed stream is
/// [`Error::Closed`].
pub(super) fn read_frames(stream: &mut TcpStream, dec: &mut Decoder, buf: &mut [u8]) -> Result<Vec<Frame>> {
    let pending = dec.push(&[])?;
    if !pending.is_empty() {
        return Ok(pending);
    }
    loop {
        match stream.read(buf) {
            Ok(0) => return Err(Error::Closed),
            Ok(n) => return dec.push(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                return Ok(Vec::new());
            }
            Err(e) => return Err(e.into()),
        }
    }
}
