//! Control-transport frames. A length above the cap is an error. A frame that decodes must
//! encode back to itself.
#![no_main]

use dsdamp_control::remote::{Decoder, encode};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut dec = Decoder::new();
    let Ok(frames) = dec.push(data) else {
        return;
    };
    let mut buf = Vec::new();
    for frame in frames {
        buf.clear();
        encode(&frame, &mut buf).expect("a decoded frame encodes");
        let again = Decoder::new().push(&buf).expect("an encoded frame decodes");
        assert_eq!(again, vec![frame]);
    }
});
