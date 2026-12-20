//! dsdamp-net frames. A length above the cap is an error. A message that decodes must encode
//! back to itself.
#![no_main]

use dsdamp_net::{encode, Decoder};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut dec = Decoder::new();
    let Ok(msgs) = dec.push(data) else {
        return;
    };
    let mut buf = Vec::new();
    for msg in msgs {
        buf.clear();
        encode(&msg, &mut buf).expect("a decoded message encodes");
        let again = Decoder::new().push(&buf).expect("an encoded message decodes");
        assert_eq!(again, vec![msg]);
    }
});
