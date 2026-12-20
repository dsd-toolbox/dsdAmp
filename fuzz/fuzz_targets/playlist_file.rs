//! Untrusted M3U, M3U8 and PLS playlists through the engine's playlist reader. The first byte
//! picks the kind; the rest is the file. Every kind must return, within the limits, without
//! panicking.
#![no_main]

use dsdamp_engine::playlist_file::{Kind, Limits, parse};
use libfuzzer_sys::fuzz_target;
use std::path::Path;

fuzz_target!(|data: &[u8]| {
    let Some((&pick, bytes)) = data.split_first() else { return };
    let kind = match pick % 3 {
        0 => Kind::M3u,
        1 => Kind::M3u8,
        _ => Kind::Pls,
    };
    let limits = Limits::default();
    if let Ok(list) = parse(bytes, kind, Path::new("/music/lists"), limits) {
        assert!(list.entries.len() <= limits.entries);
    }
});
