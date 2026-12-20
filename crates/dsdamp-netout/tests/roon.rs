//! End-to-end tests against an in-process fake Roon Core speaking SOOD, RFC 6455 WebSocket,
//! MOO/1, `registry:1`, `transport:2`, and `audioinput:1`.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test by panicking")]

use dsdamp_engine::renderer::Renderer;
use dsdamp_netout::http::parse_url;
use dsdamp_netout::roon::moo::{self, MooMessage, Verb};
use dsdamp_netout::roon::sood::{self, CORE_SERVICE_ID, Kind, Packet};
use dsdamp_netout::roon::ws;
use dsdamp_netout::roon::{RoonClient, RoonRenderer, TokenStore, discover_at};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Shared log of calls received by the fake Core.
#[derive(Debug, Default)]
struct CoreLog {
    register_tokens: Vec<Option<String>>,
    begin_sessions: Vec<Value>,
    plays: Vec<Value>,
    end_sessions: Vec<Value>,
    controls: Vec<Value>,
    volumes: Vec<Value>,
    mutes: Vec<Value>,
    fetched_flac_bytes: Vec<Vec<u8>>,
}

struct FakeCore {
    sood_addr: std::net::SocketAddr,
    ws_addr: std::net::SocketAddr,
    log: Arc<Mutex<CoreLog>>,
    threads: Vec<JoinHandle<()>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeCore {
    fn start() -> FakeCore {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let log = Arc::new(Mutex::new(CoreLog::default()));

        let ws_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();

        let sood_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sood_sock.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let sood_addr = sood_sock.local_addr().unwrap();

        let sood_thread = {
            let stop = Arc::clone(&stop);
            let http_port = ws_addr.port();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let Ok((n, from)) = sood_sock.recv_from(&mut buf) else { continue };
                    let Ok(pkt) = sood::parse_packet(&buf[..n]) else { continue };
                    if pkt.kind != Kind::Query {
                        continue;
                    }
                    let mut props = BTreeMap::new();
                    props.insert("service_id".to_owned(), Some(CORE_SERVICE_ID.to_owned()));
                    props.insert("unique_id".to_owned(), Some("fake-core-uuid".to_owned()));
                    props.insert("http_port".to_owned(), Some(http_port.to_string()));
                    props.insert("display_name".to_owned(), Some("Fake Core".to_owned()));
                    props.insert("display_version".to_owned(), Some("2.0".to_owned()));
                    if let Some(Some(tid)) = pkt.props.get("_tid") {
                        props.insert("_tid".to_owned(), Some(tid.clone()));
                    }
                    let resp = sood::encode_packet(&Packet { kind: Kind::Response, props }).unwrap();
                    let _ = sood_sock.send_to(&resp, from);
                }
            })
        };

        ws_listener.set_nonblocking(true).unwrap();
        let ws_thread = {
            let stop = Arc::clone(&stop);
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let mut handlers = Vec::new();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    match ws_listener.accept() {
                        Ok((stream, _)) => {
                            let log = Arc::clone(&log);
                            handlers.push(std::thread::spawn(move || handle_ws_client(stream, &log)));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
                for h in handlers {
                    let _ = h.join();
                }
            })
        };

        FakeCore { sood_addr, ws_addr, log, threads: vec![sood_thread, ws_thread], stop }
    }
}

impl Drop for FakeCore {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn read_ws_frame(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut b2 = [0u8; 2];
    stream.read_exact(&mut b2).ok()?;
    let opcode = b2[0] & 0x0f;
    let masked = b2[1] & 0x80 != 0;
    let len = match b2[1] & 0x7f {
        126 => {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext).ok()?;
            usize::from(u16::from_be_bytes(ext))
        }
        127 => {
            let mut ext = [0u8; 8];
            stream.read_exact(&mut ext).ok()?;
            usize::try_from(u64::from_be_bytes(ext)).ok()?
        }
        n => usize::from(n),
    };
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask).ok()?;
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).ok()?;
    if masked {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i & 3];
        }
    }
    Some((opcode, payload))
}

fn send_ws_server_binary(stream: &mut TcpStream, payload: &[u8]) {
    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.push(0x82);
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    let _ = stream.write_all(&frame);
    let _ = stream.flush();
}

fn send_moo(stream: &mut TcpStream, msg: &MooMessage) {
    let bytes = msg.encode().unwrap();
    send_ws_server_binary(stream, &bytes);
}

fn fetch_http(url: &str) -> Vec<u8> {
    let u = parse_url(url).unwrap();
    let mut c = TcpStream::connect(&u.authority).unwrap();
    write!(c, "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", u.path, u.authority).unwrap();
    let mut raw = Vec::new();
    c.read_to_end(&mut raw).unwrap();
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    raw[end + 4..].to_vec()
}

