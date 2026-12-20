//! Untrusted RFC 6455 WebSocket frame headers received from a Roon Core.
#![no_main]

use dsdamp_netout::roon::ws::parse_frame_header;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = parse_frame_header(data);
});
