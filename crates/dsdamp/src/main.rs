//! The Winamp 2.x-style skinned GUI of dsdamp: the classic main, equalizer and playlist
//! windows drawn from a skin with `dsdamp-skin`, in a winit window. A client of the control
//! API, equal to the terminal front end: it holds no playback logic, it sends commands and
//! draws the core's state.

mod ui;
mod window;

use clap::{Parser, ValueEnum};
use dsdamp_control::{Command, SacdArea, Session, outputs};
use dsdamp_skin::Skin;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(version, about = "Play DSD and PCM files in a classic skinned window")]
struct Cli {
    /// Where to play.
    #[arg(long, short, value_enum, default_value_t = Output::System)]
    output: Output,
    /// The Sonos room or Cast device name, for `--output sonos` or `--output cast`.
    #[arg(long, short)]
    device: Option<String>,
    /// A classic skin (`.wsz`); the built-in skin fills in what it lacks.
    #[arg(long)]
    skin: Option<PathBuf>,
    /// Size of the windows: 1 is Winamp's original size, 2 its double size.
    #[arg(long, default_value_t = 2.0)]
    zoom: f64,
    /// Which area to read from SACD ISO images.
    #[arg(long, value_enum, default_value_t = Area::Stereo)]
    area: Area,
    /// DSF, DFF, WAV, FLAC or SACD ISO files to play. Files dropped on the window play too.
    files: Vec<PathBuf>,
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

/// The largest skin file read (the skin loader has its own, larger limits too).
const MAX_SKIN_FILE: u64 = 16 << 20;

fn load_skin(path: Option<&PathBuf>) -> Result<Skin, Box<dyn std::error::Error>> {
    let base = Skin::default_skin();
    let Some(path) = path else { return Ok(base) };
    if std::fs::metadata(path)?.len() > MAX_SKIN_FILE {
        return Err(format!("{}: larger than a skin can be", path.display()).into());
    }
    let mut skin = Skin::from_wsz(&std::fs::read(path)?, &base)?;
    skin.name = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    for p in &skin.problems {
        eprintln!("dsdamp: skin {}: {p}", path.display());
    }
    Ok(skin)
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let skin = load_skin(cli.skin.as_ref())?;
    if !dsdamp_skin::font::install_system() {
        eprintln!(
            "dsdamp: no system font found (Liberation Sans, Arial or DejaVu Sans): playlist text is hidden"
        );
    }
    let renderer = match cli.output {
        Output::System => outputs::system(),
        Output::Sonos => outputs::sonos(cli.device.as_deref())?,
        Output::Cast => outputs::cast(cli.device.as_deref())?,
        Output::Null => outputs::null(),
    };
    let session = Session::start(renderer)?;
    // Subscribed before the first command, so no state change is missed.
    let events = session.subscribe();
    session.send(Command::SetSacdArea(cli.area.sacd_area()))?;
    if !cli.files.is_empty() {
        session.send(Command::Open(cli.files))?;
    }
    let ui = ui::Ui::new(skin, session.state());
    window::run(session, events, ui, cli.zoom.clamp(1.0, 4.0))
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dsdamp: {e}");
            ExitCode::FAILURE
        }
    }
}