fn fake_zones(state: &str) -> Value {
    json!({
        "zones": [
            {
                "zone_id": "zone-study",
                "display_name": "Study",
                "state": state,
                "is_pause_allowed": true,
                "is_next_allowed": false,
                "outputs": [
                    {
                        "output_id": "out-study",
                        "display_name": "Study DAC",
                        "volume": { "type": "number", "min": 0, "max": 100, "value": 45, "step": 1, "is_muted": false }
                    }
                ]
            },
            {
                "zone_id": "zone-fixed",
                "display_name": "Kitchen Fixed",
                "state": "stopped",
                "is_pause_allowed": true,
                "outputs": [
                    { "output_id": "out-fixed", "display_name": "Kitchen Line Out" }
                ]
            }
        ]
    })
}

fn handle_ws_client(mut stream: TcpStream, log: &Arc<Mutex<CoreLog>>) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut b).unwrap_or(0) == 0 {
            return;
        }
        head.push(b[0]);
    }
    let head_str = String::from_utf8_lossy(&head);
    let key = head_str
        .lines()
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("sec-websocket-key")))
        .map(|(_, v)| v.trim())
        .unwrap();
    let accept = ws::compute_accept(key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut zone_sub_id: Option<u64> = None;
    while let Some((opcode, payload)) = read_ws_frame(&mut stream) {
        if opcode == 0x8 {
            break;
        }
        if opcode != 0x2 {
            continue;
        }
        let Ok(msg) = moo::parse(&payload) else { continue };
        if msg.verb != Verb::Request {
            continue;
        }
        let body = msg.json().ok().flatten().unwrap_or(Value::Null);
        match msg.name.as_str() {
            "com.roonlabs.registry:1/info" => {
                let b = json!({
                    "core_id": "fake-core-uuid",
                    "display_name": "Fake Core",
                    "display_version": "2.0"
                });
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "Success", Some(&b)).unwrap());
            }
            "com.roonlabs.registry:1/register" => {
                let tok = body.get("token").and_then(Value::as_str).map(str::to_owned);
                log.lock().unwrap().register_tokens.push(tok);
                let b = json!({
                    "core_id": "fake-core-uuid",
                    "display_name": "Fake Core",
                    "display_version": "2.0",
                    "token": "issued-token-123"
                });
                send_moo(
                    &mut stream,
                    &MooMessage::continue_msg(msg.request_id, "Registered", Some(&b)).unwrap(),
                );
            }
            "com.roonlabs.transport:2/subscribe_zones" => {
                zone_sub_id = Some(msg.request_id);
                let z = fake_zones("stopped");
                send_moo(
                    &mut stream,
                    &MooMessage::continue_msg(msg.request_id, "Subscribed", Some(&z)).unwrap(),
                );
            }
            "com.roonlabs.audioinput:1/begin_session" => {
                log.lock().unwrap().begin_sessions.push(body);
                let b = json!({ "session_id": "sess-1" });
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "Success", Some(&b)).unwrap());
            }
            "com.roonlabs.audioinput:1/play" => {
                let url = body.get("media_url").and_then(Value::as_str).map(str::to_owned);
                log.lock().unwrap().plays.push(body);
                if let Some(u) = url {
                    let bytes = fetch_http(&u);
                    log.lock().unwrap().fetched_flac_bytes.push(bytes);
                }
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "Success", None).unwrap());
                if let Some(zid) = zone_sub_id {
                    let changed = json!({
                        "zones_changed": [fake_zones("playing")["zones"][0].clone()]
                    });
                    send_moo(&mut stream, &MooMessage::continue_msg(zid, "Changed", Some(&changed)).unwrap());
                }
            }
            "com.roonlabs.audioinput:1/end_session" => {
                log.lock().unwrap().end_sessions.push(body);
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "Success", None).unwrap());
                if let Some(zid) = zone_sub_id {
                    let changed = json!({
                        "zones_changed": [fake_zones("stopped")["zones"][0].clone()]
                    });
                    send_moo(&mut stream, &MooMessage::continue_msg(zid, "Changed", Some(&changed)).unwrap());
                }
            }
            "com.roonlabs.transport:2/control" => {
                let ctrl = body.get("control").and_then(Value::as_str).unwrap_or_default().to_owned();
                log.lock().unwrap().controls.push(body);
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "Success", None).unwrap());
                if let Some(zid) = zone_sub_id {
                    let st = if ctrl == "pause" { "paused" } else { "playing" };
                    let changed = json!({
                        "zones_changed": [fake_zones(st)["zones"][0].clone()]
                    });
                    send_moo(&mut stream, &MooMessage::continue_msg(zid, "Changed", Some(&changed)).unwrap());
                }
            }
            "com.roonlabs.transport:2/change_volume" => {
                log.lock().unwrap().volumes.push(body);
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "Success", None).unwrap());
            }
            "com.roonlabs.transport:2/mute" => {
                log.lock().unwrap().mutes.push(body);
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "Success", None).unwrap());
            }
            _ => {
                send_moo(&mut stream, &MooMessage::complete(msg.request_id, "InvalidRequest", None).unwrap());
            }
        }
    }
}

