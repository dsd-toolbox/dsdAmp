//! Request heads a device sends to the media server, and the range header in them.
#![no_main]

use dsdamp_netout::http::{parse_range, parse_request};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(Some((req, used))) = parse_request(data) {
        assert!(used <= data.len());
        if let Some(r) = req.range {
            if let Some((a, b)) = r.resolve(1 << 20) {
                assert!(a <= b && b < 1 << 20);
            }
        }
    }
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = parse_range(s);
    }
});
