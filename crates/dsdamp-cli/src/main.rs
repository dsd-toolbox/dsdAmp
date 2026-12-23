//! The terminal front end of dsdamp: command-line subcommands for scripts and headless hosts,
//! and a full-screen TUI with keyboard and mouse control. A client of the control API,
//! equal to the GUI: it holds no playback logic, it sends commands and draws state.

mod keys;
mod mpd_cmd;
mod remote_cmd;
mod serve_cmd;
mod tui;
mod upsample;

use clap::{Parser, Subcommand, ValueEnum};
use dsdamp_control::settings::{self, Store};
use dsdamp_control::{Command, Event, OutputId, OutputKind, SacdArea, Session, State, Status, outputs, sacd};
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
    /// Play files in order. Type a key and Enter while playing:
    /// p or Space pause or resume, c pause, x play, s or v stop, n next, b or z previous, f forward 10 s, r back 10 s, R repeat, S shuffle, q quit, Enter show the position.
    Play {
        /// Where to play.
        #[arg(long, short, value_enum, default_value_t = Output::System)]
        output: Output,
        /// The device name for `--output sonos`, `--output cast`, `--output upnp`,
        /// `--output airplay` or `--output slimproto` (a SlimProto player name or MAC). Needed when
        /// there are several; `dsdamp-cli speakers` lists them.
        #[arg(long, short)]
        device: Option<String>,
        /// The Roon zone name, for `--output roon`.
        #[arg(long)]
        zone: Option<String>,
        /// Which area to read from SACD ISO images.
        #[arg(long, value_enum, default_value_t = Area::Stereo)]
        area: Area,
        /// DSF, DFF, WAV, FLAC or SACD ISO files, playlists or folders.
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// List the Sonos speakers, Cast devices, UPnP renderers, AirPlay receivers and Roon Cores
    /// on the local network.
    Speakers {
        /// Also listen on SlimProto port 3483 for 3 seconds to list connecting players.
        #[arg(long)]
        slimproto: bool,
    },
    /// Full-screen controls: transport, playlist, format and levels.
    /// Keys are the terminal rows of the keymap. The mouse clicks the transport,
    /// drags the progress bar and scrolls the playlist. The settings and the playlist are
    /// remembered for the next run, here and in the skinned window; files named here replace
    /// that playlist.
    Tui {
        /// Where to play.
        #[arg(long, short, value_enum, default_value_t = Output::System)]
        output: Output,
        /// The device name for `--output sonos`, `--output cast`, `--output upnp`,
        /// `--output airplay` or `--output slimproto`.
        #[arg(long, short)]
        device: Option<String>,
        /// The Roon zone name, for `--output roon`.
        #[arg(long)]
        zone: Option<String>,
        /// Which area to read from SACD ISO images: stereo at first. Remembered for the next run.
        #[arg(long, value_enum)]
        area: Option<Area>,
        /// DSF, DFF, WAV, FLAC or SACD ISO files, playlists or folders. Omit them to continue
        /// with the last queue.
        files: Vec<PathBuf>,
    },
    /// Show what files are and how they would play.
    Info {
        /// Which area to inspect in SACD ISO images.
        #[arg(long, value_enum, default_value_t = Area::Stereo)]
        area: Area,
        /// DSF, DFF, WAV, FLAC or SACD ISO files.
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Convert one file to DSD and drop the bytes. This stands in for a DAC.
    Convert {
        /// DSD rate: 128, 256, 512 or 1024.
        #[arg(long, default_value_t = 128)]
        rate: u32,
        /// Volume in dB. 0 leaves the library headroom. Negative values attenuate.
        #[arg(long, default_value_t = 0.0)]
        volume: f64,
        /// One DSF, DFF, WAV or FLAC file.
        file: PathBuf,
    },
    /// Listen for a remote front end. Prints the address and the pairing code.
    /// The default bind is the loopback interface. `--advertise` publishes mDNS.
    /// `--headless` runs it as a daemon: no terminal, until SIGINT or SIGTERM.
    Serve {
        /// Where this machine plays. The remote does not open a device of its own.
        #[arg(long, short, value_enum, default_value_t = Output::Null)]
        output: Output,
        /// The device name, for the outputs that take one.
        #[arg(long, short)]
        device: Option<String>,
        /// The Roon zone name, for `--output roon`.
        #[arg(long)]
        zone: Option<String>,
        /// Run without a terminal: ignore standard input, write to standard error only, and
        /// stop on SIGINT or SIGTERM.
        #[arg(long)]
        headless: bool,
        /// `host:port`. Port 0 picks a free port. Default `127.0.0.1:57056`.
        #[arg(long, default_value = "127.0.0.1:57056")]
        bind: String,
        /// Six-digit pairing code. Generated and printed when omitted. Other users of this
        /// machine can see it in the process list.
        #[arg(long)]
        code: Option<String>,
        /// mDNS instance name. Omit to stay undiscoverable.
        #[arg(long)]
        advertise: Option<String>,
        /// Also listen for the MPD text protocol on this loopback address, for example
        /// `127.0.0.1:6600`. It has no pairing, so no other address is accepted.
        #[arg(long)]
        mpd: Option<String>,
        /// The library directory of the MPD listener.
        #[arg(long, requires = "mpd")]
        root: Option<PathBuf>,
    },
    /// Drive a listener with the same keys as `play`.
    Remote {
        /// `host:port` of `serve`.
        #[arg(long)]
        addr: String,
        /// The pairing code printed by `serve`.
        #[arg(long)]
        code: Option<String>,
        /// A secret from an earlier pairing, instead of `--code`.
        #[arg(long)]
        token: Option<String>,
    },
    /// List listeners that advertise on the local network.
    Remotes,
    /// Listen for another app that speaks the MPD text protocol.
    /// The default bind is the loopback interface. `--root` is the only directory it can add.
    Mpd {
        /// Where this machine plays. The other app does not open a device of its own.
        #[arg(long, short, value_enum, default_value_t = Output::Null)]
        output: Output,
        /// The room or device name, for `--output sonos` or `--output cast`.
        #[arg(long, short)]
        device: Option<String>,
        /// `host:port`. Default `127.0.0.1:6600`.
        #[arg(long, default_value = "127.0.0.1:6600")]
        bind: String,
        /// The library directory. `add` and `lsinfo` cannot leave it.
        #[arg(long)]
        root: Option<PathBuf>,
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
    /// A Roon zone via the official audio-input extension API (`--zone` names the zone).
    Roon,
    /// A SlimProto (squeezelite-compatible) player connecting on port 3483 (`--device` names it).
    Slimproto,
    /// A UPnP AV MediaRenderer on the local network (`--device` names it).
    Upnp,
    /// An AirPlay 1 (RAOP) receiver on the local network (`--device` names it).
    Airplay,
    /// Play into nothing (for testing).
    Null,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum Area {
    /// Two-channel stereo area.
    #[default]
    Stereo,
    /// Multichannel area, when the disc has one.
    Multichannel,
}

impl Area {
    fn sacd_area(self) -> SacdArea {
        match self {
            Area::Stereo => SacdArea::Stereo,
            Area::Multichannel => SacdArea::Multichannel,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let r = match cli.command {
        Cmd::Play { output, device, zone, area, files } => {
            play(output, device.as_deref(), zone.as_deref(), area, files)
        }
        Cmd::Tui { output, device, zone, area, files } => {
            tui_session(output, device.as_deref(), zone.as_deref(), area, files)
        }
        Cmd::Speakers { slimproto } => speakers(slimproto),
        Cmd::Info { area, files } => info(area, &files),
        Cmd::Convert { rate, volume, file } => upsample::convert(rate, volume, &file),
        Cmd::Serve { output, device, zone, headless, bind, code, advertise, mpd, root } => {
            serve_cmd::Plan::new(
                &bind,
                code.as_deref(),
                advertise.as_deref(),
                mpd.as_deref(),
                root.as_deref(),
                headless,
            )
            .and_then(|plan| serve(output, device.as_deref(), zone.as_deref(), plan))
        }
        Cmd::Remote { addr, code, token } => remote_cmd::drive(&addr, code.as_deref(), token.as_deref()),
        Cmd::Remotes => remote_cmd::list_remotes(),
        Cmd::Mpd { output, device, bind, root } => mpd(output, device.as_deref(), &bind, root.as_deref()),
    };
    match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dsdamp-cli: {e}");
            ExitCode::FAILURE
        }
    }
}

fn info(area: Area, files: &[PathBuf]) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut code = ExitCode::SUCCESS;
    let mut out = std::io::stdout().lock();
    for f in files {
        if sacd::is_iso(f) {
            match sacd::list_tracks(f, area.sacd_area()) {
                Ok(tracks) => {
                    for tr in tracks {
                        let coding = if tr.dst { "DST" } else { "DSD64" };
                        let label = match &tr.artist {
                            Some(a) if !a.is_empty() => format!("{a} - {}", tr.title),
                            _ => tr.title,
                        };
                        writeln!(
                            out,
                            "{} [{:02}]: {label} (SACD ISO, {}, {coding}, {} ch, converted to PCM 88.2 kHz, {})",
                            f.display(),
                            tr.number,
                            tr.area.as_str(),
                            tr.channels,
                            clock(tr.duration)
                        )?;
                    }
                }
                Err(e) => {
                    eprintln!("{}: {e}", f.display());
                    code = ExitCode::FAILURE;
                }
            }
            continue;
        }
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

fn speakers(listen_slimproto: bool) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let cast = std::thread::spawn(outputs::cast_devices);
    let upnp = std::thread::spawn(outputs::upnp_renderers);
    let airplay = std::thread::spawn(outputs::airplay_devices);
    let roon = std::thread::spawn(outputs::roon_cores);
    let slim = if listen_slimproto {
        let addr = std::net::SocketAddr::from(([0, 0, 0, 0], 3483));
        Some(outputs::SlimprotoServer::bind_with_discovery(addr, addr, "dsdamp")?)
    } else {
        None
    };
    let sonos = outputs::sonos_speakers()?;
    let cast = cast.join().map_err(|_| "Cast discovery failed")??;
    let upnp = upnp.join().map_err(|_| "UPnP discovery failed")??;
    let airplay = airplay.join().map_err(|_| "AirPlay discovery failed")??;
    // Hide Roon silently when no Core answers.
    let roon = roon.join().ok().and_then(Result::ok).unwrap_or_default();
    let slim_players = match slim {
        Some(server) => {
            std::thread::sleep(Duration::from_secs(3));
            server.players()
        }
        None => Vec::new(),
    };
    if sonos.is_empty()
        && cast.is_empty()
        && upnp.is_empty()
        && airplay.is_empty()
        && slim_players.is_empty()
        && roon.is_empty()
    {
        eprintln!(
            "no Sonos speaker, Cast device, UPnP renderer, AirPlay receiver or SlimProto player answered (same network? multicast allowed?)"
        );
        return Ok(ExitCode::FAILURE);
    }
    let mut out = std::io::stdout().lock();
    for d in sonos {
        writeln!(out, "sonos\t{}\t{}\t{}", d.name, d.model, d.authority)?;
    }
    for d in cast {
        writeln!(out, "cast\t{}\t{}\t{}", d.name, d.model, d.addr)?;
    }
    for d in upnp {
        writeln!(out, "upnp\t{}\t{}\t{}", d.name, d.model, d.authority)?;
    }
    for d in airplay {
        writeln!(out, "airplay\t{}\t{}\t{}", d.name, d.model, d.addr)?;
    }
    for d in slim_players {
        writeln!(out, "slimproto\t{}\t{}\t{}", d.name, d.model, d.mac)?;
    }
    for c in roon {
        writeln!(out, "roon\t{}\t{}\t{}", c.name, c.version, c.authority)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn serve(
    output: Output,
    device: Option<&str>,
    zone: Option<&str>,
    plan: serve_cmd::Plan,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    plan.run(start(output, device, zone)?)
}

fn mpd(
    output: Output,
    device: Option<&str>,
    bind: &str,
    root: Option<&std::path::Path>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let session = start(output, device, None)?;
    mpd_cmd::serve(session, bind, root)
}

fn play(
    output: Output,
    device: Option<&str>,
    zone: Option<&str>,
    area: Area,
    files: Vec<PathBuf>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let session = start(output, device, zone)?;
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
    session.send(Command::SetSacdArea(area.sacd_area()))?;
    session.send(Command::Open(files))?;
    let mut failed = false;
    let mut stdin_closed = false;
    let mut output_lost = false;
    loop {
        while let Ok(e) = events.try_recv() {
            match e {
                Event::State(s) => show(&s),
                Event::TrackFailed { path, error } => {
                    failed = true;
                    eprintln!("skipped {}: {error}", path.display());
                }
                Event::OutputSwitchFailed { error, .. } => eprintln!("can't change the output: {error}"),
                Event::OutputLost { error } => {
                    output_lost = true;
                    eprintln!("{error}");
                }
                Event::QueueEnded => {
                    return Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS });
                }
                _ => {}
            }
        }
        match keys.recv_timeout(Duration::from_millis(50)) {
            Ok(Input::Line(line)) => {
                if on_key(&session, &line)? {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            Ok(Input::Closed) => stdin_closed = true,
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {}
        }
        // A script has no terminal to retry from. Leave instead of waiting for a
        // queue-ended event that will not come.
        if output_lost && stdin_closed {
            return Ok(ExitCode::FAILURE);
        }
    }
}

fn tui_session(
    output: Output,
    device: Option<&str>,
    zone: Option<&str>,
    area: Option<Area>,
    files: Vec<PathBuf>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut session = start(output, device, zone)?;
    // What goes wrong while the full-screen view is up is told after it.
    let (tx, failures) = mpsc::channel::<String>();
    if let Some(store) = Store::in_config_dir(settings::FILE) {
        let report = Box::new(move |problem: &str| {
            let _ = tx.send(problem.to_owned());
        });
        if let Some(problem) = session.restore(store, files.is_empty(), report)? {
            eprintln!("dsdamp-cli: {problem}");
        }
    }
    if let Some(area) = area {
        session.send(Command::SetSacdArea(area.sacd_area()))?;
    }
    if !files.is_empty() {
        session.send(Command::Open(files))?;
    }
    let code = tui::run(&session);
    // Saves the last changes.
    drop(session);
    for problem in failures.try_iter() {
        eprintln!("dsdamp-cli: {problem}");
    }
    code
}

/// Opens the output the flags name and starts a session on it.
fn start(output: Output, device: Option<&str>, zone: Option<&str>) -> dsdamp_control::Result<Session> {
    let (kind, wait) = match output {
        Output::System => (OutputKind::System, None),
        Output::Sonos => (OutputKind::Sonos, Some("looking for Sonos speakers...")),
        Output::Cast => (OutputKind::Cast, Some("looking for Cast devices...")),
        Output::Roon => (
            OutputKind::Roon,
            Some("looking for Roon Core (enable dsdamp in Roon Settings > Extensions if asked)..."),
        ),
        Output::Slimproto => (OutputKind::Slimproto, Some("waiting for SlimProto player on port 3483...")),
        Output::Upnp => (OutputKind::Upnp, Some("looking for UPnP renderers...")),
        Output::Airplay => (OutputKind::Airplay, Some("looking for AirPlay receivers...")),
        Output::Null => (OutputKind::Null, None),
    };
    if let Some(wait) = wait {
        eprintln!("{wait}");
    }
    let device = if kind == OutputKind::Roon { zone } else { device };
    Session::start_on(&OutputId::new(kind, device))
}

/// `true` when the line was quit.
fn on_key(session: &Session, line: &str) -> Result<bool, Box<dyn std::error::Error>> {
    match keys::interpret(line)? {
        keys::Step::Send(transport) => session.send(command(transport))?,
        keys::Step::SeekBySecs(secs) => seek_by(session, secs)?,
        keys::Step::ShowPosition => {
            let s = session.state();
            println!("  {} {}", status(s.status), clock(s.position));
        }
        keys::Step::Quit => return Ok(true),
        keys::Step::Unavailable(what) => eprintln!("{what} is not available yet"),
        keys::Step::Unknown => {
            let trimmed = line.trim();
            let shown = if trimmed.is_empty() { line } else { trimmed };
            eprintln!("unknown key {shown:?}: {}", keys::plain_list()?);
        }
    }
    Ok(false)
}

fn command(transport: keys::Transport) -> Command {
    match transport {
        keys::Transport::TogglePause => Command::TogglePause,
        keys::Transport::Pause => Command::Pause,
        keys::Transport::Play => Command::Play,
        keys::Transport::Stop => Command::Stop,
        keys::Transport::Next => Command::Next,
        keys::Transport::Previous => Command::Previous,
        keys::Transport::CycleRepeat => Command::CycleRepeat,
        keys::Transport::ToggleShuffle => Command::ToggleShuffle,
    }
}

fn seek_by(session: &Session, secs: i32) -> Result<(), Box<dyn std::error::Error>> {
    let pos = session.state().position;
    let pos = if secs >= 0 {
        pos.saturating_add(Duration::from_secs(secs.unsigned_abs().into()))
    } else {
        pos.saturating_sub(Duration::from_secs(secs.unsigned_abs().into()))
    };
    session.send(Command::Seek(pos))?;
    Ok(())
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
        (Some(t), Some(o)) => {
            let label = match &t.artist {
                Some(a) if !a.is_empty() => format!("{a} - {}", t.title),
                _ => t.title.clone(),
            };
            println!(
                "{} [{}/{}] {label} ({}, {})\n  {} -> {}: {}",
                status(s.status),
                s.index.map_or(0, |i| i + 1),
                s.queue.len(),
                t.describe(),
                clock(t.duration()),
                s.renderer,
                o.device,
                o.describe()
            );
        }
        _ => println!("{}", status(s.status)),
    }
}

/// `m:ss`.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}
