//! Untrusted MOO/1 messages received from a Roon Core over WebSocket.
#![no_main]

use dsdamp_netout::roon::moo::parse;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(msg) = parse(data) {
        let _ = msg.json();
    }
});
