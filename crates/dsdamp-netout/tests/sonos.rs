//! A track played through a fake Sonos speaker: discovery is skipped, everything else (the
//! SOAP calls, the media server, the FLAC stream and the end of track) is real.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test by panicking")]

use dsd2pcm::dsf::DsfWriter;
use dsd2pcm::flac::FlacReader;
use dsd2pcm::io::{DsdWrite as _, PcmRead as _};
use dsdamp_engine::player::{Command, Event, Player, Status};
use dsdamp_netout::http;
use dsdamp_netout::sonos::{SonosDevice, SonosRenderer};
use dsdamp_netout::upnp::element_text;
use std::f64::consts::TAU;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn write_dsf(path: &Path, secs: f64) {
    let rate = 2_822_400u32;
    let samples = (secs * f64::from(rate)) as u64;
    let bytes = usize::try_from(samples / 8).unwrap();
    let mut left = vec![0u8; bytes];
    let (mut integ, mut y) = (0.0f64, 0.0f64);
    for (n, byte) in left.iter_mut().enumerate() {
        for bit in 0..8 {
            let t = (n * 8 + bit) as f64 / f64::from(rate);
            integ += 0.5 * (TAU * 1000.0 * t).sin() - y;
            y = if integ >= 0.0 { 1.0 } else { -1.0 };
            if y > 0.0 {
                *byte |= 0x80 >> bit;
            }
        }
    }
    let mut w = DsfWriter::new(BufWriter::new(File::create(path).unwrap()), 2, rate, None).unwrap();
    w.write_bytes(&[left.clone(), left]).unwrap();
    w.finish(samples).unwrap();
}

#[derive(Default)]
struct Speaker {
    actions: Vec<String>,
    uri: String,
    /// What the speaker fetched: rate, channels, frames.
    fetched: Option<(u32, u16, u64)>,
    polls_while_playing: u32,
}

/// `None` when the connection closes before a request. The reachability check does that:
/// it connects and drops the socket before any control request.
fn read_request(conn: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut b = [0u8; 4096];
    loop {
        let n = conn.read(&mut b).unwrap();
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&b[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .map_or(0, |v| v.trim().parse().unwrap());
            while buf.len() < end + 4 + len {
                let n = conn.read(&mut b).unwrap();
                if n == 0 {
                    return None;
                }
                buf.extend_from_slice(&b[..n]);
            }
            return Some((head, String::from_utf8_lossy(&buf[end + 4..end + 4 + len]).into_owned()));
        }
    }
}

fn fetch_and_check(uri: &str) -> (u32, u16, u64) {
    let u = http::parse_url(uri).unwrap();
    let mut conn = TcpStream::connect(&u.authority).unwrap();
    write!(conn, "GET {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", u.path).unwrap();
    let mut all = Vec::new();
    conn.read_to_end(&mut all).unwrap();
    let body = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert!(all.starts_with(b"HTTP/1.1 200 OK"));
    let flac = all[body..].to_vec();
    assert_eq!(&flac[..4], b"fLaC");
    let mut r = FlacReader::new(std::io::Cursor::new(flac)).unwrap();
    let info = r.info();
    let mut chans = vec![Vec::new(); usize::from(info.channels)];
    let mut frames = 0u64;
    loop {
        let n = r.read_frames(1 << 16, &mut chans).unwrap();
        if n == 0 {
            break;
        }
        frames += n as u64;
    }
    // A 1 kHz sine at half scale survived conversion, resampling and encoding.
    let peak = chans[0].iter().skip(4410).fold(0.0f64, |m, v| m.max(v.abs()));
    assert!((peak - 0.5).abs() < 0.03, "peak {peak}");
    (info.sample_rate, info.channels, frames)
}

fn speaker(listener: TcpListener, state: Arc<Mutex<Speaker>>) {
    for conn in listener.incoming() {
        let mut conn = conn.unwrap();
        let Some((head, body)) = read_request(&mut conn) else { continue };
        let action = head
            .lines()
            .find_map(|l| l.strip_prefix("SOAPACTION: "))
            .and_then(|v| v.trim_matches('"').split('#').nth(1))
            .unwrap_or("")
            .to_owned();
        let mut s = state.lock().unwrap();
        s.actions.push(action.clone());
        let reply = match action.as_str() {
            "GetZoneGroupState" => None,
            "SetAVTransportURI" => {
                s.uri = element_text(&body, "CurrentURI").unwrap();
                let meta = element_text(&body, "CurrentURIMetaData").unwrap();
                assert!(meta.contains("<dc:title>sine</dc:title>"), "{meta}");
                s.fetched = Some(fetch_and_check(&s.uri));
                Some(String::new())
            }
            "GetTransportInfo" => {
                s.polls_while_playing += 1;
                let st = if s.polls_while_playing > 2 { "STOPPED" } else { "PLAYING" };
                Some(format!("<CurrentTransportState>{st}</CurrentTransportState>"))
            }
            "GetPositionInfo" => Some(format!("<TrackURI>{}</TrackURI><RelTime>0:00:01</RelTime>", s.uri)),
            _ => Some(String::new()),
        };
        let (status, xml) = match reply {
            Some(x) => ("200 OK", format!("<s:Envelope><s:Body><u:R>{x}</u:R></s:Body></s:Envelope>")),
            None => {
                ("500 Internal Server Error", "<UPnPError><errorCode>401</errorCode></UPnPError>".to_owned())
            }
        };
        write!(conn, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}", xml.len())
            .unwrap();
    }
}

#[test]
fn a_track_plays_to_its_end_on_a_fake_speaker() {
    let dir = std::env::temp_dir().join(format!("dsdamp-netout-sonos-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dsf = dir.join("sine.dsf");
    write_dsf(&dsf, 1.0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let authority = listener.local_addr().unwrap().to_string();
    let state = Arc::new(Mutex::new(Speaker::default()));
    {
        let state = Arc::clone(&state);
        std::thread::spawn(move || speaker(listener, state));
    }
    let device = SonosDevice {
        name: "Test Room".to_owned(),
        model: "Fake".to_owned(),
        authority,
        uuid: "RINCON_TEST".to_owned(),
    };
    let player = Player::spawn(Box::new(SonosRenderer::new(device))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![dsf])).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "timed out: {seen:?}");
        if let Ok(e) = events.recv_timeout(Duration::from_millis(100)) {
            if e == Event::QueueEnded {
                break;
            }
            if let Event::TrackFailed { error, .. } = &e {
                panic!("track failed: {error}");
            }
            seen.push(e);
        }
    }
    let playing = seen.iter().find_map(|e| match e {
        Event::State(s) if s.status == Status::Playing => s.output.clone(),
        _ => None,
    });
    let out = playing.unwrap();
    assert_eq!(out.device, "Sonos Test Room");
    assert_eq!(out.format, "FLAC 24-bit 44.1 kHz, 2 ch");
    let s = state.lock().unwrap();
    assert_eq!(s.fetched, Some((44_100, 2, 44_100)));
    assert_eq!(&s.actions[..3], ["GetZoneGroupState", "SetAVTransportURI", "Play"]);
    // The file is withdrawn once the track has ended.
    let u = http::parse_url(&s.uri).unwrap();
    let r = http::request(&u.authority, "GET", &u.path, &[], b"", Duration::from_secs(5)).unwrap();
    assert_eq!(r.status, 404);
    let _ = std::fs::remove_dir_all(dir);
}
