//! Loopback stand-in for another app. No DAC.

use super::proto::LineDecoder;
use super::{MpdServer, canonical_root};
use crate::{Session, outputs};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[test]
fn a_client_adds_a_library_file_and_another_client_sees_the_change() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = std::env::temp_dir().join(format!("dsdamp-mpd-play-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir)?;
    std::fs::write(dir.join("tone.wav"), silence_wav(44_100 * 5))?;
    let root = canonical_root(&dir)?;
    let session = Arc::new(Mutex::new(Session::start(outputs::null())?));
    let server = MpdServer::spawn(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), session, Some(root))?;
    let mut client = dial(server.local_addr())?;
    let greeting = read_line(&mut client)?;
    assert_eq!(greeting, "OK MPD 0.21.0");

    assert_eq!(round(&mut client, "ping")?, "OK\n");
    let listed = round(&mut client, "lsinfo")?;
    assert!(listed.contains("file: tone.wav\n"), "{listed}");
    assert!(round(&mut client, "add ../tone.wav")?.starts_with("ACK "));
    assert_eq!(round(&mut client, "add tone.wav")?, "OK\n");
    let info = wait_round(&mut client, "playlistinfo", "file: tone.wav")?;
    assert!(info.contains("file: tone.wav\n"), "{info}");
    assert!(info.contains("Id: 1\n"), "{info}");

    let batch = round(&mut client, "command_list_ok_begin\nstatus\ncommand_list_end")?;
    assert!(batch.contains("list_OK\n"), "{batch}");
    assert!(batch.contains("state: stop\n"), "{batch}");
    assert!(round(&mut client, "commands")?.contains("command: idle\n"));

    assert_eq!(round(&mut client, "play")?, "OK\n");
    let playing = wait_status(&mut client, "state: play")?;
    assert!(playing.contains("state: play\n"), "{playing}");
    assert_eq!(round(&mut client, "pause")?, "OK\n");
    let paused = wait_status(&mut client, "state: pause")?;
    assert!(paused.contains("state: pause\n"), "{paused}");

    let mut other = dial(server.local_addr())?;
    let _ = read_line(&mut other)?;
    other.write_all(b"idle\n")?;
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(round(&mut client, "setvol 40")?, "OK\n");
    let changed = read_reply(&mut other)?;
    assert!(changed.contains("changed: mixer\n"), "{changed}");
    assert!(changed.ends_with("OK\n"), "{changed}");

    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// A page in this machine's browser can send a request to the loopback interface.
#[test]
fn a_web_page_cannot_send_commands_in_a_request_body() -> Result<(), Box<dyn std::error::Error>> {
    let session = Arc::new(Mutex::new(Session::start(outputs::null())?));
    let server = MpdServer::spawn(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Arc::clone(&session), None)?;
    let mut page = dial(server.local_addr())?;
    page.write_all(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 9\r\n\r\nsetvol 1\n")?;
    let mut answer = String::new();
    let _ = page.read_to_string(&mut answer);
    assert_eq!(answer, "OK MPD 0.21.0\n");
    let mut client = dial(server.local_addr())?;
    let _ = read_line(&mut client)?;
    assert!(round(&mut client, "status")?.contains("volume: 100\n"));
    Ok(())
}

fn dial(addr: SocketAddr) -> std::io::Result<TcpStream> {
    let stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

fn round(stream: &mut TcpStream, command: &str) -> std::io::Result<String> {
    stream.write_all(command.as_bytes())?;
    if !command.ends_with('\n') {
        stream.write_all(b"\n")?;
    }
    read_reply(stream)
}

fn read_line(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut dec = LineDecoder::new();
    let mut buf = [0u8; 256];
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                dec.push(&buf[..n]).map_err(|_| std::io::Error::other("line too long"))?;
                if let Some(line) = dec.next_line() {
                    return Ok(line);
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => {
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no greeting"))
}

fn read_reply(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut dec = LineDecoder::new();
    let mut out = String::new();
    let mut buf = [0u8; 1024];
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if dec.push(&buf[..n]).is_err() {
                    return Err(std::io::Error::other("line too long"));
                }
                while let Some(line) = dec.next_line() {
                    out.push_str(&line);
                    out.push('\n');
                    if line == "OK" || line.starts_with("ACK ") {
                        return Ok(out);
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => {
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no reply"))
}

fn wait_status(stream: &mut TcpStream, needle: &str) -> std::io::Result<String> {
    wait_round(stream, "status", needle)
}

fn wait_round(stream: &mut TcpStream, command: &str, needle: &str) -> std::io::Result<String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut last = String::new();
    while Instant::now() < deadline {
        last = round(stream, command)?;
        if last.contains(needle) {
            return Ok(last);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(last)
}

/// 16-bit stereo silence at 44.1 kHz, `frames` frames long.
fn silence_wav(frames: u32) -> Vec<u8> {
    let data_len = frames * 4;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend(b"RIFF");
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVE");
    bytes.extend(b"fmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(44_100u32.to_le_bytes());
    bytes.extend((44_100u32 * 4).to_le_bytes());
    bytes.extend(4u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.resize(bytes.len() + data_len as usize, 0);
    bytes
}
