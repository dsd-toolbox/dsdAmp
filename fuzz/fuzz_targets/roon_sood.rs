//! Untrusted SOOD discovery datagrams from the local network.
#![no_main]

use dsdamp_netout::roon::sood::{core_from_packet, parse_packet};
use libfuzzer_sys::fuzz_target;
use std::net::{IpAddr, Ipv4Addr};

fuzz_target!(|data: &[u8]| {
    if let Ok(pkt) = parse_packet(data) {
        let _ = core_from_packet(&pkt, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)));
    }
});
