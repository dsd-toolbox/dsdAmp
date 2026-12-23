//! `dsdamp-cli serve --headless` end to end over the loopback interface, into the null output.
//! No DAC, no multicast, no terminal. Unix only: the test stops the daemon with SIGTERM.
#![cfg(unix)]

use dsdamp_control::remote::{Notice, RemoteClient, Snapshot};
use dsdamp_control::{Command, SacdArea};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command as Process, ExitStatus, Stdio};
use std::time::{Duration, Instant};

type Outcome = Result<(), Box<dyn std::error::Error>>;

const WAIT: Duration = Duration::from_secs(10);
const CODE: &str = "135790";

struct Daemon {
    child: Child,
    log: BufReader<ChildStderr>,
    addr: SocketAddr,
    mpd: Option<SocketAddr>,
}

impl Daemon {
    fn start(extra: &[&str]) -> Result<Daemon, Box<dyn std::error::Error>> {
        let mut child = process(&["--bind", "127.0.0.1:0", "--code", CODE]).args(extra).spawn()?;
        let mut log = BufReader::new(child.stderr.take().ok_or("no standard error")?);
        let (mut addr, mut mpd) = (None, None);
        loop {
            let mut line = String::new();
            if log.read_line(&mut line)? == 0 {
                return Err(format!("the daemon ended: {}", child.wait()?).into());
            }
            let line = line.trim_start_matches("dsdamp-cli: ").trim();
            if let Some(text) = line.strip_prefix("listen ") {
                addr = Some(text.parse()?);
            } else if let Some(text) = line.strip_prefix("mpd ") {
                mpd = Some(text.parse()?);
            } else if line.starts_with("output ") {
                break;
            }
        }
        Ok(Daemon { child, log, addr: addr.ok_or("no address in the log")?, mpd })
    }

    fn pair(&self) -> dsdamp_control::remote::Result<RemoteClient> {
        RemoteClient::connect_pair(self.addr, CODE, WAIT)
    }

