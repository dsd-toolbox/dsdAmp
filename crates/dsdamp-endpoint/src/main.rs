//! `dsdamp-endpoint` listens for one dsdamp-net stream and writes it.

use dsdamp_endpoint::Error;
use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    match dsdamp_endpoint::execute(env::args().skip(1), None) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Error::Usage(text)) => {
            let _ = writeln!(io::stderr(), "{text}\n{}", dsdamp_endpoint::USAGE);
            ExitCode::from(2)
        }
        Err(err) => {
            let _ = writeln!(io::stderr(), "dsdamp-endpoint: {err}");
            ExitCode::FAILURE
        }
    }
}
