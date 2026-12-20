//! Untrusted SACD ISO images read through `dsdamp_engine::sacd`, `source::open_dsd` and
//! `source::open`: exercises TOC parsing for both stereo and multichannel areas, on-the-fly
//! DSD/DST decoding via `scarletbook`, bounded raw DSD reads and seeks, and the shared DSD
//! conversion path via `dsd2pcm`.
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

fn drain_dsd(stream: &mut dyn source::DsdStream, channels: usize) -> u64 {
    let mut chan = vec![Vec::new(); channels];
    let mut bytes_per_ch = 0u64;
    for _ in 0..MAX_READS {
        let Ok(n) = stream.read_bytes(4704, &mut chan) else { break };
        for buf in &mut chan {
            assert_eq!(buf.len(), n);
            buf.clear();
        }
        if n == 0 {
            break;
        }
        bytes_per_ch += n as u64;
        if bytes_per_ch >= (MAX_SAMPLES / 8) as u64 {
            break;
        }
    }
    bytes_per_ch
}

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
        if let Ok((info, mut stream)) = source::open_dsd(&first.path) {
            assert!(!info.converted);
            let channels = usize::from(info.channels).max(1);
            let _ = drain_dsd(stream.as_mut(), channels);
            let _ = stream.seek_frame(u64::from(data.last().copied().unwrap_or(0)));
        }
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
