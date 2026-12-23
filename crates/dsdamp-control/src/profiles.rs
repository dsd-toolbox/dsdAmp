//! Conversion profiles: the choices for [`crate::convert_with`], and the ones the user saved.
//!
//! The built-in profiles come with dsdamp and can't be changed. Saved ones are kept in
//! [`FILE`] in dsdamp's config folder, by the rules of [`crate::settings`].

#[cfg(test)]
mod tests;

pub use dsdamp_engine::profile::{
    ConversionFilter, ConversionProfile, DEFAULT_PROFILE_GAIN_DB, DEFAULT_PROFILE_INPUT_LIMIT, GAIN_MAX_DB,
    GAIN_MIN_DB, INPUT_LIMIT_MAX, INPUT_LIMIT_MIN, accepted_orders, builtin, default_order,
};

use crate::settings::{Document, SavedPath, Store};
use dsdamp_engine::upsample::DsdRate;
use dsdamp_engine::{Error, Result};
use serde::{Deserialize, Serialize};

/// The saved profiles' file name.
pub const FILE: &str = "profiles.json";
/// The most profiles saved or read; the rest are left out.
pub const MAX_PROFILES: usize = 200;
/// The longest name, in characters.
pub const MAX_NAME: usize = 64;

type Other = serde_json::Map<String, serde_json::Value>;

/// The file of saved profiles.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SavedProfiles {
    /// In the order they were first saved.
    pub profiles: Vec<SavedProfile>,
    /// Keys this version does not know. They are written back as they were.
    #[serde(flatten)]
    pub other: Other,
}

/// A [`ConversionProfile`] as saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SavedProfile {
    /// Its name, unique whatever the case of its letters.
    pub name: String,
    /// `128`, `256`, `512` or `1024`.
    pub rate: u32,
    /// [`ConversionFilter::name`].
    pub filter: String,
    /// Modulator order.
    pub order: usize,
    /// Decibels, to a thousandth.
    pub gain_db: f64,
    /// Fraction of full modulation, to a thousandth. Left out for the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_limit: Option<f64>,
    /// Dither is on.
    pub dither: bool,
    /// The room filter's file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<SavedPath>,
    /// Keys this version does not know. They are written back as they were.
    #[serde(flatten)]
    pub other: Other,
}

impl Default for SavedProfile {
    fn default() -> SavedProfile {
        SavedProfile::new(&ConversionProfile::new("", DsdRate::Dsd128), Other::new())
    }
}

/// `value` in its range and to a thousandth, so that it reads back as it was written.
fn tidy(value: f64, min: f64, max: f64, default: f64) -> f64 {
    let value = if value.is_finite() { value.clamp(min, max) } else { default };
    (value * 1000.0).round() / 1000.0
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Whether `name` is a built-in profile, which can't be saved over or removed.
pub fn is_builtin(name: &str) -> bool {
    builtin().iter().any(|p| same_name(&p.name, name))
}

/// Why `name` can't be the name of a saved profile.
fn name_problem(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        Some("it needs a name")
    } else if name.trim() != name || name.chars().any(char::is_control) {
        Some("its name has spaces around it or control characters")
    } else if name.chars().count() > MAX_NAME {
        Some("its name is longer than 64 characters")
    } else if is_builtin(name) {
        Some("a built-in profile has that name")
    } else {
        None
    }
}

impl SavedProfile {
    fn new(profile: &ConversionProfile, other: Other) -> SavedProfile {
        SavedProfile {
            name: profile.name.clone(),
            rate: profile.rate.multiplier(),
            filter: profile.filter.name().to_owned(),
            order: profile.order,
            gain_db: profile.gain_db,
            input_limit: profile.input_limit,
            dither: profile.dither,
            room: profile.room.as_deref().map(SavedPath::new),
            other,
        }
    }

    /// The profile. An unknown rate or filter is the default one.
    pub fn profile(&self) -> ConversionProfile {
        let rate = DsdRate::from_multiplier(self.rate).unwrap_or(DsdRate::Dsd128);
        let mut profile = ConversionProfile::new(self.name.clone(), rate);
        profile.filter = ConversionFilter::from_name(&self.filter).unwrap_or_default();
        profile.order = self.order;
        profile.gain_db = self.gain_db;
        profile.input_limit = self.input_limit;
        profile.dither = self.dither;
        profile.room = self.room.as_ref().map(SavedPath::to_path);
        profile
    }

