//! `dsdamp-cli convert`: live DSD conversion that drops the bytes.

use crate::profiles_cmd;
use clap::Args;
use dsdamp_control::{ConversionFilter, ConversionProfile, DsdRate, convert_with, profiles};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The choices of a conversion: a profile, and what differs from it.
#[derive(Args, Debug)]
pub struct Choices {
    /// Start from this profile; `dsdamp-cli profiles` lists them. The other options override it.
    #[arg(long)]
    profile: Option<String>,
    /// DSD rate: 128, 256, 512 or 1024. 128 without a profile.
    #[arg(long)]
    rate: Option<u32>,
    /// The filter of the audio band: linear, minimum, apodizing or long.
    #[arg(long)]
    filter: Option<String>,
    /// Modulator order: 5 to 8, or 5 to 7 for DSD128. Another rate goes back to its default.
    #[arg(long)]
    order: Option<usize>,
    /// Gain before the modulator in dB, -60 to 0.
    #[arg(long, allow_hyphen_values = true)]
    gain: Option<f64>,
    /// Limit of the modulator's input, as a fraction of full modulation.
    #[arg(long)]
    limit: Option<f64>,
    /// Add dither. `--dither=false` turns a profile's off.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    dither: Option<bool>,
    /// A room-correction filter: an impulse response in a WAV or FLAC file.
    #[arg(long)]
    room: Option<PathBuf>,
}

impl Choices {
    /// The profile these choices make, checked.
    pub fn resolve(&self) -> Result<ConversionProfile, Box<dyn std::error::Error>> {
        let mut profile = match &self.profile {
            Some(name) => profiles_cmd::load()
                .get(name)
                .ok_or_else(|| format!("no profile {name:?}: `dsdamp-cli profiles` lists them"))?,
            None => ConversionProfile::new("", DsdRate::Dsd128),
        };
        if let Some(rate) = self.rate {
            profile.rate = DsdRate::from_multiplier(rate)
                .ok_or_else(|| format!("rate {rate} is not 128, 256, 512 or 1024"))?;
            if !profiles::accepted_orders(profile.rate).contains(&profile.order) {
                profile.order = profiles::default_order(profile.rate);
            }
        }
        if let Some(name) = &self.filter {
            profile.filter = ConversionFilter::from_name(name)
                .ok_or_else(|| format!("filter {name} is not linear, minimum, apodizing or long"))?;
        }
        profile.order = self.order.unwrap_or(profile.order);
        profile.gain_db = self.gain.unwrap_or(profile.gain_db);
        profile.input_limit = self.limit.or(profile.input_limit);
        profile.dither = self.dither.unwrap_or(profile.dither);
        if self.room.is_some() {
            profile.room.clone_from(&self.room);
        }
        profile.validate()?;
        Ok(profile)
    }
}

pub fn convert(
    choices: &Choices,
    volume_db: f64,
    file: &Path,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let profile = choices.resolve()?;
    let stats = convert_with(file, &profile, volume_db)?;
    println!(
        "{}  {} Hz  {} ch  {} bytes  {} late chunks",
        stats.rate, stats.out_rate_hz, stats.channels, stats.bytes, stats.underruns
    );
    println!("{}", profiles_cmd::describe(&profile));
    println!(
        "limited samples: {}  modulator state clips: {}  modulator resets: {}",
        stats.limited, stats.clipped, stats.resets
    );
    if let Some(room) = stats.room {
        println!("room filter: {:+.1} dB at its loudest frequency", room.peak_gain_db);
        if room.suggested_gain_db < profile.gain_db {
            // Down to a tenth, never up.
            let gain = (room.suggested_gain_db * 10.0).floor() / 10.0;
            println!("--gain {gain} gives it the headroom it uses");
        }
    }
    println!("The null consumer counted these bytes and dropped them. It stands in for a DAC.");
    println!("A real DAC still has to add bit order, channel mapping and the USB path.");
    println!("dsd-upsample 0.2.0 still allocates on each push. This is not a real-time DSD1024 claim.");
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Line {
        #[command(flatten)]
        choices: Choices,
    }

    fn resolve(args: &[&str]) -> Result<ConversionProfile, String> {
        let line = Line::try_parse_from([&["convert"], args].concat()).map_err(|e| e.to_string())?;
        line.choices.resolve().map_err(|e| e.to_string())
    }

    #[test]
    fn no_options_are_the_defaults() {
        assert_eq!(resolve(&[]).unwrap(), ConversionProfile::new("", DsdRate::Dsd128));
    }

    #[test]
    fn options_override_and_are_checked() {
        let p = resolve(&["--rate", "256", "--filter", "Long", "--order", "8", "--gain", "-9", "--dither"]);
        let p = p.unwrap();
        assert_eq!((p.rate, p.filter, p.order), (DsdRate::Dsd256, ConversionFilter::Long, 8));
        assert_eq!((p.gain_db, p.dither), (-9.0, true));
        assert!(!resolve(&["--dither=false"]).unwrap().dither);
        assert!(resolve(&["--order", "8"]).unwrap_err().contains("DSD128 output accepts 5, 6, 7"));
        assert!(resolve(&["--rate", "64"]).unwrap_err().contains("rate 64"));
        assert!(resolve(&["--filter", "sharp"]).unwrap_err().contains("sharp"));
        assert!(resolve(&["--limit", "2"]).unwrap_err().contains("input limit"));
    }
}
