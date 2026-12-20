//! `dsdamp-cli mpd`: listen for the MPD text protocol.

use dsdamp_control::{Session, mpd};
use std::io::{BufRead as _, Write as _};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

/// Listen until the user types `q` or standard input closes.
pub fn serve(
    session: Session,
    bind: &str,
    root: Option<&Path>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let addr: SocketAddr = bind.parse().map_err(|_| format!("bad address {bind}"))?;
    let root = match root {
        Some(path) => Some(mpd::canonical_root(path)?),
        None => None,
    };
    let server = mpd::MpdServer::spawn(addr, Arc::new(Mutex::new(session)), root.clone())?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "listen {}", server.local_addr())?;
    if let Some(root) = &root {
        writeln!(out, "library {}", root.display())?;
    }
    drop(out);
    for line in std::io::stdin().lock().lines() {
        if line?.trim() == "q" {
            break;
        }
    }
    drop(server);
    Ok(ExitCode::SUCCESS)
}
