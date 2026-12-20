//! Untrusted SACD ISO images read through `dsdamp_engine::sacd` and `source::open`:
//! exercises TOC parsing for both stereo and multichannel areas, DST/DSD frame decoding via
//! `scarletbook`, conversion to PCM via `dsd2pcm`, and bounded seeking.
#![no_main]

use dsdamp_engine::sacd::{self, SacdArea};
use dsdamp_engine::source;
use libfuzzer_sys::fuzz_target;
use std::path::PathBuf;
use std::sync::LazyLock;

/// Samples delivered at most per input, so a large TOC stays fast.
const MAX_SAMPLES: usize = 1 << 19;
/// Calls to `read` at most per input.
const MAX_READS: usize = 512;

static SCRATCH: LazyLock<PathBuf> =
    LazyLock::new(|| std::env::temp_dir().join(format!("dsdamp-fuzz-sacd-{}.iso", std::process::id())));

fn drain(src: &mut dyn source::Source, channels: usize) -> u64 {
    let mut out = Vec::new();
    let mut frames = 0u64;
    for _ in 0..MAX_READS {
        let before = out.len();
        let Ok(n) = src.read(&mut out) else { break };
        assert_eq!(out.len() - before, n * channels, "read reported {n} frames");
        if n == 0 || out.len() >= MAX_SAMPLES {
            break;
        }
        frames += n as u64;
        out.clear();
    }
    frames
}

fuzz_target!(|data: &[u8]| {
    if std::fs::write(&*SCRATCH, data).is_err() {
        return;
    }
    for area in [SacdArea::Stereo, SacdArea::Multichannel] {
        let Ok(tracks) = sacd::list_tracks(&SCRATCH, area) else {
            continue;
        };
        let Some(first) = tracks.first() else {
            continue;
        };
        let Ok(mut src) = source::open(&first.path) else {
            continue;
        };
        let info = src.info().clone();
        let channels = usize::from(info.channels).max(1);
        let _ = info.describe();
        let _ = info.duration();
        let got = drain(src.as_mut(), channels);
        assert!(got <= info.frames, "SACD source delivered {got} frames, expected <= {}", info.frames);
        let at = data.last().map_or(0, |&b| info.frames.saturating_mul(u64::from(b)) / 255);
        if let Ok(landed) = src.seek(at) {
            assert!(landed <= info.frames);
            let after = drain(src.as_mut(), channels);
            assert!(landed.saturating_add(after) <= info.frames);
        }
    }
});
