//! Tracks played through a fake UPnP AV MediaRenderer: tests direct bit-perfect serving
//! (WAV and DSF when listed in `GetProtocolInfo`), 24-bit FLAC fallback when DSD is not listed,
//! transport control (play, pause, resume, next, stop), and `RenderingControl` volume/mute.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test by panicking")]

use dsd2pcm::dsf::DsfWriter;
use dsd2pcm::flac::FlacReader;
use dsd2pcm::io::{DsdWrite as _, PcmRead as _};
use dsdamp_engine::player::{Command, Event, Player, Status};
use dsdamp_engine::renderer::Delivery;
use dsdamp_netout::http;
use dsdamp_netout::upnp::element_text;
use dsdamp_netout::upnp_renderer::{ServiceEndpoint, UpnpDevice, UpnpRenderer};
use std::f64::consts::TAU;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn write_dsf(path: &Path, secs: f64) -> Vec<u8> {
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
    std::fs::read(path).unwrap()
}

fn write_wav(path: &Path, frames: u32) -> Vec<u8> {
    let data_len = frames * 4;
    let mut body = Vec::new();
    body.extend(b"RIFF");
    body.extend((36 + data_len).to_le_bytes());
    body.extend(b"WAVEfmt ");
    body.extend(16u32.to_le_bytes());
    body.extend(1u16.to_le_bytes());
    body.extend(2u16.to_le_bytes());
    body.extend(44_100u32.to_le_bytes());
    body.extend((44_100u32 * 4).to_le_bytes());
    body.extend(4u16.to_le_bytes());
    body.extend(16u16.to_le_bytes());
    body.extend(b"data");
    body.extend(data_len.to_le_bytes());
    for n in 0..frames {
        let s = (i16::MAX as f64 * 0.25 * (TAU * 440.0 * f64::from(n) / 44_100.0).sin()) as i16;
        body.extend(s.to_le_bytes());
        body.extend(s.to_le_bytes());
    }
    std::fs::write(path, &body).unwrap();
    body
}

struct FakeState {
    sink: String,
    actions: Vec<String>,
    uris: Vec<String>,
    protocol_infos: Vec<String>,
    fetched_bytes: Vec<Vec<u8>>,
    volume: u8,
    mute: bool,
    volume_sets: Vec<u8>,
    mute_sets: Vec<bool>,
    transport_state: &'static str,
    polls_while_playing: u32,
    auto_stop_after_polls: Option<u32>,
    cur_uri: String,
    next_uri: Option<String>,
    next_sets: Vec<String>,
    reject_set_next: bool,
    /// Crosses to the queued track after this many polls while playing.
    cross_after_polls: Option<u32>,
}

impl FakeState {
    fn new(sink: &str) -> Self {
        Self {
            sink: sink.to_owned(),
            actions: Vec::new(),
            uris: Vec::new(),
            protocol_infos: Vec::new(),
            fetched_bytes: Vec::new(),
            volume: 30,
            mute: false,
            volume_sets: Vec::new(),
            mute_sets: Vec::new(),
            transport_state: "STOPPED",
            polls_while_playing: 0,
            auto_stop_after_polls: None,
            cur_uri: String::new(),
            next_uri: None,
            next_sets: Vec::new(),
            reject_set_next: false,
            cross_after_polls: None,
        }
    }
}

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

fn fetch_bytes(uri: &str) -> Vec<u8> {
    let u = http::parse_url(uri).unwrap();
    let mut conn = TcpStream::connect(&u.authority).unwrap();
    write!(conn, "GET {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", u.path).unwrap();
    let mut all = Vec::new();
    conn.read_to_end(&mut all).unwrap();
    let body = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert!(all.starts_with(b"HTTP/1.1 200 OK"));
    all[body..].to_vec()
}

