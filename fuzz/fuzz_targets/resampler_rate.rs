//! Untrusted sample rates and channel counts from file headers fed to the resampler.
#![no_main]

use dsdamp_engine::resample::Resampler32;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 9 {
        return;
    }
    let from = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let to = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let channels = usize::from(data[8]);
    let Ok(mut r) = Resampler32::new(from, to, channels) else {
        return;
    };
    // Both FFT and sinc backends keep delay and memory strictly bounded for any accepted rate.
    assert!(r.output_delay() <= 8192);
    let frame_count = data.get(9).copied().unwrap_or(0);
    let frames = usize::from(frame_count);
    let input = vec![0.25f32; frames * channels];
    let mut out = Vec::new();
    if r.push(&input, &mut out).is_ok() && r.finish(&mut out).is_ok() {
        // Independent of `rounded_output_frames`: the same half-away formula, so a wrong
        // library count fails here. `(N * (to/from))` in f64 is not used; it is one frame
        // short when the product falls just below a half (95 frames, 12800 Hz to 65280 Hz).
        let from_u = u128::from(from);
        let want = (u128::from(frame_count).saturating_mul(u128::from(to)).saturating_add(from_u / 2)
            / from_u) as usize;
        assert_eq!(out.len(), want * channels);
    }
});
