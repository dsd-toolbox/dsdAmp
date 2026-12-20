//! Loopback stand-in for a remote on another machine. No DAC, no multicast.

use super::io::read_frames;
use super::wire::{Decoder, Frame, WireCmd, encode};
use super::{Pairing, RemoteClient, RemoteServer};
use crate::{Command, Session, outputs};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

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
