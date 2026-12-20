//! MPD command lines. A line over the cap is an error. Parsing a line must not panic.
#![no_main]

use dsdamp_control::mpd::{LineDecoder, parse_line};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut dec = LineDecoder::new();
    if dec.push(data).is_err() {
        return;
    }
    while let Some(line) = dec.next_line() {
        let _ = parse_line(&line);
    }
});
