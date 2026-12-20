//! The client side: pair, then send commands.

use super::io::{read_frames, write_frame};
use super::wire::{Decoder, Frame, Notice, Snapshot, from_command};
use super::{Error, Result};
use crate::Command;
use std::collections::VecDeque;
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// A paired connection to a playing machine.
#[derive(Debug)]
pub struct RemoteClient {
    stream: TcpStream,
    dec: Decoder,
    token: String,
    /// Frames already read and not yet returned.
    pending: VecDeque<Frame>,
}

impl RemoteClient {
    /// Connects and pairs with the six-digit `code`.
    pub fn connect_pair(addr: SocketAddr, code: &str, timeout: Duration) -> Result<RemoteClient> {
        let mut client = dial(addr, timeout)?;
        client.hello(None, timeout)?;
        write_frame(&mut client.stream, &Frame::Pair { code: code.to_owned() })?;
        match client.next_frame(timeout)? {
            Frame::Paired { token } => {
                client.token = token;
                match client.next_frame(timeout)? {
                    Frame::State { .. } => Ok(client),
                    Frame::Reject { why } => Err(Error::Rejected(why)),
                    _ => Err(Error::Malformed),
                }
            }
            Frame::Reject { why } => Err(Error::Rejected(why)),
            _ => Err(Error::Malformed),
        }
    }

    /// Connects with a secret from an earlier [`Self::connect_pair`].
    pub fn connect_token(addr: SocketAddr, token: &str, timeout: Duration) -> Result<RemoteClient> {
        let mut client = dial(addr, timeout)?;
        client.token = token.to_owned();
        client.hello(Some(token), timeout)?;
        Ok(client)
    }

    /// The secret to use with [`Self::connect_token`]. Empty until pairing succeeds.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Sends `cmd` and returns the state after the player has applied it.
    pub fn command(&mut self, cmd: Command) -> Result<Snapshot> {
        let wire = from_command(cmd)?;
        write_frame(&mut self.stream, &Frame::Cmd { cmd: wire })?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.next_until(deadline)? {
                Frame::State { state } => return Ok(state),
                Frame::Event { .. } => {}
                Frame::Reject { why } => return Err(Error::Rejected(why)),
                _ => return Err(Error::Malformed),
            }
        }
    }

    /// Events that arrived since the last command or poll. Does not wait.
    pub fn poll(&mut self) -> Result<Vec<Notice>> {
        let mut scratch = [0u8; 8192];
        let frames = read_frames(&mut self.stream, &mut self.dec, &mut scratch)?;
        self.pending.extend(frames);
        let mut out = Vec::new();
        let mut keep = VecDeque::new();
        for frame in self.pending.drain(..) {
            if let Frame::Event { event } = frame {
                out.push(event);
            } else {
                keep.push_back(frame);
            }
        }
        self.pending = keep;
        Ok(out)
    }

    fn hello(&mut self, token: Option<&str>, timeout: Duration) -> Result<()> {
        write_frame(
            &mut self.stream,
            &Frame::Hello { api: crate::API_VERSION, token: token.map(str::to_owned) },
        )?;
        match self.next_frame(timeout)? {
            Frame::Challenge if token.is_none() => Ok(()),
            Frame::State { .. } if token.is_some() => Ok(()),
            Frame::Reject { why } => Err(Error::Rejected(why)),
            Frame::Challenge => Err(Error::Unpaired),
            _ => Err(Error::Malformed),
        }
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Frame> {
        self.next_until(Instant::now() + timeout)
    }

    fn next_until(&mut self, deadline: Instant) -> Result<Frame> {
        let mut scratch = [0u8; 8192];
        loop {
            if let Some(frame) = self.pending.pop_front() {
                return Ok(frame);
            }
            if Instant::now() >= deadline {
                return Err(Error::Closed);
            }
            let frames = read_frames(&mut self.stream, &mut self.dec, &mut scratch)?;
            self.pending.extend(frames);
        }
    }
}

fn dial(addr: SocketAddr, timeout: Duration) -> Result<RemoteClient> {
    let stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(RemoteClient { stream, dec: Decoder::new(), token: String::new(), pending: VecDeque::new() })
}
