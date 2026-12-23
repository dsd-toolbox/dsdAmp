//! Loopback stand-in for a remote on another machine. No DAC, no multicast.

use super::io::read_frames;
use super::wire::{Decoder, Frame, WireCmd, encode};
use super::{Pairing, RemoteClient, RemoteServer};
use crate::{Command, Session, outputs};
use std::collections::VecDeque;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[expect(clippy::unwrap_used, reason = "a failed stand-in setup fails the test")]
fn serve() -> RemoteServer {
    let session = Session::start(outputs::null()).unwrap();
    let pairing = Pairing::new("135790").unwrap();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    RemoteServer::spawn(addr, session, pairing, None).unwrap()
}

#[test]
fn a_paired_client_changes_volume_mute_and_shuffle() {
    let server = serve();
    let mut client =
        RemoteClient::connect_pair(server.local_addr(), "135790", Duration::from_secs(2)).unwrap();
    let state = client.command(Command::SetVolume(-12.0)).unwrap();
    assert_eq!(state.volume_db, -12.0);
    assert_eq!(state.status, "stopped");
    let state = client.command(Command::SetMute(true)).unwrap();
    assert!(state.muted);
    assert_eq!(state.volume_db, -12.0);
    let state = client.command(Command::SetShuffle(true)).unwrap();
    assert!(state.shuffle);
    let token = client.token().to_owned();
    drop(client);
    let mut again = RemoteClient::connect_token(server.local_addr(), &token, Duration::from_secs(2)).unwrap();
    let state = again.command(Command::SetBalance(-0.5)).unwrap();
    assert_eq!(state.balance, -0.5);
}

#[test]
fn a_bad_code_is_rejected_and_a_command_before_pairing_is_refused() {
    let server = serve();
    let err = RemoteClient::connect_pair(server.local_addr(), "000000", Duration::from_secs(2)).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("bad pairing code"), "{message}");

    let mut stream = TcpStream::connect(server.local_addr()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut bytes = Vec::new();
    encode(&Frame::Cmd { cmd: WireCmd::Stop }, &mut bytes).unwrap();
    stream.write_all(&bytes).unwrap();
    let mut dec = Decoder::new();
    let mut scratch = [0u8; 1024];
    let frames = read_frames(&mut stream, &mut dec, &mut scratch).unwrap();
    assert!(matches!(frames.first(), Some(Frame::Reject { .. })), "{frames:?}");
}

#[expect(clippy::unwrap_used, reason = "a failed stand-in setup fails the test")]
fn raw(addr: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    stream
}

#[expect(clippy::unwrap_used, reason = "a failed stand-in setup fails the test")]
fn send(stream: &mut TcpStream, frame: &Frame) {
    let mut bytes = Vec::new();
    encode(frame, &mut bytes).unwrap();
    stream.write_all(&bytes).unwrap();
}

/// The reading side of a raw connection. One read may hold several frames, so it keeps the rest.
#[derive(Default)]
struct Frames {
    dec: Decoder,
    ready: VecDeque<Frame>,
}

impl Frames {
    #[expect(clippy::panic, reason = "a stand-in that waits forever would hang the test run")]
    fn any(&mut self, stream: &mut TcpStream) -> super::Result<Frame> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut scratch = [0u8; 8192];
        loop {
            if let Some(frame) = self.ready.pop_front() {
                return Ok(frame);
            }
            if Instant::now() > deadline {
                panic!("no frame");
            }
            self.ready.extend(read_frames(stream, &mut self.dec, &mut scratch)?);
        }
    }

    /// The next frame that is not an event.
    fn next(&mut self, stream: &mut TcpStream) -> super::Result<Frame> {
        loop {
            let frame = self.any(stream)?;
            if !matches!(frame, Frame::Event { .. }) {
                return Ok(frame);
            }
        }
    }
}

#[test]
fn version_3_settings_reach_the_player_and_come_back() {
    let server = serve();
    let mut client =
        RemoteClient::connect_pair(server.local_addr(), "135790", Duration::from_secs(2)).unwrap();
    assert!(client.has_details());
    client.command(Command::SetBitPerfect(true)).unwrap();
    client.command(Command::SetHeadroom(-3.0)).unwrap();
    client.command(Command::SetFixedVolume(true)).unwrap();
    client.command(Command::SetSacdArea(crate::SacdArea::Multichannel)).unwrap();
    let details = client.state().unwrap().details.unwrap();
    assert!(details.bit_perfect && details.fixed_volume);
    assert_eq!((details.headroom_db, details.sacd_area.as_str()), (-3.0, "multichannel"));
    assert_eq!(details.feed.byte_cap, crate::BYTE_CAP as u64);
}

/// A client released before the details never asks for them and must not see them: it closes
/// the connection on a field it does not know.
#[test]
fn an_older_client_gets_states_without_details() {
    let server = serve();
    let mut old = raw(server.local_addr());
    let mut frames = Frames::default();
    send(&mut old, &Frame::Hello { api: 3, token: None });
    assert_eq!(frames.next(&mut old).unwrap(), Frame::Challenge);
    send(&mut old, &Frame::Pair { code: "135790".to_owned() });
    assert!(matches!(frames.next(&mut old).unwrap(), Frame::Paired { .. }));
    let bare = |frame| matches!(frame, Frame::State { state } if state.details.is_none());
    assert!(bare(frames.next(&mut old).unwrap()));
    send(&mut old, &Frame::Cmd { cmd: WireCmd::SetVolume { db: -9.0 } });
    assert!(bare(frames.next(&mut old).unwrap()));

    // The pushed state is bare too.
    let mut other =
        RemoteClient::connect_pair(server.local_addr(), "135790", Duration::from_secs(2)).unwrap();
    other.command(Command::SetMute(true)).unwrap();
    loop {
        if let Frame::Event { event: super::Notice::State { state } } = frames.any(&mut old).unwrap() {
            assert!(state.details.is_none());
            if state.muted {
                break;
            }
        }
    }
}

/// A listener released before the details closes the connection on that frame. The client
/// connects again and works without them.
#[test]
fn an_older_listener_still_takes_the_older_commands() {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let state = || Frame::State { state: super::Snapshot::from_state(&crate::State::default()) };
    let token = "ab".repeat(32);
    let issued = token.clone();
    let old = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut frames = Frames::default();
        assert_eq!(frames.next(&mut stream).unwrap(), Frame::Hello { api: 3, token: None });
        send(&mut stream, &Frame::Challenge);
        assert!(matches!(frames.next(&mut stream).unwrap(), Frame::Pair { .. }));
        send(&mut stream, &Frame::Paired { token: issued.clone() });
        send(&mut stream, &state());
        assert_eq!(frames.next(&mut stream).unwrap(), Frame::Details);
        drop(stream);
        let (mut stream, _) = listener.accept().unwrap();
        let mut frames = Frames::default();
        assert_eq!(frames.next(&mut stream).unwrap(), Frame::Hello { api: 3, token: Some(issued) });
        send(&mut stream, &state());
        assert_eq!(frames.next(&mut stream).unwrap(), Frame::Cmd { cmd: WireCmd::Stop });
        send(&mut stream, &state());
    });
    let mut client = RemoteClient::connect_pair(addr, "135790", Duration::from_secs(2)).unwrap();
    assert!(!client.has_details());
    assert_eq!(client.token(), token);
    assert!(matches!(client.command(Command::SetBitPerfect(true)), Err(super::Error::Unsupported)));
    assert!(matches!(client.state(), Err(super::Error::Unsupported)));
    assert_eq!(client.command(Command::Stop).unwrap().status, "stopped");
    old.join().unwrap();
}
