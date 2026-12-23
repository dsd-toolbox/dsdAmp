//! The saved conversion profiles, which anything may have written to. Reading them must return
//! without panicking, every profile read must be one a conversion takes, and what is read must
//! survive being saved.
#![no_main]

use dsdamp_control::profiles::SavedProfiles;
use dsdamp_control::settings::{decode, encode};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(mut file) = decode::<SavedProfiles>(data) else { return };
    for saved in &file.profiles {
        saved.profile().validate().expect("a profile that was read is usable");
    }
    // Unknown keys may hold numbers whose last digit changes on the way.
    let (bytes, _) = encode(&file).expect("what was read can be written");
    let mut again: SavedProfiles = decode(&bytes).expect("what was written can be read");
    for file in [&mut file, &mut again] {
        file.other.clear();
        file.profiles.iter_mut().for_each(|p| p.other.clear());
    }
    assert_eq!(again, file);
});
