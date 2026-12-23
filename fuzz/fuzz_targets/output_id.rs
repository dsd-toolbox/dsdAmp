//! Output identifiers as a settings file or a control message would carry them. Whatever is
//! accepted must name the same output again when written out.
#![no_main]

use dsdamp_control::OutputId;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(id) = text.parse::<OutputId>() {
        assert_eq!(id.to_string(), text);
    }
});
