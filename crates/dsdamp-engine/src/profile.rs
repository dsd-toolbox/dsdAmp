//! Conversion profiles: the choices dsd-upsample offers for a conversion to DSD, by name.
//!
//! A front end draws its choices from [`ConversionFilter::ALL`], [`DsdRate::ALL`],
//! [`accepted_orders`] and the range constants, and checks the result with
//! [`ConversionProfile::validate`]. It needs no rules of its own.
//!
//! dsd-upsample 0.2.0 has one noise-shaping band (0 to 20 kHz), so a profile has no field for
//! it. Playback does not convert to DSD yet: a profile applies to
//! [`crate::upsample::convert_file_with`].

use crate::error::{Error, Result};
use crate::upsample::DsdRate;
use dsd_upsample::{Band, DEFAULT_GAIN_DB, DEFAULT_INPUT_LIMIT, FilterPreset, Options, Output};
use std::fmt;
use std::path::PathBuf;

/// Lowest [`ConversionProfile::gain_db`].
pub const GAIN_MIN_DB: f64 = -60.0;
/// Highest [`ConversionProfile::gain_db`]. PCM full scale is then 0 dB SACD (50 % modulation);
/// more gain would only be limited.
pub const GAIN_MAX_DB: f64 = 0.0;
/// Lowest [`ConversionProfile::input_limit`].
pub const INPUT_LIMIT_MIN: f64 = 0.01;
/// Highest [`ConversionProfile::input_limit`]: full modulation.
pub const INPUT_LIMIT_MAX: f64 = 1.0;
/// The gain of a new profile, in decibels.
pub const DEFAULT_PROFILE_GAIN_DB: f64 = DEFAULT_GAIN_DB;
/// The input limit in use when a profile names none, as a fraction of full modulation.
pub const DEFAULT_PROFILE_INPUT_LIMIT: f64 = DEFAULT_INPUT_LIMIT;

/// The filter that shapes the audio band. It acts on the first stage of the conversion: the
/// first doubling of PCM below 352.8 kHz, or the filter that turns DSD input into PCM. PCM at
/// 352.8 kHz has no such stage and is not changed by it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConversionFilter {
    /// Linear phase. The default.
    #[default]
    Linear,
    /// Minimum phase.
    Minimum,
    /// Linear phase, gentle edge.
    Apodizing,
    /// Linear phase, very steep edge.
    Long,
}

impl ConversionFilter {
    /// Every filter, the default first.
    pub const ALL: [ConversionFilter; 4] = [
        ConversionFilter::Linear,
        ConversionFilter::Minimum,
        ConversionFilter::Apodizing,
        ConversionFilter::Long,
    ];

    /// The fixed name: `linear`, `minimum`, `apodizing` or `long`.
    pub fn name(self) -> &'static str {
        self.preset().name()
    }

    /// One line on what the filter does.
    pub fn description(self) -> &'static str {
        match self {
            ConversionFilter::Linear => "linear phase: equal ringing before and after a transient",
            ConversionFilter::Minimum => {
                "minimum phase: no ringing before a transient, more delay near the top of the band"
            }
            ConversionFilter::Apodizing => {
                "linear phase, gentle edge: rolls off from 17.6 kHz for 44.1 kHz input"
            }
            ConversionFilter::Long => {
                "linear phase, very steep edge: 21.8 to 22.05 kHz for 44.1 kHz input, longer ringing"
            }
        }
    }

    /// The filter with this name, ASCII case ignored.
    pub fn from_name(name: &str) -> Option<ConversionFilter> {
        ConversionFilter::ALL.into_iter().find(|f| f.name().eq_ignore_ascii_case(name))
    }

    fn preset(self) -> FilterPreset {
        match self {
            ConversionFilter::Linear => FilterPreset::Linear,
            ConversionFilter::Minimum => FilterPreset::Minimum,
            ConversionFilter::Apodizing => FilterPreset::Apodizing,
            ConversionFilter::Long => FilterPreset::Long,
        }
    }
}

impl fmt::Display for ConversionFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The modulator orders that `rate` accepts, lowest first.
pub fn accepted_orders(rate: DsdRate) -> &'static [usize] {
    dsd_upsample::accepted_orders(Band::Audio, rate.multiplier())
}

/// The modulator order of a new profile.
pub fn default_order(rate: DsdRate) -> usize {
    Options::new(Output::Dsd { mult: rate.multiplier() }).order
}

/// One named set of conversion choices. Make one with [`ConversionProfile::new`] and change
/// its fields.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ConversionProfile {
    /// What a front end shows and [`builtin`] or a store finds it by.
    pub name: String,
    /// The DSD rate made.
    pub rate: DsdRate,
    /// The filter of the audio band.
    pub filter: ConversionFilter,
    /// Modulator order, one of [`accepted_orders`].
    pub order: usize,
    /// Gain before the modulator in decibels, [`GAIN_MIN_DB`]..=[`GAIN_MAX_DB`].
    pub gain_db: f64,
    /// The level the modulator's input is limited to, as a fraction of full modulation,
    /// [`INPUT_LIMIT_MIN`]..=[`INPUT_LIMIT_MAX`]. `None` is [`DEFAULT_PROFILE_INPUT_LIMIT`]; a
    /// higher one can overload the modulator, which the counters report.
    pub input_limit: Option<f64>,
    /// Add dither of one 24-bit step before the modulator.
    pub dither: bool,
    /// A room-correction filter: an impulse response in a WAV or FLAC file, with one channel or
    /// as many as the music.
    pub room: Option<PathBuf>,
}

