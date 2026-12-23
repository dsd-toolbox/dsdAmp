//! Command dsd-measure runs as a class A device, and the sample comparison beside that gate.
//!
//! ```text
//! dsdamp-quality fft|sinc|gapless|seek|decode INPUT.dsf OUTPUT.wav
//! dsdamp-quality maxdiff MAX FRAME_SLACK A.wav B.wav
//! ```
//!
//! `decode` writes the source's own PCM without the resampler. `maxdiff` exits 0 when the absolute sample difference is at most `MAX` and the frame counts
//! differ by at most `FRAME_SLACK`. It prints the figures either way.

use dsdamp_quality::{Route, decode_file, max_abs_diff, process_file};
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run(env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(usage @ Fail::Usage(_)) => {
            let _ = writeln!(io::stderr(), "{usage}");
            ExitCode::from(2)
        }
        Err(Fail::Run(e)) => {
            let _ = writeln!(io::stderr(), "dsdamp-quality: {e}");
            ExitCode::FAILURE
        }
    }
}

enum Fail {
    Usage(String),
    Run(dsdamp_quality::Error),
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Usage(text) => write!(
                f,
                "{text}\nusage: dsdamp-quality fft|sinc|gapless|seek|decode INPUT OUTPUT\n       dsdamp-quality maxdiff MAX FRAME_SLACK A.wav B.wav\n       dsdamp-quality --version"
            ),
            Fail::Run(e) => write!(f, "{e}"),
        }
    }
}

fn run(mut args: impl Iterator<Item = String>) -> Result<(), Fail> {
    let cmd = args.next().ok_or_else(|| Fail::Usage("missing command".to_owned()))?;
    if cmd == "--version" || cmd == "-V" {
        let _ = writeln!(io::stdout(), "dsdamp-quality {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if cmd == "maxdiff" {
        return maxdiff(&mut args);
    }
    let route = match cmd.as_str() {
        "decode" => None,
        _ => Some(Route::parse(&cmd).ok_or_else(|| Fail::Usage(format!("unknown command {cmd}")))?),
    };
    let input = args.next().ok_or_else(|| Fail::Usage("missing input file".to_owned()))?;
    let output = args.next().ok_or_else(|| Fail::Usage("missing output file".to_owned()))?;
    if args.next().is_some() {
        return Err(Fail::Usage("unexpected extra argument".to_owned()));
    }
    let (input, output) = (PathBuf::from(input), PathBuf::from(output));
    match route {
        Some(route) => process_file(route, &input, &output),
        None => decode_file(&input, &output),
    }
    .map_err(Fail::Run)
}

fn maxdiff(args: &mut impl Iterator<Item = String>) -> Result<(), Fail> {
    let max: f32 = args
        .next()
        .ok_or_else(|| Fail::Usage("missing MAX".to_owned()))?
        .parse()
        .map_err(|_| Fail::Usage("MAX is not a number".to_owned()))?;
    if !max.is_finite() || max < 0.0 {
        return Err(Fail::Usage("MAX must be a finite number that is not negative".to_owned()));
    }
    let slack: i64 = args
        .next()
        .ok_or_else(|| Fail::Usage("missing FRAME_SLACK".to_owned()))?
        .parse()
        .map_err(|_| Fail::Usage("FRAME_SLACK is not an integer".to_owned()))?;
    if slack < 0 {
        return Err(Fail::Usage("FRAME_SLACK must not be negative".to_owned()));
    }
    let a = args.next().ok_or_else(|| Fail::Usage("missing A.wav".to_owned()))?;
    let b = args.next().ok_or_else(|| Fail::Usage("missing B.wav".to_owned()))?;
    if args.next().is_some() {
        return Err(Fail::Usage("unexpected extra argument".to_owned()));
    }
    let (diff, frames_a, frames_b) =
        max_abs_diff(PathBuf::from(&a).as_path(), PathBuf::from(&b).as_path()).map_err(Fail::Run)?;
    let delta = (frames_a as i64 - frames_b as i64).abs();
    let _ = writeln!(io::stdout(), "max_abs_diff {diff:.8} frames {frames_a} {frames_b} slack {delta}");
    if !diff.is_finite() || diff > max || delta > slack {
        return Err(Fail::Run(dsdamp_quality::Error::Message(format!(
            "sample difference {diff:.8} (limit {max}) or frame slack {delta} (limit {slack})"
        ))));
    }
    Ok(())
}