    /// Sends SIGTERM and returns the exit status, how long it took and the rest of the log.
    fn terminate(mut self) -> Result<(ExitStatus, Duration, String), Box<dyn std::error::Error>> {
        let started = Instant::now();
        assert!(Process::new("kill").args(["-TERM", &self.child.id().to_string()]).status()?.success());
        while started.elapsed() < WAIT {
            if let Some(status) = self.child.try_wait()? {
                let took = started.elapsed();
                let mut rest = String::new();
                self.log.read_to_string(&mut rest)?;
                return Ok((status, took, rest));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("the daemon did not stop".into())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// No standard input and no standard output: what a service manager gives it.
fn process(args: &[&str]) -> Process {
    let mut process = Process::new(env!("CARGO_BIN_EXE_dsdamp-cli"));
    process.args(["serve", "--headless", "--output", "null"]).args(args);
    process.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    process
}

/// A folder with `tone.wav`, removed at the end.
struct Music(PathBuf);

impl Music {
    fn new(name: &str) -> std::io::Result<Music> {
        let dir = std::env::temp_dir().join(format!("dsdamp-daemon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("tone.wav"), tone_wav(44_100 * 60))?;
        Ok(Music(dir))
    }

    fn tone(&self) -> PathBuf {
        self.0.join("tone.wav")
    }
}

impl Drop for Music {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_for(
    client: &mut RemoteClient,
    what: &str,
    ok: impl Fn(&Snapshot) -> bool,
) -> Result<Snapshot, Box<dyn std::error::Error>> {
    let started = Instant::now();
    loop {
        let state = client.state()?;
        if ok(&state) {
            return Ok(state);
        }
        if started.elapsed() > WAIT {
            return Err(format!("{what}: {state:?}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_paired_client_plays_changes_settings_and_leaves_without_stopping_the_music() -> Outcome {
    let music = Music::new("play")?;
    let daemon = Daemon::start(&[])?;
    let mut client = daemon.pair()?;
    client.command(Command::Open(vec![music.tone()]))?;
    let state = wait_for(&mut client, "playing", |s| s.status == "playing" && s.position_ms > 0)?;
    assert_eq!(state.title.as_deref(), Some("tone"));

    client.command(Command::SetBitPerfect(true))?;
    client.command(Command::SetHeadroom(-3.0))?;
    client.command(Command::SetFixedVolume(true))?;
    client.command(Command::SetSacdArea(SacdArea::Multichannel))?;
    let state = wait_for(&mut client, "settings", |s| {
        s.details.as_ref().is_some_and(|d| d.bit_perfect && d.fixed_volume && d.sacd_area == "multichannel")
    })?;
    assert!(!state.gain_applied, "bit-perfect mode bypasses the volume");
    let details = state.details.ok_or("no details")?;
    assert_eq!(details.headroom_db, -3.0);
    let track = details.track.ok_or("no track")?;
    assert_eq!((track.container.as_str(), track.rate, track.bit_depth), ("WAV", 44_100, Some(16)));
    assert!(details.output.is_some());
    assert!(details.feed.target_ms > 0);

    // A second client is told about a change the first one makes.
    let mut watcher = RemoteClient::connect_token(daemon.addr, client.token(), WAIT)?;
    client.command(Command::SetHeadroom(-6.0))?;
    let started = Instant::now();
    let mut seen = false;
    while !seen {
        assert!(started.elapsed() < WAIT, "no pushed state");
        seen = watcher.poll()?.iter().any(|event| {
            matches!(event, Notice::State { state }
                if state.details.as_ref().is_some_and(|d| d.headroom_db == -6.0))
        });
    }
    drop(watcher);

    let token = client.token().to_owned();
    let before = client.state()?.position_ms;
    drop(client);
    std::thread::sleep(Duration::from_millis(300));
    let mut again = RemoteClient::connect_token(daemon.addr, &token, WAIT)?;
    let state = wait_for(&mut again, "still playing", |s| s.position_ms > before + 200)?;
    assert_eq!(state.status, "playing");

    // Stopping while a client is connected and music plays.
    let (status, took, log) = daemon.terminate()?;
    assert_eq!(status.code(), Some(0), "{log}");
    assert!(took < Duration::from_secs(5), "took {took:?}");
    assert!(log.contains("stopping"), "{log}");
    Ok(())
}

#[test]
fn a_wrong_code_and_bad_frames_are_refused_and_the_daemon_lives() -> Outcome {
    let daemon = Daemon::start(&[])?;
    let error = RemoteClient::connect_pair(daemon.addr, "000000", WAIT).err().ok_or("paired")?;
    assert!(error.to_string().contains("bad pairing code"), "{error}");
    assert!(RemoteClient::connect_token(daemon.addr, &"ab".repeat(32), WAIT).is_err());

    let frame = |body: &[u8]| {
        let mut bytes = u32::try_from(body.len()).unwrap_or(0).to_le_bytes().to_vec();
        bytes.extend_from_slice(body);
        bytes
    };
    let bad: Vec<Vec<u8>> = vec![
        u32::MAX.to_le_bytes().to_vec(),
        vec![0; 4],
        frame(b"{"),
        frame(b"\xff\xfe"),
        frame("[".repeat(100_000).as_bytes()),
        frame(br#"{"op":"cmd","cmd":{"do":"stop"}}"#),
        frame(br#"{"op":"details"}"#),
        frame(br#"{"op":"hello","api":99}"#),
        b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec(),
    ];
    for bytes in bad {
        let mut stream = TcpStream::connect(daemon.addr)?;
        stream.set_read_timeout(Some(WAIT))?;
        // The daemon may close before it has read everything.
        let _ = stream.write_all(&bytes);
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.is_empty() || answer.contains("reject"), "{answer}");
    }

    // After pairing too, a bad value ends that connection only.
    let mut client = daemon.pair()?;
    let mut other = daemon.pair()?;
    let error = client.command(Command::SetHeadroom(f32::NAN));
    assert!(error.is_err());
    assert_eq!(other.command(Command::SetVolume(-9.0))?.volume_db, -9.0);
    let (status, _, log) = daemon.terminate()?;
    assert_eq!(status.code(), Some(0), "{log}");
    Ok(())
}

#[test]
fn a_taken_port_is_a_clear_error() -> Outcome {
    let taken = TcpListener::bind("127.0.0.1:0")?;
    let addr = taken.local_addr()?.to_string();
    for args in [["--bind", &addr, "--code", CODE], ["--bind", "127.0.0.1:0", "--mpd", &addr]] {
        let done = process(&args).output()?;
        let log = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(1), "{log}");
        assert!(log.contains(&format!("cannot listen on {addr}")), "{log}");
    }
    Ok(())
}

#[test]
fn the_mpd_listener_shares_the_player_and_a_stalled_client_does_not_hold_the_exit() -> Outcome {
    let music = Music::new("mpd")?;
    let root = music.0.to_str().ok_or("temporary folder")?;
    let daemon = Daemon::start(&["--mpd", "127.0.0.1:0", "--root", root])?;
    let addr = daemon.mpd.ok_or("no MPD address in the log")?;
    let mut app = TcpStream::connect(addr)?;
    app.write_all(b"add tone.wav\nplay\n")?;
    let mut client = daemon.pair()?;
    wait_for(&mut client, "playing", |s| s.status == "playing")?;

    // This client asks for far more than the socket buffers hold and reads none of it.
    let mut stalled = TcpStream::connect(addr)?;
    stalled.set_write_timeout(Some(Duration::from_millis(500)))?;
    while stalled.write_all(&b"commands\n".repeat(400)).is_ok() {}
    let (status, took, log) = daemon.terminate()?;
    assert_eq!(status.code(), Some(0), "{log}");
    assert!(took < Duration::from_secs(3), "took {took:?}");
    Ok(())
}

/// 16-bit stereo at 44.1 kHz: a quiet square wave, `frames` frames long.
fn tone_wav(frames: u32) -> Vec<u8> {
    let data_len = frames * 4;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend(b"RIFF");
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(44_100u32.to_le_bytes());
    bytes.extend((44_100u32 * 4).to_le_bytes());
    bytes.extend(4u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    for i in 0..frames {
        let sample: i16 = if (i / 50) % 2 == 0 { 1_000 } else { -1_000 };
        bytes.extend(sample.to_le_bytes());
        bytes.extend(sample.to_le_bytes());
    }
    bytes
}