fn spawn_fake_renderer(state: Arc<Mutex<FakeState>>) -> UpnpDevice {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let authority = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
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
            let xml_body = match action.as_str() {
                "GetProtocolInfo" => format!("<Source></Source><Sink>{}</Sink>", s.sink),
                "GetVolume" => format!("<CurrentVolume>{}</CurrentVolume>", s.volume),
                "GetMute" => format!("<CurrentMute>{}</CurrentMute>", u8::from(s.mute)),
                "SetVolume" => {
                    let v: u8 = element_text(&body, "DesiredVolume").unwrap().parse().unwrap();
                    s.volume = v;
                    s.volume_sets.push(v);
                    String::new()
                }
                "SetMute" => {
                    let m = element_text(&body, "DesiredMute").unwrap() == "1";
                    s.mute = m;
                    s.mute_sets.push(m);
                    String::new()
                }
                "SetAVTransportURI" => {
                    let uri = element_text(&body, "CurrentURI").unwrap();
                    let meta = element_text(&body, "CurrentURIMetaData").unwrap();
                    let proto = meta
                        .split("protocolInfo=\"")
                        .nth(1)
                        .and_then(|r| r.split('"').next())
                        .unwrap_or("")
                        .to_owned();
                    let data = fetch_bytes(&uri);
                    s.cur_uri.clone_from(&uri);
                    s.uris.push(uri);
                    s.protocol_infos.push(proto);
                    s.fetched_bytes.push(data);
                    s.polls_while_playing = 0;
                    String::new()
                }
                "SetNextAVTransportURI" => {
                    let uri = element_text(&body, "NextURI").unwrap_or_default();
                    if s.reject_set_next {
                        let xml = "<s:Envelope><s:Body><s:Fault/></s:Body></s:Envelope>";
                        write!(
                            conn,
                            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                            xml.len()
                        )
                        .unwrap();
                        continue;
                    }
                    if uri.is_empty() {
                        s.next_uri = None;
                    } else {
                        let data = fetch_bytes(&uri);
                        s.fetched_bytes.push(data);
                        s.next_sets.push(uri.clone());
                        s.next_uri = Some(uri);
                    }
                    String::new()
                }
                "Play" => {
                    s.transport_state = "PLAYING";
                    String::new()
                }
                "Pause" => {
                    s.transport_state = "PAUSED_PLAYBACK";
                    String::new()
                }
                "Stop" => {
                    s.transport_state = "STOPPED";
                    String::new()
                }
                "GetTransportInfo" => {
                    if s.transport_state == "PLAYING" {
                        s.polls_while_playing += 1;
                        if s.cross_after_polls.is_some_and(|n| s.polls_while_playing > n) {
                            if let Some(n) = s.next_uri.take() {
                                s.cur_uri = n.clone();
                                s.uris.push(n);
                                s.cross_after_polls = None;
                            }
                        }
                        if let Some(limit) = s.auto_stop_after_polls {
                            if s.polls_while_playing > limit {
                                s.transport_state = "STOPPED";
                            }
                        }
                    }
                    format!("<CurrentTransportState>{}</CurrentTransportState>", s.transport_state)
                }
                "GetPositionInfo" => {
                    let uri = s.cur_uri.clone();
                    format!("<TrackURI>{uri}</TrackURI><RelTime>0:00:01</RelTime>")
                }
                _ => String::new(),
            };
            let xml = format!("<s:Envelope><s:Body><u:R>{xml_body}</u:R></s:Body></s:Envelope>");
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                xml.len()
            )
            .unwrap();
        }
    });
    UpnpDevice {
        name: "Test DAC".to_owned(),
        model: "Fake".to_owned(),
        authority,
        uuid: "TEST-UPNP-1".to_owned(),
        av_transport: ServiceEndpoint {
            service_type: "urn:schemas-upnp-org:service:AVTransport:1".to_owned(),
            control_url: "/av".to_owned(),
        },
        rendering_control: Some(ServiceEndpoint {
            service_type: "urn:schemas-upnp-org:service:RenderingControl:1".to_owned(),
            control_url: "/rc".to_owned(),
        }),
        connection_manager: Some(ServiceEndpoint {
            service_type: "urn:schemas-upnp-org:service:ConnectionManager:1".to_owned(),
            control_url: "/cm".to_owned(),
        }),
    }
}

#[expect(clippy::panic, reason = "test helper fails the test by panicking")]
fn wait_for_status(events: &std::sync::mpsc::Receiver<Event>, wanted: Status) -> Event {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for {wanted:?}");
        if let Ok(e) = events.recv_timeout(Duration::from_millis(50)) {
            if let Event::TrackFailed { error, .. } = &e {
                panic!("track failed: {error}");
            }
            if matches!(&e, Event::State(s) if s.status == wanted) {
                return e;
            }
        }
    }
}

