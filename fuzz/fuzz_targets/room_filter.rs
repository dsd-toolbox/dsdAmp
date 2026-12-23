//! An untrusted impulse response: the reader, its checks and the resampling to the rates a
//! conversion asks for. Whatever is accepted has a finite gain and a length within the limit.
//!
//! The engine opens paths, so each input is written to one scratch file per process (libFuzzer
//! runs inputs one at a time).
#![no_main]

use dsdamp_engine::room::RoomFilter;
use libfuzzer_sys::fuzz_target;
use std::path::PathBuf;
use std::sync::LazyLock;

/// Longer responses are only read, so that one input stays fast.
const MAX_RESAMPLED: usize = 1 << 13;

static SCRATCH: LazyLock<PathBuf> =
    LazyLock::new(|| std::env::temp_dir().join(format!("dsdamp-fuzz-room-{}.bin", std::process::id())));

fuzz_target!(|data: &[u8]| {
    if std::fs::write(&*SCRATCH, data).is_err() {
        return;
    }
    let Ok(filter) = RoomFilter::open(&SCRATCH) else {
        return;
    };
    assert!(filter.peak_gain_db().is_finite());
    assert!((1..=6).contains(&filter.channels()));
    if filter.len() > MAX_RESAMPLED {
        return;
    }
    for input in [44_100, 96_000, 2_822_400] {
        // Resampling may leave nothing of a filter that is all above the new band; that is an
        // error, not a panic.
        if let Ok(room) = filter.for_conversion(input) {
            assert!(room.rate() <= 352_800 && !room.is_empty());
        }
    }
});
