//! The client side: pair, then send commands.

use super::io::{read_frames, write_frame};
use super::wire::{Decoder, Frame, Notice, Snapshot, WIRE_API, from_command};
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
    /// The listener answers [`Frame::Details`], so it knows the commands of version 3.
    detailed: bool,
    /// Frames already read and not yet returned.
    pending: VecDeque<Frame>,
}

impl RemoteClient {
    /// Connects and pairs with the six-digit `code`.
    pub fn connect_pair(addr: SocketAddr, code: &str, timeout: Duration) -> Result<RemoteClient> {
        RemoteClient::pair(addr, code, timeout)?.ask_details(addr, timeout)
    }

    /// Connects with a secret from an earlier [`Self::connect_pair`].
    pub fn connect_token(addr: SocketAddr, token: &str, timeout: Duration) -> Result<RemoteClient> {
        RemoteClient::resume(addr, token, timeout)?.ask_details(addr, timeout)
    }

    /// Asks for [`Snapshot::details`]. A listener that predates them closes the connection, so
    /// then this connects again and does without.
    fn ask_details(mut self, addr: SocketAddr, timeout: Duration) -> Result<RemoteClient> {
        self.detailed = true;
        match self.state() {
            Ok(_) => Ok(self),
            Err(Error::Closed | Error::Io(_)) => {
                let token = std::mem::take(&mut self.token);
                drop(self);
                RemoteClient::resume(addr, &token, timeout)
            }
            Err(e) => Err(e),
        }
    }

    fn pair(addr: SocketAddr, code: &str, timeout: Duration) -> Result<RemoteClient> {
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

    fn resume(addr: SocketAddr, token: &str, timeout: Duration) -> Result<RemoteClient> {
        let mut client = dial(addr, timeout)?;
        client.token = token.to_owned();
        client.hello(Some(token), timeout)?;
        Ok(client)
    }

    /// The secret to use with [`Self::connect_token`]. Empty until pairing succeeds.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Whether the listener sends [`Snapshot::details`] and takes the commands that came with
    /// them.
    pub fn has_details(&self) -> bool {
        self.detailed
    }

    /// The state now. [`Error::Unsupported`] when the listener can only answer a command.
    pub fn state(&mut self) -> Result<Snapshot> {
        if !self.detailed {
            return Err(Error::Unsupported);
        }
        write_frame(&mut self.stream, &Frame::Details)?;
        self.next_state()
    }

    /// Sends `cmd` and returns the state after the player has applied it.
    ///
    /// [`Error::Unsupported`] means this transport or this listener does not carry `cmd`.
    /// Nothing was sent.
    pub fn command(&mut self, cmd: Command) -> Result<Snapshot> {
        let wire = from_command(cmd)?;
        if wire.needs_details() && !self.detailed {
            return Err(Error::Unsupported);
        }
        write_frame(&mut self.stream, &Frame::Cmd { cmd: wire })?;
        self.next_state()
    }

    fn next_state(&mut self) -> Result<Snapshot> {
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
        write_frame(&mut self.stream, &Frame::Hello { api: WIRE_API, token: token.map(str::to_owned) })?;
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
    Ok(RemoteClient {
        stream,
        dec: Decoder::new(),
        token: String::new(),
        detailed: false,
        pending: VecDeque::new(),
    })
}
