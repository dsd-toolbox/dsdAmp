//! Untrusted DSF, DFF, WAV and FLAC files read through the engine's sources: the code between
//! dsd2pcm's readers and the ring (frame queue, neighbour frames, channel interleave, the
//! end-of-file padding, the seek stash, and the filters for DSD above DSD64). dsd2pcm fuzzes its own readers; this target covers
//! what dsdamp adds on top of them.
//!
//! The input is the whole file. The engine opens paths, so each input is written to one
//! scratch file per process (libFuzzer runs inputs one at a time).
#![no_main]

use dsdamp_engine::source;
use libfuzzer_sys::fuzz_target;
use std::path::PathBuf;
use std::sync::LazyLock;

/// Samples delivered at most per input, so a header that claims hours of audio stays fast.
const MAX_SAMPLES: usize = 1 << 20;
/// Calls to `read` at most per input.
const MAX_READS: usize = 4096;

static SCRATCH: LazyLock<PathBuf> =
    LazyLock::new(|| std::env::temp_dir().join(format!("dsdamp-fuzz-source-{}.bin", std::process::id())));

/// Reads to the end (or the bounds) and returns the frames delivered.
fn drain(src: &mut dyn source::Source, channels: usize) -> u64 {
    let mut out = Vec::new();
    let mut frames = 0u64;
    for _ in 0..MAX_READS {
        let before = out.len();
        let Ok(n) = src.read(&mut out) else { break };
        // Every read appends exactly the frames it reports, interleaved.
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
    let Ok(mut src) = source::open(&SCRATCH) else {
        return;
    };
    let info = src.info().clone();
    let channels = usize::from(info.channels).max(1);
    let _ = info.describe();
    let _ = info.duration();
    let got = drain(src.as_mut(), channels);
    assert!(got <= info.frames, "source delivered {got} frames, header promised {}", info.frames);
    // Seek somewhere chosen by the input, then read on; a seek may fail but must not panic.
    let at = data.last().map_or(0, |&b| info.frames.saturating_mul(u64::from(b)) / 255);
    if let Ok(landed) = src.seek(at) {
        assert!(landed <= info.frames);
        let after = drain(src.as_mut(), channels);
        assert!(
            landed.saturating_add(after) <= info.frames,
            "seek({landed}) + read({after}) exceeded {}",
            info.frames
        );
    }
});