#[test]
fn serves_wav_and_dsf_bit_perfect_with_transport_and_volume() {
    let dir = std::env::temp_dir().join(format!("dsdamp-netout-upnp-direct-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav_path = dir.join("tone.wav");
    let dsf_path = dir.join("sine.dsf");
    let wav_bytes = write_wav(&wav_path, 44_100);
    let dsf_bytes = write_dsf(&dsf_path, 0.5);

    let state = Arc::new(Mutex::new(FakeState::new(
        "http-get:*:audio/x-wav:*,http-get:*:audio/x-dsf:*,http-get:*:audio/x-flac:*",
    )));
    let device = spawn_fake_renderer(Arc::clone(&state));
    let player = Player::spawn(Box::new(UpnpRenderer::new(device))).unwrap();
    let events = player.subscribe();

    player.send(Command::Open(vec![wav_path, dsf_path])).unwrap();
    let ev = wait_for_status(&events, Status::Playing);
    let Event::State(st) = ev else { unreachable!() };
    assert_eq!(st.output.as_ref().unwrap().device, "UPnP Test DAC");
    assert_eq!(st.output.as_ref().unwrap().delivery, Delivery::Pcm);

    // Track start must not overwrite the renderer's existing hardware volume (30).
    assert!(state.lock().unwrap().volume_sets.is_empty());

    // Pause and resume.
    player.send(Command::Pause).unwrap();
    wait_for_status(&events, Status::Paused);
    player.send(Command::Play).unwrap();
    wait_for_status(&events, Status::Playing);

    // Mute must not send SetVolume; explicit SetVolume maps linearly in dB.
    player.send(Command::SetMute(true)).unwrap();
    player.send(Command::SetVolume(-40.0)).unwrap();

    // Next track serves DSF directly and withdraws the first URL.
    player.send(Command::Next).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for DSF track");
        if let Ok(Event::State(st)) = events.recv_timeout(Duration::from_millis(50)) {
            if st.index == Some(1) && st.status == Status::Playing {
                assert_eq!(st.output.as_ref().unwrap().delivery, Delivery::Dsd);
                break;
            }
        }
    }

    let first_uri = state.lock().unwrap().uris[0].clone();
    player.send(Command::Stop).unwrap();
    wait_for_status(&events, Status::Stopped);

    let s = state.lock().unwrap();
    // The DSF was also handed over as the next track while the WAV played.
    assert_eq!(s.fetched_bytes.len(), 3);
    assert_eq!(s.fetched_bytes[0], wav_bytes, "WAV must be served bit-perfect");
    assert_eq!(s.fetched_bytes[1], dsf_bytes, "queued DSF must be served bit-perfect");
    assert_eq!(s.fetched_bytes[2], dsf_bytes, "DSF must be served bit-perfect");
    assert_eq!(s.protocol_infos[0], "http-get:*:audio/x-wav:*");
    assert_eq!(s.protocol_infos[1], "http-get:*:audio/x-dsf:*");
    assert_eq!(s.mute_sets, [true]);
    assert_eq!(s.volume_sets, [50]);
    assert!(s.actions.contains(&"Pause".to_owned()));
    assert!(s.actions.contains(&"Stop".to_owned()));
    drop(s);

    // Previous URL was withdrawn.
    let u = http::parse_url(&first_uri).unwrap();
    let r = http::request(&u.authority, "GET", &u.path, &[], b"", Duration::from_secs(5)).unwrap();
    assert_eq!(r.status, 404);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn falls_back_to_flac_when_renderer_does_not_list_dsd() {
    let dir = std::env::temp_dir().join(format!("dsdamp-netout-upnp-flac-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dsf_path = dir.join("sine.dsf");
    write_dsf(&dsf_path, 0.5);

    let state = Arc::new(Mutex::new(FakeState::new("http-get:*:audio/flac:*")));
    state.lock().unwrap().auto_stop_after_polls = Some(1);
    let device = spawn_fake_renderer(Arc::clone(&state));
    let player = Player::spawn(Box::new(UpnpRenderer::new(device))).unwrap();
    let events = player.subscribe();

    player.send(Command::Open(vec![dsf_path])).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for queue end");
        if let Ok(e) = events.recv_timeout(Duration::from_millis(50)) {
            if e == Event::QueueEnded {
                break;
            }
            if let Event::TrackFailed { error, .. } = e {
                panic!("track failed: {error}");
            }
        }
    }

    let s = state.lock().unwrap();
    assert_eq!(s.protocol_infos[0], "http-get:*:audio/flac:*");
    let flac = &s.fetched_bytes[0];
    assert_eq!(&flac[..4], b"fLaC");
    let mut r = FlacReader::new(std::io::Cursor::new(flac.clone())).unwrap();
    let info = r.info();
    assert_eq!(info.sample_rate, 88_200);
    assert_eq!(info.channels, 2);
    let mut chans = vec![Vec::new(); usize::from(info.channels)];
    let mut frames = 0u64;
    loop {
        let n = r.read_frames(1 << 16, &mut chans).unwrap();
        if n == 0 {
            break;
        }
        frames += n as u64;
    }
    assert!(frames > 40_000);
    let peak = chans[0].iter().skip(8820).fold(0.0f64, |m, v| m.max(v.abs()));
    assert!((peak - 0.5).abs() < 0.03, "peak {peak}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hands_the_next_track_over_and_the_player_advances() {
    let dir = std::env::temp_dir().join(format!("dsdamp-netout-upnp-gapless-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    let a_bytes = write_wav(&a, 44_100);
    write_wav(&b, 22_050);

    let state = Arc::new(Mutex::new(FakeState::new("http-get:*:audio/x-wav:*")));
    state.lock().unwrap().cross_after_polls = Some(1);
    let device = spawn_fake_renderer(Arc::clone(&state));
    let player = Player::spawn(Box::new(UpnpRenderer::new(device))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![a, b])).unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "the player never advanced to the second track");
        if let Ok(Event::State(st)) = events.recv_timeout(Duration::from_millis(50)) {
            if st.index == Some(1) && st.status == Status::Playing {
                break;
            }
        }
    }
    let s = state.lock().unwrap();
    assert_eq!(s.next_sets.len(), 1, "one SetNextAVTransportURI");
    assert_eq!(s.actions.iter().filter(|a| *a == "SetAVTransportURI").count(), 1, "no second start");
    assert_eq!(s.fetched_bytes[0], a_bytes);
    assert_eq!(s.fetched_bytes.len(), 2);
    drop(s);
    player.send(Command::Stop).unwrap();
    wait_for_status(&events, Status::Stopped);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn starts_each_track_afresh_when_the_renderer_refuses_the_next_uri() {
    let dir = std::env::temp_dir().join(format!("dsdamp-netout-upnp-nogap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    write_wav(&a, 44_100);
    write_wav(&b, 22_050);

    let state = Arc::new(Mutex::new(FakeState::new("http-get:*:audio/x-wav:*")));
    {
        let mut s = state.lock().unwrap();
        s.reject_set_next = true;
        s.auto_stop_after_polls = Some(1);
    }
    let device = spawn_fake_renderer(Arc::clone(&state));
    let player = Player::spawn(Box::new(UpnpRenderer::new(device))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![a, b])).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "the second track never started");
        if let Ok(Event::State(st)) = events.recv_timeout(Duration::from_millis(50)) {
            if st.index == Some(1) && st.status == Status::Playing {
                break;
            }
        }
    }
    let s = state.lock().unwrap();
    assert!(s.next_sets.is_empty());
    assert_eq!(s.actions.iter().filter(|a| *a == "SetAVTransportURI").count(), 2);
    drop(s);
    player.send(Command::Stop).unwrap();
    wait_for_status(&events, Status::Stopped);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sends_dsd64_as_dop_in_flac_when_asked() {
    let dir = std::env::temp_dir().join(format!("dsdamp-netout-upnp-dop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dsf = dir.join("sine.dsf");
    write_dsf(&dsf, 0.25);

    let state = Arc::new(Mutex::new(FakeState::new("http-get:*:audio/flac:*")));
    let device = spawn_fake_renderer(Arc::clone(&state));
    let player = Player::spawn(Box::new(UpnpRenderer::new(device).with_dop(true))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![dsf])).unwrap();
    wait_for_status(&events, Status::Playing);
    player.send(Command::Stop).unwrap();
    wait_for_status(&events, Status::Stopped);

    let s = state.lock().unwrap();
    let mut r = FlacReader::new(std::io::Cursor::new(s.fetched_bytes[0].clone())).unwrap();
    let info = r.info();
    assert_eq!(info.sample_rate, 176_400);
    assert_eq!(info.channels, 2);
    let mut chans = vec![Vec::new(); 2];
    let mut frames = 0usize;
    loop {
        let n = r.read_frames(1 << 15, &mut chans).unwrap();
        if n == 0 {
            break;
        }
        frames += n;
    }
    assert_eq!(frames, 44_100);
    // Samples come back as fractions of full scale; the marker is the top byte.
    let marker = |v: f64| ((v * 8_388_608.0).round() as i32 >> 16) as u8;
    for (i, v) in chans[0].iter().enumerate().take(64) {
        assert_eq!(marker(*v), if i % 2 == 0 { 0x05 } else { 0xFA }, "marker at {i}");
    }
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}
