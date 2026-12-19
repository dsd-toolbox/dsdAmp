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
    let frames = usize::from(data.get(9).copied().unwrap_or(0));
    let input = vec![0.25f32; frames * channels];
    let mut out = Vec::new();
    if r.push(&input, &mut out).is_ok() && r.finish(&mut out).is_ok() {
        let want = (frames as f64 * f64::from(to) / f64::from(from)).round() as usize;
        assert_eq!(out.len(), want * channels);
    }
});
