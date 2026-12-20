//! TCP loopback. These run under `cargo test --lib`, which is what `make check` and CI call.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::format::{Packing, StreamFormat};
use crate::output::CaptureOpen;
use crate::player::{check_pattern, play_pattern, query_caps};
use crate::serve::{ManualClock, Pace, QUIET, Report, ServeCfg, serve_one};
use crate::wire::{self, Data, Decoder, Hello, Message, PREAMBLE, VERSION};

const BYTES: u64 = 70_000;

fn format() -> StreamFormat {
    StreamFormat::try_new(2_822_400, 2, Packing::U8).unwrap()
}

fn scratch(label: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!("dsdamp-net-{}-{id}-{label}", std::process::id()));
    path
}

struct Session {
    addr: SocketAddr,
    handle: Option<JoinHandle<Result<Report>>>,
    path: PathBuf,
}

impl Session {
    fn start(label: &str, pace: Pace, quiet: Duration) -> Self {
        let path = scratch(label);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let file = path.clone();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept()?;
            let mut open = CaptureOpen { path: file };
            serve_one(stream, &mut open, ServeCfg { pace, quiet, cancel: Arc::new(AtomicBool::new(false)) })
        });
        Self { addr, handle: Some(handle), path }
    }

    fn join(&mut self) -> Result<Report> {
        self.handle.take().unwrap().join().unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn cancel() -> AtomicBool {
    AtomicBool::new(false)
}

#[test]
fn capture_matches_a_stream_longer_than_one_message() {
    let mut session = Session::start("identity", Pace::Immediate, QUIET);
    let report = play_pattern(session.addr, format(), BYTES, 1, &cancel(), QUIET).unwrap();
    let ended = session.join().unwrap();
    assert_eq!(report, ended);
    assert_eq!(report.bytes, BYTES);
    assert_eq!(report.buffer_underruns, 0);
    assert_eq!(report.clock_underruns, 0);
    check_pattern(&session.path, 1, BYTES).unwrap();
}

#[test]
fn buffer_underrun_keeps_the_capture_identical() {
    let (clock, pace) = ManualClock::create(true);
    let mut session = Session::start("underrun", pace, QUIET);
    // Queued before the sink exists, so the first period finds an empty ring.
    clock.tick(false).unwrap();
    let report = play_pattern(session.addr, format(), BYTES, 3, &cancel(), QUIET).unwrap();
    let ended = session.join().unwrap();
    assert_eq!(report.bytes, BYTES);
    assert_eq!(ended.bytes, BYTES);
    assert!(report.buffer_underruns >= 1);
    assert_eq!(report.clock_underruns, 0);
    check_pattern(&session.path, 3, BYTES).unwrap();
}

#[test]
fn clock_fault_is_reported_and_the_audio_is_kept() {
    let (clock, pace) = ManualClock::create(false);
    let mut session = Session::start("clock", pace, QUIET);
    let mut peer = Peer::connect(session.addr);
    peer.send(&Message::ClientHello(Hello {
        version: VERSION,
        bit_rate: format().bit_rate(),
        channels: format().channels(),
        packing: format().packing() as u8,
    }));
    let hello = peer.recv();
    match hello {
        Message::ServerHello(h) => assert!(h.accept),
        other => panic!("server hello, got {other:?}"),
    }
    let audio: Vec<u8> = (0..4_000).map(|i| crate::pattern_at(9, i)).collect();
    peer.send(&Message::Data(Data { sequence: 0, audio: audio.clone() }));
    clock.tick(true).unwrap();
    peer.send(&Message::Finish);
    let report = finished(&mut peer);
    let ended = session.join().unwrap();
    assert_eq!(ended.bytes, audio.len() as u64);
    assert!(report.clock_underruns >= 1);
    assert_eq!(std::fs::read(&session.path).unwrap(), audio);
}

#[test]
fn bad_preamble_closes_without_a_reply() {
    let mut session = Session::start("preamble", Pace::Immediate, QUIET);
    let mut stream = TcpStream::connect(session.addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    stream.write_all(b"XXXX").unwrap();
    let mut buf = [0u8; 4];
    let n = stream.read(&mut buf).unwrap_or(0);
    assert_ne!(&buf[..n], PREAMBLE.as_slice());
    let err = session.join().unwrap_err();
    assert!(matches!(err, Error::Malformed));
}

#[test]
fn rejected_rate_still_reports_capabilities() {
    let mut session = Session::start("reject", Pace::Immediate, QUIET);
    let mut peer = Peer::connect(session.addr);
    peer.send(&Message::ClientHello(Hello { version: VERSION, bit_rate: 44_100, channels: 2, packing: 1 }));
    match peer.recv() {
        Message::ServerHello(h) => {
            assert!(!h.accept);
            assert_eq!(h.reject, wire::reject::RATE);
            assert_ne!(h.packing_mask, 0);
            assert_ne!(h.rate_mask, 0);
            assert_eq!(h.channels_max, 8);
        }
        other => panic!("reject hello, got {other:?}"),
    }
    let err = session.join().unwrap_err();
    assert!(matches!(err, Error::Rejected(wire::reject::RATE)));
}

#[test]
fn sequence_gap_is_an_error() {
    let mut session = Session::start("sequence", Pace::Immediate, QUIET);
    let mut peer = Peer::connect(session.addr);
    peer.send(&Message::ClientHello(Hello {
        version: VERSION,
        bit_rate: format().bit_rate(),
        channels: format().channels(),
        packing: format().packing() as u8,
    }));
    assert!(matches!(peer.recv(), Message::ServerHello(_)));
    peer.send(&Message::Data(Data { sequence: 1, audio: vec![1, 2] }));
    match peer.recv() {
        Message::Error { code } => assert_eq!(code, 4),
        Message::Pull { .. } => match peer.recv() {
            Message::Error { code } => assert_eq!(code, 4),
            other => panic!("sequence error, got {other:?}"),
        },
        other => panic!("sequence error, got {other:?}"),
    }
    let err = session.join().unwrap_err();
    assert!(matches!(err, Error::Sequence));
}

#[test]
fn idle_peer_closes() {
    let mut session = Session::start("idle", Pace::Immediate, Duration::from_millis(200));
    let mut peer = Peer::connect(session.addr);
    let err = session.join().unwrap_err();
    assert!(matches!(err, Error::Idle));
    // The error message or a closed socket are both a closed session.
    let _ = peer.recv_opt();
}

#[test]
fn caps_reply_lists_every_capture_layout() {
    let mut session = Session::start("caps", Pace::Immediate, QUIET);
    let caps = query_caps(session.addr, &cancel(), QUIET).unwrap();
    assert_eq!(caps.packing_mask, 0b1_1111);
    assert_eq!(caps.rate_mask, (1 << 10) - 1);
    assert_eq!(caps.channels_max, 8);
    let err = session.join().unwrap_err();
    assert!(matches!(err, Error::Io(_)));
}

struct Peer {
    stream: TcpStream,
    dec: Decoder,
    pending: std::collections::VecDeque<Message>,
}

impl Peer {
    fn connect(addr: SocketAddr) -> Self {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_nodelay(true).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.write_all(&PREAMBLE).unwrap();
        let mut mag = [0u8; 4];
        stream.read_exact(&mut mag).unwrap();
        assert_eq!(mag, PREAMBLE);
        Self { stream, dec: Decoder::new(), pending: std::collections::VecDeque::new() }
    }

    fn send(&mut self, msg: &Message) {
        let mut buf = Vec::new();
        wire::encode(msg, &mut buf).unwrap();
        self.stream.write_all(&buf).unwrap();
    }

    fn recv(&mut self) -> Message {
        self.recv_opt().unwrap()
    }

    fn recv_opt(&mut self) -> Option<Message> {
        let mut buf = [0u8; 2048];
        loop {
            if let Some(msg) = self.pending.pop_front() {
                return Some(msg);
            }
            match self.stream.read(&mut buf) {
                Ok(0) => return None,
                Ok(n) => {
                    let msgs = self.dec.push(&buf[..n]).unwrap();
                    self.pending.extend(msgs);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
    }
}

fn finished(peer: &mut Peer) -> Report {
    loop {
        match peer.recv() {
            Message::Finished(done) => {
                return Report {
                    bytes: done.bytes,
                    buffer_underruns: done.buffer_underruns,
                    clock_underruns: done.clock_underruns,
                };
            }
            Message::Pull { .. } | Message::Status(_) | Message::ServerHello(_) => {}
            other => panic!("finished, got {other:?}"),
        }
    }
}
