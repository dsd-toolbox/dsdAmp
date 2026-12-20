//! What an AirPlay 1 (RAOP) receiver sends: RTSP/1.x responses, Transport/Latency headers,
//! mDNS instance names, TXT lists, RTCP resend requests, and bounded verbatim ALAC framing.
#![no_main]

use dsdamp_netout::airplay::{
    MAX_BODY, encode_alac_verbatim, parse_audio_latency, parse_instance_name, parse_resend_request,
    parse_rtsp_response, parse_transport, parse_u8_list,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    for eof in [false, true] {
        if let Ok(Some(r)) = parse_rtsp_response(data, eof) {
            assert!(r.body.len() <= data.len().max(MAX_BODY));
        }
    }
    let _ = parse_resend_request(data);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = parse_transport(s);
        let _ = parse_audio_latency(s);
        let _ = parse_instance_name(s);
        let _ = parse_u8_list(s);
    }
    let mut samples = Vec::with_capacity((data.len() / 2).min(704));
    for pair in data.chunks_exact(2).take(704) {
        samples.push(i16::from_le_bytes([pair[0], pair[1]]));
    }
    let mut out = Vec::new();
    encode_alac_verbatim(&samples, &mut out);
});