    fn sanitise(&mut self) {
        let rate = DsdRate::from_multiplier(self.rate).unwrap_or(DsdRate::Dsd128);
        self.rate = rate.multiplier();
        let filter = ConversionFilter::from_name(&self.filter).unwrap_or_default();
        filter.name().clone_into(&mut self.filter);
        if !accepted_orders(rate).contains(&self.order) {
            self.order = default_order(rate);
        }
        self.gain_db = tidy(self.gain_db, GAIN_MIN_DB, GAIN_MAX_DB, DEFAULT_PROFILE_GAIN_DB);
        self.input_limit =
            self.input_limit.map(|l| tidy(l, INPUT_LIMIT_MIN, INPUT_LIMIT_MAX, DEFAULT_PROFILE_INPUT_LIMIT));
        if let Some(room) = &mut self.room {
            room.sanitise();
        }
    }
}

impl Document for SavedProfiles {
    const VERSION: u64 = 1;
    const MAX_BYTES: usize = 1 << 20;

    /// Profiles without a usable name, and all but the first of one name, are left out.
    fn sanitise(&mut self) {
        let mut seen = std::collections::BTreeSet::new();
        self.profiles.retain(|p| name_problem(&p.name).is_none() && seen.insert(p.name.to_lowercase()));
        self.profiles.truncate(MAX_PROFILES);
        self.profiles.iter_mut().for_each(SavedProfile::sanitise);
        // The version stands beside these fields, not among them.
        self.other.remove("version");
    }
}

/// The built-in and the saved profiles.
#[derive(Debug)]
pub struct Profiles {
    store: Store,
    saved: SavedProfiles,
    writable: bool,
    problem: Option<String>,
}

impl Profiles {
    /// Reads the profiles saved in `store`; [`Store::in_config_dir`] with [`FILE`] is the
    /// user's own. This never fails: see [`Self::problem`].
    pub fn load(store: Store) -> Profiles {
        let mut profiles = Profiles { store, saved: SavedProfiles::default(), writable: true, problem: None };
        profiles.reload();
        profiles
    }

    /// Reads the file again.
    fn reload(&mut self) {
        let loaded = self.store.load::<SavedProfiles>();
        (self.saved, self.writable) = (loaded.document, loaded.writable);
        if loaded.problem.is_some() {
            self.problem = loaded.problem;
        }
    }

    /// What to tell the user, when the file could not be used.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Every profile, the built-in ones first.
    pub fn list(&self) -> Vec<ConversionProfile> {
        let mut all = builtin();
        all.extend(self.saved.profiles.iter().map(SavedProfile::profile));
        all
    }

    /// The profile with this name, whatever the case of its letters.
    pub fn get(&self, name: &str) -> Option<ConversionProfile> {
        self.list().into_iter().find(|p| same_name(&p.name, name))
    }

    /// Saves `profile`, in place of the saved one with its name. Gain and input limit are
    /// saved to a thousandth. The file is read again first, so what another front end saved
    /// meanwhile stays.
    pub fn save(&mut self, profile: &ConversionProfile) -> Result<()> {
        if let Some(why) = name_problem(&profile.name) {
            return Err(Error::Profile(format!("{:?} can't be saved: {why}", profile.name)));
        }
        profile.validate()?;
        self.reload();
        let mut saved = self.saved.clone();
        let full = saved.profiles.len() >= MAX_PROFILES;
        match saved.profiles.iter_mut().find(|p| same_name(&p.name, &profile.name)) {
            Some(old) => *old = SavedProfile::new(profile, std::mem::take(&mut old.other)),
            None if full => {
                return Err(Error::Profile(format!("{MAX_PROFILES} profiles are saved already")));
            }
            None => saved.profiles.push(SavedProfile::new(profile, Other::new())),
        }
        self.write(saved)
    }

    /// Removes a saved profile. `false` when there is none with this name.
    pub fn remove(&mut self, name: &str) -> Result<bool> {
        if is_builtin(name) {
            return Err(Error::Profile(format!("{name:?} is built in and can't be removed")));
        }
        self.reload();
        let mut saved = self.saved.clone();
        saved.profiles.retain(|p| !same_name(&p.name, name));
        if saved.profiles.len() == self.saved.profiles.len() {
            return Ok(false);
        }
        self.write(saved).map(|()| true)
    }

    fn write(&mut self, mut saved: SavedProfiles) -> Result<()> {
        if !self.writable {
            let path = self.store.path().display();
            return Err(Error::Profile(format!("{path} can't be read, so it is not overwritten")));
        }
        saved.sanitise();
        self.store.save(&saved)?;
        self.saved = saved;
        Ok(())
    }
}
