//! The terminal front end of dsdamp: command-line subcommands for scripts and headless hosts,
//! and later a full-screen TUI with keyboard and mouse control. A client of the control API,
//! equal to the GUI: it holds no playback logic, it sends commands and prints state.

use clap::{Parser, Subcommand, ValueEnum};
use dsdamp_control::{Command, Event, Session, State, Status, outputs};
use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(version, about = "Play DSD and PCM files from the terminal")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Play files in order. Type a key and Enter while playing: p pause/resume, s stop,
    /// n next, b previous, f forward 10s, r back 10s, q quit; Enter alone shows the position.
    Play {
        /// Where to play.
        #[arg(long, short, value_enum, default_value_t = Output::System)]
        output: Output,
        /// The Sonos room or Cast device name, for `--output sonos` or `--output cast`
        /// (needed when there are several; `dsdamp-cli speakers` lists them).
        #[arg(long, short)]
        device: Option<String>,
        /// DSF, DFF, WAV or FLAC files.
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// List the Sonos speakers and Cast devices on the local network.
    Speakers,
    /// Show what files are and how they would play.
    Info {
        /// DSF, DFF, WAV or FLAC files.
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Output {
    /// The system's default output: speakers, headphones, Bluetooth.
    System,
    /// A Sonos speaker on the local network (`--device` names the room).
    Sonos,
    /// A Chromecast or other Cast device on the local network (`--device` names it).
    Cast,
    /// Play into nothing (for testing).
    Null,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let r = match cli.command {
        Cmd::Play { output, device, files } => play(output, device.as_deref(), files),
        Cmd::Speakers => speakers(),
        Cmd::Info { files } => info(&files),
    };
    match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dsdamp-cli: {e}");
            ExitCode::FAILURE
        }
    }
}

fn info(files: &[PathBuf]) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut code = ExitCode::SUCCESS;
    let mut out = std::io::stdout().lock();
    for f in files {
        match dsdamp_control::probe(f) {
            Ok(t) => writeln!(out, "{}: {}, {}", f.display(), t.describe(), clock(t.duration()))?,
            Err(e) => {
                eprintln!("{}: {e}", f.display());
                code = ExitCode::FAILURE;
            }
        }
    }
    Ok(code)
}

/// Lines typed on standard input, read on their own thread.
enum Input {
    Line(String),
    Closed,
}

fn speakers() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let cast = std::thread::spawn(outputs::cast_devices);
    let sonos = outputs::sonos_speakers()?;
    let cast = cast.join().map_err(|_| "Cast discovery failed")??;
    if sonos.is_empty() && cast.is_empty() {
        eprintln!("no Sonos speaker or Cast device answered (same network? multicast allowed?)");
        return Ok(ExitCode::FAILURE);
    }
    let mut out = std::io::stdout().lock();
    for d in sonos {
        writeln!(out, "sonos\t{}\t{}\t{}", d.name, d.model, d.authority)?;
    }
    for d in cast {
        writeln!(out, "cast\t{}\t{}\t{}", d.name, d.model, d.addr)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn play(
    output: Output,
    device: Option<&str>,
    files: Vec<PathBuf>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let renderer = match output {
        Output::System => outputs::system(),
        Output::Sonos => {
            eprintln!("looking for Sonos speakers...");
            outputs::sonos(device)?
        }
        Output::Cast => {
            eprintln!("looking for Cast devices...");
            outputs::cast(device)?
        }
        Output::Null => outputs::null(),
    };
    let session = Session::start(renderer)?;
    let events = session.subscribe();
    let (tx, keys) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(Input::Line(line)).is_err() {
                return;
            }
        }
        // Standard input closed (not a terminal): keep playing to the end.
        let _ = tx.send(Input::Closed);
    });
    session.send(Command::Open(files))?;
    let mut failed = false;
    loop {
        while let Ok(e) = events.try_recv() {
            match e {
                Event::State(s) => show(&s),
                Event::TrackFailed { path, error } => {
                    failed = true;
                    eprintln!("skipped {}: {error}", path.display());
                }
                Event::QueueEnded => {
                    return Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS });
                }
                _ => {}
            }
        }
        match keys.recv_timeout(Duration::from_millis(50)) {
            Ok(Input::Line(l)) => match l.trim() {
                "p" | " " => session.send(Command::TogglePause)?,
                "s" => session.send(Command::Stop)?,
                "n" => session.send(Command::Next)?,
                "b" => session.send(Command::Previous)?,
                "f" => {
                    let pos = session.state().position.saturating_add(Duration::from_secs(10));
                    session.send(Command::Seek(pos))?;
                }
                "r" => {
                    let pos = session.state().position.saturating_sub(Duration::from_secs(10));
                    session.send(Command::Seek(pos))?;
                }
                "q" => return Ok(ExitCode::SUCCESS),
                "" => {
                    let s = session.state();
                    println!("  {} {}", status(s.status), clock(s.position));
                }
                other => eprintln!("unknown key {other:?}: p, s, n, b, f, r, q"),
            },
            Ok(Input::Closed) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
}

fn status(s: Status) -> &'static str {
    match s {
        Status::Playing => "playing",
        Status::Paused => "paused",
        _ => "stopped",
    }
}

fn show(s: &State) {
    match (&s.track, &s.output) {
        (Some(t), Some(o)) => println!(
            "{} [{}/{}] {} ({}, {})\n  {} -> {}: {}",
            status(s.status),
            s.index.map_or(0, |i| i + 1),
            s.queue.len(),
            t.title,
            t.describe(),
            clock(t.duration()),
            s.renderer,
            o.device,
            o.describe()
        ),
        _ => println!("{}", status(s.status)),
    }
}

/// `m:ss`.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}
