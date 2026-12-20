//! The running command line dispatches the keymap, not a second list in `main`.

use std::io::{Read as _, Write as _};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn typed_keys_follow_the_keymap() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("dsdamp-cli-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let wav = dir.join("silence.wav");
    std::fs::write(&wav, silence_wav(44_100 * 20))?;

    let mut child = Command::new(env!("CARGO_BIN_EXE_dsdamp-cli"))
        .args(["play", "--output", "null"])
        .arg(&wav)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("play started without standard input".to_string())?;
    for line in ["z", "x", "c", "v", "b", "p", "s", "n", "f", "r", "R", "S", " ", "", "nope", "q"] {
        writeln!(stdin, "{line}")?;
    }
    drop(stdin);

    let started = Instant::now();
    let status = loop {
        if started.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            let err = read_stderr(&mut child)?;
            return Err(format!("player did not exit\n{err}").into());
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let err = read_stderr(&mut child)?;
    let _ = std::fs::remove_dir_all(&dir);

    assert!(status.success(), "{status}\n{err}");
    assert!(!err.contains("repeat is not available yet"), "{err}");
    assert!(!err.contains("shuffle is not available yet"), "{err}");
    assert!(err.contains("unknown key \"nope\""), "{err}");
    for key in ["b", "s", "z", "x", "c", "v", "n", "p", "f", "r", "R", "S", "q"] {
        assert!(!err.contains(&format!("unknown key \"{key}\"")), "{key}\n{err}");
    }
    Ok(())
}

fn read_stderr(child: &mut std::process::Child) -> Result<String, std::io::Error> {
    let mut err = String::new();
    if let Some(stderr) = child.stderr.as_mut() {
        stderr.read_to_string(&mut err)?;
    }
    Ok(err)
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
