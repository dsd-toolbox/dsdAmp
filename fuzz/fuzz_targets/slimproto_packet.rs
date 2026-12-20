//! Untrusted SlimProto packets from a player and WAV header slicing.
#![no_main]

use dsdamp_netout::slimproto::wire::{
    MAX_PACKET, is_discovery_probe, parse_wav_data_slice, take_packet,
};
use libfuzzer_sys::fuzz_target;
use std::io::Cursor;

fuzz_target!(|data: &[u8]| {
    let mut buf = data.to_vec();
    while let Ok(Some(_pkt)) = take_packet(&mut buf) {}
    assert!(buf.len() <= data.len() && MAX_PACKET > 0);
    let _ = is_discovery_probe(data);
    let _ = parse_wav_data_slice(&mut Cursor::new(data));
});
