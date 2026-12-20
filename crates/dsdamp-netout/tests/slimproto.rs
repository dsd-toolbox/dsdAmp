//! End-to-end tests for the SlimProto output using a fake squeezelite player over loopback.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test by panicking")]

use dsdamp_engine::player::{Command, Event, Player, Status};
use dsdamp_netout::flac::FlacWriter;
use dsdamp_netout::slimproto::wire::UNITY_GAIN;
use dsdamp_netout::slimproto::{SlimprotoRenderer, SlimprotoServer};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn write_wav_16bit(path: &Path, samples: &[i16], rate: u32, channels: u16) -> Vec<u8> {
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    let data_len = pcm.len() as u32;
    let byte_rate = rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // integer PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);
    std::fs::write(path, &wav).unwrap();
    pcm
}

fn write_flac(path: &Path, frames: usize, rate: u32) -> Vec<u8> {
    let file = File::create(path).unwrap();
    let mut w = FlacWriter::new(BufWriter::new(file), 2, rate, Some(frames as u64)).unwrap();
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = ((i as f64 * 0.05).sin() * 1_000_000.0) as i32;
        samples.push(v);
        samples.push(-v);
    }
    w.write(&samples).unwrap();
    let _ = w.finish().unwrap();
    std::fs::read(path).unwrap()
}

fn send_player_packet(sock: &mut TcpStream, opcode: &[u8; 4], payload: &[u8]) {
    sock.write_all(opcode).unwrap();
    sock.write_all(&(payload.len() as u32).to_be_bytes()).unwrap();
    sock.write_all(payload).unwrap();
    sock.flush().unwrap();
}

fn send_helo(sock: &mut TcpStream, mac: [u8; 6], caps: &str) {
    let mut p = Vec::new();
    p.push(12); // device_id
    p.push(0); // revision
    p.extend_from_slice(&mac);
    p.extend_from_slice(&[0u8; 16]); // uuid
    p.extend_from_slice(&0u16.to_be_bytes()); // wlan
    p.extend_from_slice(&0u64.to_be_bytes()); // bytes_received
    p.extend_from_slice(b"EN");
    p.extend_from_slice(caps.as_bytes());
    send_player_packet(sock, b"HELO", &p);
}

fn send_stat(sock: &mut TcpStream, event: &[u8; 4], jiffies: u32, elapsed_ms: u32) {
    let mut p = vec![0u8; 53];
    p[0..4].copy_from_slice(event);
    p[25..29].copy_from_slice(&jiffies.to_be_bytes());
    p[37..41].copy_from_slice(&(elapsed_ms / 1000).to_be_bytes());
    p[43..47].copy_from_slice(&elapsed_ms.to_be_bytes());
    send_player_packet(sock, b"STAT", &p);
}

fn read_server_frame(sock: &mut TcpStream) -> Option<([u8; 4], Vec<u8>)> {
    let mut len_buf = [0u8; 2];
    match sock.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
            return None;
        }
        Err(_) => return None,
    }
    let body_len = u16::from_be_bytes(len_buf) as usize;
    let mut body = vec![0u8; body_len];
    sock.read_exact(&mut body).unwrap();
    let op = [body[0], body[1], body[2], body[3]];
    Some((op, body[4..].to_vec()))
}

fn pull_http(ip: Ipv4Addr, port: u16, req_line: &str) -> (String, Vec<u8>) {
    let mut s = TcpStream::connect(SocketAddr::new(IpAddr::V4(ip), port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(req_line.as_bytes()).unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).unwrap();
    let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&all[..split]).into_owned();
    (head, all[split + 4..].to_vec())
}

#[derive(Default)]
struct Recorded {
    audg: Vec<(u32, u32, u8)>,
    strm_cmds: Vec<u8>,
    strm_params: Option<[u8; 7]>,
    stream_bytes: Vec<u8>,
    last_http_req: Option<(Ipv4Addr, u16, String)>,
    heartbeat_echoed: Option<u32>,
}

