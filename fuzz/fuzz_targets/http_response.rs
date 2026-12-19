//! Responses from a device to the control client (Content-Length, chunked, to the end), and
//! URLs it hands out.
#![no_main]

use dsdamp_netout::http::{MAX_BODY, parse_response, parse_url};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    for eof in [false, true] {
        if let Ok(Some(r)) = parse_response(data, eof) {
            assert!(r.body.len() <= data.len().max(MAX_BODY));
        }
    }
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = parse_url(s);
    }
});
