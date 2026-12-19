//! The Winamp 2.x-style skinned GUI of dsdamp. A client of the control API, equal to the terminal front end.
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