impl ConversionProfile {
    /// The library's defaults at `rate`: the linear filter, its default order, −6 dB, no
    /// dither and no room filter.
    pub fn new(name: impl Into<String>, rate: DsdRate) -> ConversionProfile {
        ConversionProfile {
            name: name.into(),
            rate,
            filter: ConversionFilter::Linear,
            order: default_order(rate),
            gain_db: DEFAULT_PROFILE_GAIN_DB,
            input_limit: None,
            dither: false,
            room: None,
        }
    }

    /// Whether a conversion would take these settings. The room filter's file is not opened.
    pub fn validate(&self) -> Result<()> {
        self.options(self.gain_db).map(drop)
    }

    /// dsd-upsample's options with `gain_db` in place of the profile's own. The room filter is
    /// left for the caller, who knows the input's rate.
    pub(crate) fn options(&self, gain_db: f64) -> Result<Options> {
        let refuse = |what: String| Err(Error::Profile(what));
        if !(GAIN_MIN_DB..=GAIN_MAX_DB).contains(&self.gain_db) {
            return refuse(format!("gain {} dB is outside {GAIN_MIN_DB} to {GAIN_MAX_DB} dB", self.gain_db));
        }
        if let Some(limit) = self.input_limit {
            if !(INPUT_LIMIT_MIN..=INPUT_LIMIT_MAX).contains(&limit) {
                return refuse(format!(
                    "input limit {limit} is outside {INPUT_LIMIT_MIN} to {INPUT_LIMIT_MAX}"
                ));
            }
        }
        let mut opts = Options::new(Output::Dsd { mult: self.rate.multiplier() });
        opts.filter = self.filter.preset();
        opts.order = self.order;
        opts.gain_db = gain_db;
        opts.input_limit = self.input_limit;
        opts.dither = self.dither;
        opts.threads = false;
        opts.salvage = false;
        opts.room = None;
        match opts.validate() {
            Ok(()) => Ok(opts),
            Err(dsd_upsample::Error::InvalidArgument(why)) => refuse(why),
            Err(e) => refuse(e.to_string()),
        }
    }
}

/// The profiles that are always there. The first is what [`crate::upsample::convert_file`]
/// does at DSD128.
pub fn builtin() -> Vec<ConversionProfile> {
    let mut all: Vec<ConversionProfile> = ConversionFilter::ALL
        .into_iter()
        .map(|filter| {
            let mut p = ConversionProfile::new(format!("{filter}-128"), DsdRate::Dsd128);
            p.filter = filter;
            p
        })
        .collect();
    all.push(ConversionProfile::new("linear-256", DsdRate::Dsd256));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_have_names_and_descriptions() {
        for f in ConversionFilter::ALL {
            assert_eq!(ConversionFilter::from_name(&f.to_string().to_uppercase()), Some(f));
            assert!(!f.description().is_empty());
            assert_eq!(f.preset().name(), f.name());
        }
        // A filter the library gains must be offered here too.
        assert_eq!(FilterPreset::ALL.len(), ConversionFilter::ALL.len());
        assert_eq!(ConversionFilter::from_name("sharp"), None);
    }

    #[test]
    fn a_new_profile_is_the_library_default() {
        for rate in DsdRate::ALL {
            let ours = ConversionProfile::new("x", rate).options(DEFAULT_GAIN_DB).unwrap();
            let mut theirs = Options::new(Output::Dsd { mult: rate.multiplier() });
            theirs.threads = false;
            assert_eq!(format!("{ours:?}"), format!("{theirs:?}"));
        }
    }

    #[test]
    fn every_offered_choice_is_valid() {
        for rate in DsdRate::ALL {
            assert!(accepted_orders(rate).contains(&default_order(rate)));
            for &order in accepted_orders(rate) {
                for filter in ConversionFilter::ALL {
                    let mut p = ConversionProfile::new("x", rate);
                    (p.order, p.filter) = (order, filter);
                    for gain in [GAIN_MIN_DB, GAIN_MAX_DB] {
                        for limit in [None, Some(INPUT_LIMIT_MIN), Some(INPUT_LIMIT_MAX)] {
                            (p.gain_db, p.input_limit) = (gain, limit);
                            p.validate().unwrap();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_bad_value_is_named() {
        let refused = |change: fn(&mut ConversionProfile)| {
            let mut p = ConversionProfile::new("x", DsdRate::Dsd128);
            change(&mut p);
            p.validate().unwrap_err().to_string()
        };
        assert!(refused(|p| p.gain_db = 0.5).contains("gain 0.5 dB"));
        assert!(refused(|p| p.gain_db = f64::NAN).contains("gain NaN"));
        assert!(refused(|p| p.input_limit = Some(1.5)).contains("input limit 1.5"));
        assert!(refused(|p| p.input_limit = Some(f64::NAN)).contains("input limit"));
        assert!(refused(|p| p.order = 8).contains("order 8: DSD128 output accepts 5, 6, 7"));
    }

    #[test]
    fn built_in_profiles_are_valid_and_differ() {
        let all = builtin();
        for (i, p) in all.iter().enumerate() {
            p.validate().unwrap();
            assert!(all[..i].iter().all(|q| q.name != p.name));
        }
        assert_eq!(all[0], ConversionProfile::new("linear-128", DsdRate::Dsd128));
    }
}
