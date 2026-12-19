//! What a UPnP device sends back: SSDP answers, device descriptions, SOAP replies and Sonos
//! zone group state.
#![no_main]

use dsdamp_netout::sonos::{coordinator_in, parse_clock, parse_description};
use dsdamp_netout::upnp::{attribute, element_text, parse_ssdp, tags, unescape};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = parse_ssdp(data);
    let Ok(s) = std::str::from_utf8(data) else { return };
    let _ = unescape(s);
    for name in ["roomName", "CurrentTransportState", "ZoneGroupState", "a"] {
        let _ = element_text(s, name);
    }
    for (tag, _) in tags(s, "ZoneGroupMember") {
        let _ = attribute(tag, "UUID");
    }
    let _ = parse_description(s, "h:1");
    let _ = coordinator_in(s, "RINCON_X");
    let _ = parse_clock(s);
});
