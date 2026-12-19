//! The terminal front end of dsdamp: command-line subcommands for scripts and headless hosts, and a full-screen TUI with keyboard and mouse control. A client of the control API, equal to the GUI.
//!
//! A placeholder until the engine exists (milestone M2 for the command line, M6 for the GUI):
//! it prints its name and version.

use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut out = std::io::stdout().lock();
    match writeln!(out, "{} {}: nothing to play yet", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
