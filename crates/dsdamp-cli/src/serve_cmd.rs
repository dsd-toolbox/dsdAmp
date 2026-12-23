//! `dsdamp-cli serve`: one player behind the paired control transport and, when asked, the MPD
//! listener on the loopback interface. With `--headless` it is a daemon: it needs no terminal
//! and no standard input, writes to standard error only, and runs until SIGINT or SIGTERM.

use dsdamp_control::remote::{self, Pairing, RemoteServer};
use dsdamp_control::{Event, Session, mpd};
use std::io::{BufRead as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How soon a signal is noticed.
const TICK: Duration = Duration::from_millis(100);
/// How long a clean stop may take. A read from a network share that went away can hang.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// What to listen on, checked before an output is opened.
#[derive(Debug)]
pub(crate) struct Plan {
    bind: SocketAddr,
    pairing: Pairing,
    advertise: Option<String>,
    mpd: Option<Mpd>,
    headless: bool,
}

#[derive(Debug)]
struct Mpd {
    bind: SocketAddr,
    root: Option<PathBuf>,
}

impl Plan {
    /// Checks the addresses, the pairing code and the library directory.
    pub(crate) fn new(
        bind: &str,
        code: Option<&str>,
        advertise: Option<&str>,
        mpd: Option<&str>,
        root: Option<&Path>,
        headless: bool,
    ) -> Result<Plan, Box<dyn std::error::Error>> {
        let pairing = match code {
            Some(code) => Pairing::new(code).map_err(|_| "the pairing code is six digits")?,
            None => Pairing::generate()?,
        };
        let mpd = match mpd {
            Some(bind) => {
                let bind = address(bind)?;
                if !bind.ip().is_loopback() {
                    return Err(format!(
                        "--mpd {bind} is not a loopback address: the MPD protocol here has no pairing, so \
                         anyone who reaches it could control this player"
                    )
                    .into());
                }
                Some(Mpd { bind, root: root.map(mpd::canonical_root).transpose()? })
            }
            None => None,
        };
        Ok(Plan { bind: address(bind)?, pairing, advertise: advertise.map(str::to_owned), mpd, headless })
    }

    /// Listens until a signal or, with a terminal, `q` or the end of standard input.
    pub(crate) fn run(self, session: Session) -> Result<ExitCode, Box<dyn std::error::Error>> {
        let stop = Arc::new(AtomicBool::new(false));
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            // In this order: the first signal sets the flag, and a second one, sent because
            // stopping hangs, ends the process at once.
            signal_hook::flag::register_conditional_shutdown(signal, 1, Arc::clone(&stop))?;
            signal_hook::flag::register(signal, Arc::clone(&stop))?;
        }
        let events = session.subscribe();
        let output = session.state().renderer;
        let session = Arc::new(Mutex::new(session));
        let code = self.pairing.code().to_owned();
        let server = RemoteServer::spawn_shared(
            self.bind,
            Arc::clone(&session),
            self.pairing,
            self.advertise.as_deref(),
        )
        .map_err(|e| cannot_listen(self.bind, &e))?;
        let mpd = match self.mpd {
            Some(Mpd { bind, root }) => Some(
                mpd::MpdServer::spawn(bind, Arc::clone(&session), root)
                    .map_err(|e| cannot_listen(bind, &e))?,
            ),
            None => None,
        };

        let mut lines = vec![format!("listen {}", server.local_addr()), format!("pairing {code}")];
        if self.advertise.is_some() {
            lines.push(format!("advertise {}", remote::SERVICE));
        }
        if let Some(mpd) = &mpd {
            lines.push(format!("mpd {}", mpd.local_addr()));
        }
        lines.push(format!("output {}", output.escape_debug()));
        if self.headless {
            lines.iter().for_each(|line| log(line));
        } else {
            let mut out = std::io::stdout().lock();
            for line in &lines {
                writeln!(out, "{line}")?;
            }
            drop(out);
            log(&format!("pairing code {code}. Waiting until q or end of input."));
            stop_at_end_of_input(Arc::clone(&stop));
        }
        if !server.local_addr().ip().is_loopback() {
            log(
                "this address can be reached from the network. Clients must pair; the connection is not encrypted.",
            );
        }
        wait(&events, &stop);
        log("stopping");
        std::thread::spawn(|| {
            std::thread::sleep(STOP_WAIT);
            log("the player did not stop in time");
            std::process::exit(1);
        });
        drop(mpd);
        drop(server);
        drop(session);
        Ok(ExitCode::SUCCESS)
    }
}

/// Reports what goes wrong while playing until `stop` is set.
fn wait(events: &Receiver<Event>, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        match events.recv_timeout(TICK) {
            // A client chooses the path, so escape it: a file name can hold a line break.
            Ok(Event::TrackFailed { path, error }) => {
                log(&format!("skipped {path:?}: {}", error.escape_debug()));
            }
            Ok(Event::OutputLost { error }) => log(&format!("output lost: {}", error.escape_debug())),
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn stop_at_end_of_input(stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if line.map_or(true, |line| line.trim() == "q") {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
}

fn address(text: &str) -> Result<SocketAddr, Box<dyn std::error::Error>> {
    text.parse()
        .map_err(|_| format!("not an address: {text} (an IP address and a port, 127.0.0.1:57056)").into())
}

fn cannot_listen(addr: SocketAddr, error: &dyn std::fmt::Display) -> String {
    format!("cannot listen on {addr}: {error}")
}

/// One line on standard error. A closed standard error does not stop the music.
fn log(line: &str) {
    let _ = writeln!(std::io::stderr(), "dsdamp-cli: {line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(bind: &str, code: Option<&str>, mpd: Option<&str>) -> Result<Plan, String> {
        Plan::new(bind, code, None, mpd, None, true).map_err(|e| e.to_string())
    }

    #[test]
    fn the_mpd_listener_stays_on_the_loopback_interface() {
        for addr in ["127.0.0.1:0", "[::1]:0"] {
            assert!(plan("127.0.0.1:0", None, Some(addr)).is_ok(), "{addr}");
        }
        for addr in ["0.0.0.0:6600", "[::]:6600", "192.0.2.1:6600"] {
            let error = plan("127.0.0.1:0", None, Some(addr)).unwrap_err();
            assert!(error.contains("no pairing"), "{error}");
        }
    }

    #[test]
    fn a_bad_address_or_code_is_refused_before_anything_opens() {
        assert!(plan("localhost", None, None).unwrap_err().contains("not an address"));
        assert!(plan("127.0.0.1:0", Some("12345"), None).unwrap_err().contains("six digits"));
        assert!(plan("0.0.0.0:0", None, None).is_ok());
    }
}
