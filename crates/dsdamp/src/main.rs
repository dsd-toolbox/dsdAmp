//! The Winamp 2.x-style skinned GUI of dsdamp: the classic main, equalizer and playlist
//! windows drawn from a skin with `dsdamp-skin`, in a winit window. A client of the control
//! API, equal to the terminal front end: it holds no playback logic, it sends commands and
//! draws the core's state.

mod chrome;
mod output_menu;
mod picker;
mod popup;
mod popup_window;
mod ui;
mod window;

use clap::{Parser, ValueEnum};
use dsdamp_control::settings::{self, SavedPath, Store};
use dsdamp_control::{Command, OutputId, OutputKind, SacdArea, Session};
use dsdamp_skin::Skin;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(version, about = "Play DSD and PCM files in a classic skinned window")]
struct Cli {
    /// Where to play.
    #[arg(long, short, value_enum, default_value_t = Output::System)]
    output: Output,
    /// The name of the room, zone or device, for an output on the network. Needed when there
    /// are several.
    #[arg(long, short)]
    device: Option<String>,
    /// A classic skin (`.wsz`); the built-in skin fills in what it lacks. Remembered for the
    /// next run; `none` goes back to the built-in skin.
    #[arg(long)]
    skin: Option<PathBuf>,
    /// Size of the windows, 1 to 4: 1 is Winamp's original size, 2 (at first) its double size.
    /// Remembered for the next run.
    #[arg(long)]
    zoom: Option<f64>,
    /// Which area to read from SACD ISO images: stereo at first. Remembered for the next run.
    #[arg(long, value_enum)]
    area: Option<Area>,
    /// DSF, DFF, WAV, FLAC or SACD ISO files, playlists or folders to play. Files dropped on
    /// the window play too.
    files: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Area {
    /// Two-channel stereo area.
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
    /// A Roon zone (`--device` names it).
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

impl Output {
    fn kind(self) -> OutputKind {
        match self {
            Output::System => OutputKind::System,
            Output::Sonos => OutputKind::Sonos,
            Output::Cast => OutputKind::Cast,
            Output::Roon => OutputKind::Roon,
            Output::Slimproto => OutputKind::Slimproto,
            Output::Upnp => OutputKind::Upnp,
            Output::Airplay => OutputKind::Airplay,
            Output::Null => OutputKind::Null,
        }
    }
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

/// Unmodified Liberation Sans (SIL OFL 1.1; see `LICENSES/OFL-1.1-LiberationSans.txt`).
/// Embedded directly so playlist text always renders in every package (Flatpak, RPM,
/// deb, MSI, zip) regardless of which fonts are installed on the host.
const BUNDLED_REGULAR: &[u8] = include_bytes!("../assets/LiberationSans-Regular.ttf");
const BUNDLED_BOLD: &[u8] = include_bytes!("../assets/LiberationSans-Bold.ttf");

/// Installs the bundled default font (falling back to system fonts only if installation
/// failed). Returns whether a font is installed afterwards.
fn install_default_font() -> bool {
    dsdamp_skin::font::install(BUNDLED_REGULAR, BUNDLED_BOLD) || dsdamp_skin::font::install_system()
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let tell = |problem: &str| eprintln!("dsdamp: {problem}");
    let (mut chrome, window_problem) =
        chrome::Keeper::open(Store::in_config_dir(chrome::FILE), Box::new(tell));
    let asked = cli.skin.is_some();
    let mut wanted = chrome.get().clone();
    wanted.flags(cli.skin, cli.zoom);
    let mut problems = Vec::from_iter(window_problem);
    let skin = match load_skin(wanted.skin.as_ref().map(SavedPath::to_path).as_ref()) {
        // The saved skin may be on a drive that is away: it stays saved.
        Err(e) if !asked => {
            problems.push(format!("the saved skin can't be loaded: {e}"));
            Skin::default_skin()
        }
        skin => skin?,
    };
    chrome.change(|c| *c = wanted);
    if !install_default_font() {
        eprintln!("dsdamp: no font could be installed: playlist text is hidden");
    }
    let mut session = Session::start_on(&OutputId::new(cli.output.kind(), cli.device.as_deref()))?;
    // Subscribed before the first command, so no state change is missed.
    let events = session.subscribe();
    if let Some(store) = Store::in_config_dir(settings::FILE) {
        problems.extend(session.restore(store, cli.files.is_empty(), Box::new(tell))?);
    }
    if let Some(area) = cli.area {
        session.send(Command::SetSacdArea(area.sacd_area()))?;
    }
    if !cli.files.is_empty() {
        session.send(Command::Open(cli.files))?;
    }
    let mut ui = ui::Ui::new(skin, session.state());
    ui.set_layout(chrome.get().layout);
    for problem in problems {
        tell(&problem);
        ui.say(problem);
    }
    window::run(session, events, ui, chrome)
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

#[cfg(test)]
mod tests {
    use super::*;
    use dsdamp_control::{Event, State, Status};
    use dsdamp_skin::{Frame, font};

    #[test]
    fn bundled_font_renders_playlist_text_without_system_fonts() {
        // Installs strictly from the embedded bytes; never reads host font paths.
        let _ = font::install(BUNDLED_REGULAR, BUNDLED_BOLD);
        for text in ["01. Test Track", "Łódź Şişli Café"] {
            assert!(font::measure(text, 9.5, false) > 0, "regular measure failed for {text:?}");
            assert!(font::measure(text, 9.5, true) > 0, "bold measure failed for {text:?}");
        }

        // Render an empty playlist vs a populated one and verify text pixels appear.
        let mut empty_ui = ui::Ui::new(Skin::default_skin(), State::default());
        let mut filled_ui = ui::Ui::new(Skin::default_skin(), State::default());
        let mut state = State::default();
        state.queue = vec!["/music/01 - Bundled Font Test.flac".into()];
        state.index = Some(0);
        state.status = Status::Stopped;
        filled_ui.event(Event::State(state));
        // Keep focus identical on both frames.
        empty_ui.focus(true);
        filled_ui.focus(true);

        for scale in [1, 2] {
            let mut empty_frame = Frame::new(1, 1);
            empty_frame.set_scale(scale);
            empty_ui.render(&mut empty_frame);

            let mut filled_frame = Frame::new(1, 1);
            filled_frame.set_scale(scale);
            filled_ui.render(&mut filled_frame);

            assert_eq!(empty_frame.width, filled_frame.width);
            assert_eq!(empty_frame.height, filled_frame.height);
            let diff_pixels =
                empty_frame.pixels.iter().zip(&filled_frame.pixels).filter(|(a, b)| a != b).count();
            assert!(
                diff_pixels > 20 * scale as usize,
                "expected playlist text ink pixels at scale {scale}, got {diff_pixels}"
            );
        }
    }
}
