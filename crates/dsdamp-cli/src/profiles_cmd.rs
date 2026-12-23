//! `dsdamp-cli profiles`: the conversion profiles of `convert`.

use crate::upsample::Choices;
use clap::Subcommand;
use dsdamp_control::ConversionProfile;
use dsdamp_control::profiles::{self, Profiles};
use dsdamp_control::settings::Store;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Subcommand, Debug)]
pub enum Action {
    /// List the built-in and saved profiles. This is what no action does.
    List,
    /// Show one profile.
    Show {
        /// Its name.
        name: String,
    },
    /// Save a profile, in place of the saved one with its name. The options are those of
    /// `convert`.
    Save {
        /// Its name.
        name: String,
        #[command(flatten)]
        choices: Choices,
    },
    /// Remove a saved profile.
    Remove {
        /// Its name.
        name: String,
    },
}

pub fn run(action: Option<Action>) -> Result<ExitCode, Box<dyn std::error::Error>> {
    match action.unwrap_or(Action::List) {
        Action::List => {
            for p in load().list() {
                let kind = if profiles::is_builtin(&p.name) { "built-in" } else { "saved" };
                println!("{}\t{kind}\t{}", p.name, describe(&p));
            }
        }
        Action::Show { name } => {
            let Some(p) = load().get(&name) else { return Ok(missing(&name)) };
            println!("{}\n{}\n{}: {}", p.name, describe(&p), p.filter, p.filter.description());
        }
        Action::Save { name, choices } => {
            let mut profile = choices.resolve()?;
            profile.name = name;
            let Some(store) = Store::in_config_dir(profiles::FILE) else {
                return Err("the environment names no config folder to save in".into());
            };
            open(store).save(&profile)?;
            println!("saved {}: {}", profile.name, describe(&profile));
        }
        Action::Remove { name } => {
            if !load().remove(&name)? {
                return Ok(missing(&name));
            }
            println!("removed {name}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn missing(name: &str) -> ExitCode {
    eprintln!("no profile {name:?}: `dsdamp-cli profiles` lists them");
    ExitCode::FAILURE
}

/// The user's profiles. Without a config folder there are only the built-in ones.
pub fn load() -> Profiles {
    open(Store::in_config_dir(profiles::FILE).unwrap_or_else(|| Store::at(PathBuf::new())))
}

fn open(store: Store) -> Profiles {
    let all = Profiles::load(store);
    if let Some(problem) = all.problem() {
        eprintln!("dsdamp-cli: {problem}");
    }
    all
}

/// One line with every choice.
pub fn describe(p: &ConversionProfile) -> String {
    let mut line = format!("{}, {} filter, order {}, {} dB", p.rate, p.filter, p.order, p.gain_db);
    // Writing to a string can't fail.
    if let Some(limit) = p.input_limit {
        let _ = write!(line, ", input limit {limit}");
    }
    if p.dither {
        line.push_str(", dither");
    }
    if let Some(room) = &p.room {
        let _ = write!(line, ", room filter {}", room.display());
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsdamp_control::DsdRate;

    #[test]
    fn a_profile_is_described_in_one_line() {
        let mut p = ConversionProfile::new("x", DsdRate::Dsd128);
        assert_eq!(describe(&p), "DSD128, linear filter, order 6, -6 dB");
        p.input_limit = Some(0.4);
        p.dither = true;
        p.room = Some(PathBuf::from("room.wav"));
        assert!(describe(&p).ends_with("input limit 0.4, dither, room filter room.wav"));
    }
}
