//! The saved settings file, which anything may have written to. Reading it must return without
//! panicking, with every value in its range, and what is read must survive being saved.
#![no_main]

use dsdamp_control::settings::{Settings, decode, encode};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(mut settings) = decode::<Settings>(data) else { return };
    let sound = &settings.sound;
    assert!((-80.0..=0.0).contains(&sound.volume_db));
    assert!((-1.0..=1.0).contains(&sound.balance));
    assert!((-12.0..=0.0).contains(&sound.headroom_db));
    assert!(sound.bands_db.iter().chain([&sound.preamp_db]).all(|db| (-12.0..=12.0).contains(db)));
    assert!(settings.queue.index.is_none_or(|i| i < settings.queue.entries.len()));
    // Unknown keys may hold numbers whose last digit changes on the way.
    let (bytes, short) = encode(&settings).expect("what was read can be written");
    assert!(!short);
    let mut again: Settings = decode(&bytes).expect("what was written can be read");
    settings.other.clear();
    again.other.clear();
    assert_eq!(again, settings);
});
