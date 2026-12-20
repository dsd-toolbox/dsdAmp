//! Command line for the network endpoint.
//!
//! `listen` writes an ALSA device or a capture file. `send` and `check` are the player side
//! of a loopback or a lab soak. The wire protocol is `docs/net-protocol.md`.
//! Tests in this crate play the simulated DAC matrix (`docs/dac-matrix.md`): an in-memory
//! capture and, on Linux when `DSDAMP_ALOOP=1`, an ALSA loopback. That stand-in is not a real DAC.

mod parse;
#[cfg(test)]
mod simdac;

#[cfg(target_os = "linux")]
mod alsa_out;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::SyncSender;

use dsdamp_net::{
    CaptureOpen, Pace, Packing, QUIET, ServeCfg, StreamFormat, check_pattern, play_pattern, serve_one,
};

pub use parse::USAGE;

/// Failures of the program. Usage is a separate exit from a failed run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The arguments are not a command this program accepts.
    #[error("{0}")]
    Usage(String),
    /// The protocol, the file or the device failed.
    #[error(transparent)]
    Net(#[from] dsdamp_net::Error),
    /// The command could not be carried out.
    #[error("{0}")]
    Message(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    Immediate,
    Sleep,
}

#[derive(Debug)]
struct ListenCfg {
    listen: SocketAddr,
    capture: Option<PathBuf>,
    alsa: Option<String>,
    clock: Clock,
    once: bool,
}

#[derive(Debug)]
struct StreamCfg {
    rate: u32,
    channels: u8,
    packing: Packing,
    seconds: u64,
    seed: u64,
}

/// Run one invocation. `ready` receives the bound address before `listen` accepts.
pub fn execute<I>(args: I, ready: Option<&SyncSender<SocketAddr>>) -> Result<(), Error>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let cmd = args.next().ok_or_else(|| Error::Usage("missing command".to_owned()))?;
    match cmd.as_str() {
        "--version" | "-V" => {
            println!("dsdamp-endpoint {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "listen" => listen(parse::listen(args)?, ready),
        "send" => send(parse::send(args)?),
        "check" => check(parse::check(args)?),
        other => Err(Error::Usage(format!("unknown command {other}"))),
    }
}

fn listen(cfg: ListenCfg, ready: Option<&SyncSender<SocketAddr>>) -> Result<(), Error> {
    let listener = std::net::TcpListener::bind(cfg.listen).map_err(io_err)?;
    let bound = listener.local_addr().map_err(io_err)?;
    if let Some(tx) = ready {
        tx.send(bound).map_err(|_| Error::Message("listener ready channel closed".to_owned()))?;
    }
    println!("listening {bound}");
    loop {
        let (stream, _) = listener.accept().map_err(io_err)?;
        let report = serve_connection(&cfg, stream)?;
        println!(
            "finished bytes={} buffer_underruns={} clock_underruns={}",
            report.bytes, report.buffer_underruns, report.clock_underruns
        );
        if cfg.once {
            return Ok(());
        }
    }
}

fn serve_connection(cfg: &ListenCfg, stream: std::net::TcpStream) -> Result<dsdamp_net::Report, Error> {
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(path) = &cfg.capture {
        let pace = match cfg.clock {
            Clock::Immediate => Pace::Immediate,
            Clock::Sleep => Pace::Sleep,
        };
        let mut open = CaptureOpen { path: path.clone() };
        return Ok(serve_one(stream, &mut open, ServeCfg { pace, quiet: QUIET, cancel })?);
    }
    let Some(device) = cfg.alsa.clone() else {
        return Err(Error::Usage("listen needs --capture or --alsa".to_owned()));
    };
    open_alsa(device, stream, cancel)
}

fn open_alsa(
    device: String,
    stream: std::net::TcpStream,
    cancel: Arc<AtomicBool>,
) -> Result<dsdamp_net::Report, Error> {
    #[cfg(target_os = "linux")]
    {
        let mut open = alsa_out::AlsaOpen { device };
        // `device_clock` is set, so this pace is not the clock.
        let pace = Pace::Immediate;
        Ok(serve_one(stream, &mut open, ServeCfg { pace, quiet: QUIET, cancel })?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (device, stream, cancel);
        Err(Error::Message("ALSA is only available on Linux".to_owned()))
    }
}

fn send(cfg: parse::SendCfg) -> Result<(), Error> {
    let format = stream_format(&cfg.stream)?;
    let bytes = audio_bytes(&format, cfg.stream.seconds)?;
    let cancel = AtomicBool::new(false);
    let report = play_pattern(cfg.connect, format, bytes, cfg.stream.seed, &cancel, QUIET)?;
    println!(
        "finished bytes={} buffer_underruns={} clock_underruns={}",
        report.bytes, report.buffer_underruns, report.clock_underruns
    );
    Ok(())
}

fn check(cfg: parse::CheckCfg) -> Result<(), Error> {
    let format = stream_format(&cfg.stream)?;
    let bytes = audio_bytes(&format, cfg.stream.seconds)?;
    check_pattern(&cfg.capture, cfg.stream.seed, bytes)?;
    println!("capture matches {bytes} bytes");
    Ok(())
}

fn io_err(err: std::io::Error) -> Error {
    Error::Net(err.into())
}

fn stream_format(cfg: &StreamCfg) -> Result<StreamFormat, Error> {
    StreamFormat::try_new(cfg.rate, cfg.channels, cfg.packing).map_err(Error::Net)
}

fn audio_bytes(format: &StreamFormat, seconds: u64) -> Result<u64, Error> {
    format
        .byte_rate()
        .checked_mul(seconds)
        .ok_or_else(|| Error::Message("stream length overflows".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn version_and_missing_output() {
        execute(words("--version"), None).unwrap();
        let err = execute(words("listen"), None).unwrap_err();
        assert!(matches!(err, Error::Usage(_)));
    }

    #[test]
    fn capture_roundtrip_matches_the_source() {
        let mut path = std::env::temp_dir();
        path.push(format!("dsdamp-endpoint-{}-roundtrip", std::process::id()));
        let (tx, rx) = mpsc::sync_channel(1);
        let file = path.clone();
        let server = thread::spawn(move || {
            let line =
                format!("listen --listen 127.0.0.1:0 --capture {} --clock immediate --once", file.display());
            execute(words(&line), Some(&tx))
        });
        let addr = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let send_line = format!(
            "send --connect {addr} --rate 2822400 --channels 2 --packing DSD_U8 --seconds 1 --seed 1"
        );
        execute(words(&send_line), None).unwrap();
        server.join().unwrap().unwrap();
        let check_line = format!(
            "check --capture {} --rate 2822400 --channels 2 --packing DSD_U8 --seconds 1 --seed 1",
            path.display()
        );
        execute(words(&check_line), None).unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
