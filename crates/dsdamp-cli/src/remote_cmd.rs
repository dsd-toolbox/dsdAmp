//! `dsdamp-cli serve` and `dsdamp-cli remote`: the terminal front end over the control transport.
//!
//! The full-screen terminal UI is not this. These subcommands send the same keys as `play`.

use crate::keys::{self, Step, Transport};
use dsdamp_control::remote::{self, RemoteClient};
use dsdamp_control::{Command, Session};
use std::io::{BufRead as _, Write as _};
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

const IO_WAIT: Duration = Duration::from_secs(5);

/// Listens, prints the address and the pairing code, and runs until standard input closes or `q`.
pub(crate) fn serve(
    session: Session,
    bind: &str,
    code: Option<&str>,
    advertise: Option<&str>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let addr: SocketAddr = bind.parse().map_err(|_| format!("not an address: {bind}"))?;
    let pairing = match code {
        Some(code) => remote::Pairing::new(code)?,
        None => remote::Pairing::generate()?,
    };
    let shown = pairing.code().to_owned();
    let server = remote::RemoteServer::spawn(addr, session, pairing, advertise)?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "listen {}", server.local_addr())?;
    writeln!(out, "pairing {shown}")?;
    if advertise.is_some() {
        writeln!(out, "advertise {}", remote::SERVICE)?;
    }
    drop(out);
    eprintln!("pairing code {shown}. Waiting until q or end of input.");
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim() == "q" {
            break;
        }
    }
    drop(server);
    Ok(ExitCode::SUCCESS)
}

/// Pairs with `addr` and sends the same keys as `play`.
pub(crate) fn drive(
    addr: &str,
    code: Option<&str>,
    token: Option<&str>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let addr: SocketAddr = addr.parse().map_err(|_| format!("not an address: {addr}"))?;
    let mut client = match (code, token) {
        (_, Some(token)) => RemoteClient::connect_token(addr, token, IO_WAIT)?,
        (Some(code), None) => RemoteClient::connect_pair(addr, code, IO_WAIT)?,
        (None, None) => return Err("pass --code or --token".into()),
    };
    let (tx, keys) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut position = Duration::ZERO;
    loop {
        match keys.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if on_line(&mut client, &line, &mut position)? {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(ExitCode::SUCCESS),
        }
    }
}

/// Prints listeners found by mDNS. An empty result is not a failure of the player.
pub(crate) fn list_remotes() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let found = remote::browse(Duration::from_secs(2))?;
    if found.is_empty() {
        eprintln!("no listener answered (same network? multicast allowed? was --advertise set?)");
        return Ok(ExitCode::FAILURE);
    }
    let mut out = std::io::stdout().lock();
    for remote in found {
        writeln!(out, "{}\t{}", remote.name, remote.addr)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `true` when the line was quit.
fn on_line(
    client: &mut RemoteClient,
    line: &str,
    position: &mut Duration,
) -> Result<bool, Box<dyn std::error::Error>> {
    match keys::interpret(line)? {
        Step::Send(transport) => apply(client, command(transport), position)?,
        Step::SeekBySecs(secs) => {
            let pos = if secs >= 0 {
                position.saturating_add(Duration::from_secs(secs.unsigned_abs().into()))
            } else {
                position.saturating_sub(Duration::from_secs(secs.unsigned_abs().into()))
            };
            apply(client, Command::Seek(pos), position)?;
        }
        Step::ShowPosition => println!("  {} ms", position.as_millis()),
        Step::Quit => return Ok(true),
        Step::Unavailable(what) => eprintln!("{what} is not available yet"),
        Step::Unknown => {
            let trimmed = line.trim();
            let shown = if trimmed.is_empty() { line } else { trimmed };
            eprintln!("unknown key {shown:?}: {}", keys::plain_list()?);
        }
    }
    Ok(false)
}

fn apply(
    client: &mut RemoteClient,
    cmd: Command,
    position: &mut Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let state = client.command(cmd)?;
    *position = Duration::from_millis(state.position_ms);
    match &state.title {
        Some(title) => println!("{} {title}", state.status),
        None => println!("{}", state.status),
    }
    Ok(())
}

fn command(transport: Transport) -> Command {
    match transport {
        Transport::TogglePause => Command::TogglePause,
        Transport::Pause => Command::Pause,
        Transport::Play => Command::Play,
        Transport::Stop => Command::Stop,
        Transport::Next => Command::Next,
        Transport::Previous => Command::Previous,
        Transport::CycleRepeat => Command::CycleRepeat,
        Transport::ToggleShuffle => Command::ToggleShuffle,
    }
}
