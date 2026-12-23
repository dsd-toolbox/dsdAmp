use super::*;
use crate::settings::{decode, encode};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// A folder of its own for one test; never the user's config folder.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("dsdamp-profiles-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join(FILE)
    }

    fn load(&self) -> Profiles {
        Profiles::load(Store::at(self.file()))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mine(name: &str) -> ConversionProfile {
    let mut p = ConversionProfile::new(name, DsdRate::Dsd256);
    p.filter = ConversionFilter::Long;
    p.order = 8;
    p.gain_db = -9.25;
    p.input_limit = Some(0.45);
    p.dither = true;
    p.room = Some(std::env::temp_dir().join("Café 100%.wav"));
    p
}

#[test]
fn a_saved_profile_comes_back_whole() {
    let dir = Scratch::new();
    let mut profiles = dir.load();
    assert_eq!(profiles.problem(), None);
    assert_eq!(profiles.list(), builtin());
    profiles.save(&mine("Evening")).unwrap();
    let again = dir.load();
    assert_eq!(again.get("evening"), Some(mine("Evening")));
    assert_eq!(again.list().len(), builtin().len() + 1);
    // Every default too, exactly: a rounded gain would change the converted bytes.
    let plain = ConversionProfile::new("Plain", DsdRate::Dsd128);
    profiles.save(&plain).unwrap();
    assert_eq!(dir.load().get("Plain"), Some(plain));
}

#[test]
fn saving_replaces_by_name_and_removing_forgets() {
    let dir = Scratch::new();
    let mut profiles = dir.load();
    profiles.save(&mine("A")).unwrap();
    profiles.save(&mine("B")).unwrap();
    let mut changed = mine("a");
    changed.gain_db = -3.0;
    profiles.save(&changed).unwrap();
    let names: Vec<String> = dir.load().list().into_iter().skip(builtin().len()).map(|p| p.name).collect();
    assert_eq!(names, ["a", "B"]);
    assert!(profiles.remove("A").unwrap());
    assert!(!profiles.remove("A").unwrap());
    assert_eq!(dir.load().get("a"), None);
}

#[test]
fn built_in_and_bad_profiles_are_refused() {
    let dir = Scratch::new();
    let mut profiles = dir.load();
    let long = "x".repeat(MAX_NAME + 1);
    for name in ["Linear-128", "", "  ", " a", "a\nb", long.as_str()] {
        let e = profiles.save(&mine(name)).unwrap_err();
        assert!(matches!(e, Error::Profile(_)), "{name:?}: {e}");
    }
    let mut bad = mine("bad");
    bad.order = 4;
    assert!(profiles.save(&bad).is_err());
    assert!(profiles.remove("linear-128").is_err());
    assert!(!dir.file().exists());
    for i in 0..MAX_PROFILES {
        profiles.saved.profiles.push(SavedProfile { name: format!("p{i}"), ..SavedProfile::default() });
    }
    profiles.write(profiles.saved.clone()).unwrap();
    assert!(profiles.save(&mine("one more")).is_err());
    profiles.save(&mine("p7")).unwrap();
}

#[test]
fn two_front_ends_do_not_lose_each_others_profiles() {
    let dir = Scratch::new();
    let (mut one, mut two) = (dir.load(), dir.load());
    one.save(&mine("one")).unwrap();
    two.save(&mine("two")).unwrap();
    let all = dir.load();
    assert!(all.get("one").is_some() && all.get("two").is_some());
}

#[test]
fn values_are_brought_into_range_and_unknown_keys_stay() {
    let bytes = br#"{"version":1,"later":[1],"profiles":[
        {"name":"a","rate":7,"filter":"sharp","order":99,"gain_db":40,"input_limit":-2,"shape":"new"},
        {"name":"A"},{"name":""},{"name":"linear-256"},{"rate":512}]}"#;
    let file: SavedProfiles = decode(bytes).unwrap();
    assert_eq!(file.profiles.len(), 1);
    let p = file.profiles[0].profile();
    p.validate().unwrap();
    assert_eq!((p.rate, p.filter, p.order), (DsdRate::Dsd128, ConversionFilter::Linear, 6));
    assert_eq!((p.gain_db, p.input_limit), (GAIN_MAX_DB, Some(INPUT_LIMIT_MIN)));
    let text = String::from_utf8(encode(&file).unwrap().0).unwrap();
    assert!(text.contains("\"later\"") && text.contains("\"shape\": \"new\""), "{text}");

    // Saving over it keeps the key.
    let dir = Scratch::new();
    std::fs::write(dir.file(), bytes).unwrap();
    dir.load().save(&mine("a")).unwrap();
    let text = std::fs::read_to_string(dir.file()).unwrap();
    assert!(text.contains("\"later\"") && text.contains("\"shape\": \"new\""), "{text}");
}

#[test]
fn a_damaged_file_is_kept_aside_and_reported() {
    let dir = Scratch::new();
    std::fs::write(dir.file(), b"{").unwrap();
    let mut profiles = dir.load();
    assert!(profiles.problem().unwrap().contains("damaged"));
    assert_eq!(profiles.list(), builtin());
    profiles.save(&mine("a")).unwrap();
    assert!(dir.0.join("profiles.json.damaged").exists());
    assert!(dir.load().get("a").is_some());
}
