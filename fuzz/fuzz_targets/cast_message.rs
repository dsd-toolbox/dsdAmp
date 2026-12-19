//! What a Cast device sends: length-prefixed protobuf frames and their JSON payloads.
#![no_main]

use dsdamp_netout::cast::{MAX_FRAME, MediaView, app_transport, apply_media, decode_message, take_frame};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = decode_message(data);
    let mut buf = data.to_vec();
    while let Ok(Some(m)) = take_frame(&mut buf) {
        let mut view = MediaView::default();
        let _ = apply_media(&m.payload, &mut view);
        let _ = app_transport(&m.payload, "CC1AD845");
    }
    assert!(buf.len() <= data.len() && MAX_FRAME > 0);
    if let Ok(s) = std::str::from_utf8(data) {
        let mut view = MediaView::default();
        let _ = apply_media(s, &mut view);
        let _ = app_transport(s, "CC1AD845");
    }
});