fn write_test_wav(path: &Path, secs: u32) {
    let frames = 44_100 * secs;
    let data = frames * 4;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&44_100u32.to_le_bytes());
    b.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for n in 0..frames {
        let v = ((f64::from(n) * 0.0627).sin() * 8000.0) as i16;
        b.extend_from_slice(&v.to_le_bytes());
        b.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, b).unwrap();
}

fn temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let d = std::env::temp_dir().join(format!("dsdamp-roon-test-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn discovery_pairing_play_pause_volume_next_and_stop() {
    let core = FakeCore::start();
    let dir = temp_dir("e2e");
    let store_path = dir.join("roon.json");
    let wav = dir.join("track.wav");
    write_test_wav(&wav, 3);

    // 1. SOOD discovery.
    let cores = discover_at(core.sood_addr, Duration::from_millis(500)).unwrap();
    assert_eq!(cores.len(), 1);
    assert_eq!(cores[0].name, "Fake Core");
    assert_eq!(cores[0].http_port, core.ws_addr.port());

    // 2. First connect pairs and persists token.
    let client = Arc::new(
        RoonClient::connect(&cores[0].authority, Some(store_path.clone()), Duration::from_secs(5)).unwrap(),
    );
    let saved = TokenStore::load(&store_path).unwrap();
    assert_eq!(saved.token("fake-core-uuid"), Some("issued-token-123"));
    assert_eq!(client.zones().len(), 2);

    // 3. Play track 1 on "Study".
    let zone = client.find_zone(Some("study")).unwrap();
    let mut renderer = RoonRenderer::new(Arc::clone(&client), zone);
    let info = renderer.start(dsdamp_engine::source::open(&wav).unwrap()).unwrap();
    assert_eq!(info.device, "Roon Study");
    assert!(info.format.contains("FLAC 24-bit 44.1 kHz"));
    assert_eq!(renderer.session_id(), Some("sess-1"));

    // 4. Pause, resume, volume, mute.
    renderer.set_paused(true).unwrap();
    renderer.set_paused(false).unwrap();
    assert_eq!(renderer.zone_volume().unwrap().value, Some(45.0));
    renderer.set_volume(150.0).unwrap(); // clamped to 100
    renderer.set_muted(true).unwrap();

    // 5. Next track reuses the same session_id (no extra begin_session or end_session).
    renderer.start(dsdamp_engine::source::open(&wav).unwrap()).unwrap();
    assert_eq!(renderer.session_id(), Some("sess-1"));

    // 6. Stop closes the audioinput session.
    renderer.stop();
    assert_eq!(renderer.session_id(), None);

    // 7. Reconnect sends the persisted token.
    let _client2 =
        RoonClient::connect(&cores[0].authority, Some(store_path.clone()), Duration::from_secs(5)).unwrap();

    // Verify fake Core observations.
    let log = core.log.lock().unwrap();
    assert_eq!(log.register_tokens, vec![None, Some("issued-token-123".to_owned())]);
    assert_eq!(log.begin_sessions.len(), 1);
    assert_eq!(log.plays.len(), 2);
    assert_eq!(log.end_sessions.len(), 1);
    assert_eq!(log.controls.len(), 2);
    assert_eq!(log.controls[0]["control"], "pause");
    assert_eq!(log.controls[1]["control"], "play");
    assert_eq!(log.volumes.len(), 1);
    assert_eq!(log.volumes[0]["value"], 100.0);
    assert_eq!(log.mutes.len(), 1);
    assert_eq!(log.mutes[0]["how"], "mute");
    assert_eq!(log.fetched_flac_bytes.len(), 2);
    for flac in &log.fetched_flac_bytes {
        assert_eq!(&flac[..4], b"fLaC");
    }

    // 8. Fixed-volume zone refuses set_volume.
    let fixed = client.find_zone(Some("Kitchen Fixed")).unwrap();
    let fixed_renderer = RoonRenderer::new(Arc::clone(&client), fixed);
    assert!(fixed_renderer.zone_volume().is_none());
    assert!(fixed_renderer.set_volume(50.0).is_err());

    drop(log);
    let _ = std::fs::remove_dir_all(&dir);
}