fn run_fake_player(
    mut sock: TcpStream,
    mac: [u8; 6],
    name: &str,
    rec: Arc<Mutex<Recorded>>,
    auto_finish: bool,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    sock.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    send_helo(&mut sock, mac, "Model=squeezelite,MaxSampleRate=192000,flc,pcm");
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && !stop.load(std::sync::atomic::Ordering::Relaxed) {
        let Some((op, payload)) = read_server_frame(&mut sock) else { continue };
        match &op {
            b"SETD" if payload == [0] => {
                let mut r = vec![0u8];
                r.extend_from_slice(name.as_bytes());
                r.push(0);
                send_player_packet(&mut sock, b"SETD", &r);
                send_stat(&mut sock, b"STMt", 42_424, 0);
            }
            b"audg" if payload.len() == 18 => {
                let dvc = payload[8];
                let l = u32::from_be_bytes([payload[10], payload[11], payload[12], payload[13]]);
                let r = u32::from_be_bytes([payload[14], payload[15], payload[16], payload[17]]);
                rec.lock().unwrap().audg.push((l, r, dvc));
            }
            b"strm" if payload.len() >= 24 => {
                let cmd = payload[0];
                rec.lock().unwrap().strm_cmds.push(cmd);
                match cmd {
                    b't' => {
                        let ts = u32::from_be_bytes([payload[14], payload[15], payload[16], payload[17]]);
                        if ts == 42_424 {
                            rec.lock().unwrap().heartbeat_echoed = Some(ts);
                        }
                    }
                    b's' => {
                        let params = [
                            payload[0], payload[1], payload[2], payload[3], payload[4], payload[5],
                            payload[6],
                        ];
                        let port = u16::from_be_bytes([payload[18], payload[19]]);
                        let ip = Ipv4Addr::from([payload[20], payload[21], payload[22], payload[23]]);
                        let req = String::from_utf8_lossy(&payload[24..]).into_owned();
                        let (head, body) = pull_http(ip, port, &req);
                        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
                        {
                            let mut r = rec.lock().unwrap();
                            r.strm_params = Some(params);
                            r.stream_bytes = body;
                            r.last_http_req = Some((ip, port, req));
                        }
                        send_stat(&mut sock, b"STMc", 1, 0);
                        send_stat(&mut sock, b"STMs", 2, 0);
                        send_stat(&mut sock, b"STMt", 3, 500);
                        if auto_finish {
                            send_stat(&mut sock, b"STMd", 4, 1000);
                            send_stat(&mut sock, b"STMu", 5, 1000);
                        }
                    }
                    b'p' => send_stat(&mut sock, b"STMp", 6, 500),
                    b'u' => send_stat(&mut sock, b"STMr", 7, 500),
                    b'q' => break,
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[test]
fn streams_flac_bit_perfect_with_transport_volume_and_heartbeat() {
    let dir = std::env::temp_dir().join(format!("dsdamp-slimproto-flac-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let flac_path = dir.join("test.flac");
    let expected = write_flac(&flac_path, 4410, 44_100);

    let tcp_bind = SocketAddr::from(([127, 0, 0, 1], 0));
    let udp_bind = SocketAddr::from(([127, 0, 0, 1], 0));
    let server = SlimprotoServer::bind_with_discovery(tcp_bind, udp_bind, "dsdamp-test").unwrap();

    // Verify UDP discovery reply.
    let probe_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    probe_sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    probe_sock.send_to(b"eIPAD\0NAME\0", server.discovery_addr().unwrap()).unwrap();
    let mut dgram = [0u8; 256];
    let (n, _) = probe_sock.recv_from(&mut dgram).unwrap();
    assert_eq!(dgram[0], b'E');
    assert!(dgram[..n].windows(11).any(|w| w == b"dsdamp-test"));

    let rec = Arc::new(Mutex::new(Recorded::default()));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let conn = TcpStream::connect(server.addr()).unwrap();
    let th = {
        let (rec, stop) = (Arc::clone(&rec), Arc::clone(&stop));
        std::thread::spawn(move || {
            run_fake_player(conn, [0xde, 0xad, 0xbe, 0xef, 0x00, 0x01], "Bench", rec, true, stop);
        })
    };

    let dev = server.wait_for_player(Some("Bench"), Duration::from_secs(5)).unwrap();
    let player = Player::spawn(Box::new(SlimprotoRenderer::new(Arc::clone(&server), &dev))).unwrap();
    let events = player.subscribe();
    player.send(Command::SetVolume(-6.0206)).unwrap();
    player.send(Command::Open(vec![flac_path])).unwrap();

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_playing = false;
    while Instant::now() < deadline {
        if let Ok(e) = events.recv_timeout(Duration::from_millis(50)) {
            match e {
                Event::State(s) if s.status == Status::Playing => saw_playing = true,
                Event::QueueEnded => break,
                Event::TrackFailed { error, .. } => panic!("track failed: {error}"),
                _ => {}
            }
        }
    }
    assert!(saw_playing);
    let r = rec.lock().unwrap();
    assert_eq!(r.stream_bytes, expected, "FLAC bytes must be bit-perfect");
    assert_eq!(r.heartbeat_echoed, Some(42_424));
    assert!(r.audg.iter().any(|&(l, r, dvc)| l == UNITY_GAIN && r == UNITY_GAIN && dvc == 1));
    assert!(r.audg.iter().any(|&(l, _, dvc)| (i64::from(l) - 32768).abs() <= 4 && dvc == 1));
    let (ip, port, req) = r.last_http_req.clone().unwrap();
    drop(r);
    // The published file is withdrawn after playback finishes.
    let (head, _) = pull_http(ip, port, &req);
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    drop(player);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = th.join();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn streams_wav_pcm_bit_perfect_and_sends_pause_resume_stop() {
    let dir = std::env::temp_dir().join(format!("dsdamp-slimproto-wav-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav_path = dir.join("test.wav");
    let samples: Vec<i16> = (0..8820).map(|i| ((i % 200) * 100 - 10_000) as i16).collect();
    let expected_pcm = write_wav_16bit(&wav_path, &samples, 44_100, 2);

    let server = SlimprotoServer::bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
    let rec = Arc::new(Mutex::new(Recorded::default()));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let conn = TcpStream::connect(server.addr()).unwrap();
    let th = {
        let (rec, stop) = (Arc::clone(&rec), Arc::clone(&stop));
        std::thread::spawn(move || {
            run_fake_player(conn, [0xde, 0xad, 0xbe, 0xef, 0x00, 0x02], "Desk", rec, false, stop);
        })
    };

    let dev = server.wait_for_player(Some("de:ad:be:ef:00:02"), Duration::from_secs(5)).unwrap();
    let player = Player::spawn(Box::new(SlimprotoRenderer::new(Arc::clone(&server), &dev))).unwrap();
    player.send(Command::Open(vec![wav_path])).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && rec.lock().unwrap().stream_bytes.is_empty() {
        std::thread::sleep(Duration::from_millis(25));
    }
    player.send(Command::Pause).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    player.send(Command::Play).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    player.send(Command::Stop).unwrap();
    let _ = th.join();
    drop(stop);

    let r = rec.lock().unwrap();
    assert_eq!(r.stream_bytes, expected_pcm, "WAV raw PCM bytes must be bit-perfect");
    assert_eq!(r.strm_params, Some(*b"s1p1321"), "expected raw PCM 16-bit 44.1kHz stereo LE");
    assert!(r.strm_cmds.contains(&b's'));
    assert!(r.strm_cmds.contains(&b'p'));
    assert!(r.strm_cmds.contains(&b'u'));
    assert!(r.strm_cmds.contains(&b'q'));
    let _ = std::fs::remove_dir_all(dir);
}
