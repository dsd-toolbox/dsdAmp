//! Turns a generated DSF or WAV into the PCM the resampler paths produce, so dsd-measure can
//! score them.
//!
//! [`decode_file`] is the engine's DSD-to-PCM conversion alone, at any DSD rate. Every
//! resampler path decodes with the engine (DSD64 becomes 88.2 kHz) and then resamples 88.2 kHz to
//! 44.1 kHz with the FFT resampler. That stage is shared, so a comparison sees only what follows:
//!
//! - [`Route::Fft`]: 44,100 Hz to 48,000 Hz, one FFT resampler.
//! - [`Route::Sinc`]: the windowed-sinc backend on the same 44,100 Hz to 48,000 Hz pair as the
//!   FFT path. Playback would pick the FFT for this pair; forcing the sinc is what makes the two
//!   backends comparable. A 44,101 Hz source was not used: labelling 44,100 Hz samples as 44,101 Hz
//!   shifts the tone by 0.023 Hz, and reaching a true 44,101 Hz grid takes another resample, and
//!   both of those move the figures on their own.
//! - [`Route::Gapless`]: the FFT resample, pushed as two pieces through one resampler, split at 1 s.
//! - [`Route::Seek`]: the FFT resample up to 1 s, then a reset and pre-roll, spliced back onto that
//!   timeline so a measurement window still lines up with the signal.
//!
//! A file shorter than 2 s (dsd-measure's preflight is 0.5 s) skips the split and the seek and
//! resamples straight through.

mod wav;

use dsdamp_engine::resample::{Resampler32, ResamplerKind};
use dsdamp_engine::source;
use std::path::Path;
use thiserror::Error;

/// PCM rate the engine delivers for DSD64.
const DECODED_RATE: u32 = 88_200;
/// Exact 2:1 downsample, still on the FFT resampler.
const MID_RATE: u32 = 44_100;
/// Device rate every path writes.
const DEVICE_RATE: u32 = 48_000;
/// Split and seek point, in seconds of the 44.1 kHz stream. Inside dsd-measure's first analysis window.
const BOUNDARY_S: u32 = 1;
/// A shorter stream has no room for a 1 s boundary (the preflight tone is 0.5 s).
const MIN_SECONDS: u32 = 2;
/// Input frames per `push`, the decoder's usual chunk.
const CHUNK: usize = 4096;

/// Which resampler path to render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// 44,100 Hz to 48,000 Hz, FFT.
    Fft,
    /// Windowed sinc, 44,100 Hz to 48,000 Hz, the same pair as [`Route::Fft`].
    Sinc,
    /// FFT path fed as two consecutive pieces.
    Gapless,
    /// FFT path with a reset and pre-roll at 1 s.
    Seek,
}

impl Route {
    /// Parses the command name.
    pub fn parse(name: &str) -> Option<Route> {
        Some(match name {
            "fft" => Route::Fft,
            "sinc" => Route::Sinc,
            "gapless" => Route::Gapless,
            "seek" => Route::Seek,
            _ => return None,
        })
    }
}

/// A failed render or file.
#[derive(Debug, Error)]
pub enum Error {
    /// The engine rejected the file or the rate.
    #[error(transparent)]
    Engine(#[from] dsdamp_engine::Error),
    /// The WAV header or the samples could not be used.
    #[error("{0}")]
    Message(String),
    /// Reading or writing a file failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Reads `input`, renders `route` and writes a 32-bit float WAV at 48 kHz.
pub fn process_file(route: Route, input: &Path, output: &Path) -> Result<(), Error> {
    let (pcm, channels, rate) = decode(input)?;
    let out = render(route, &pcm, channels, rate)?;
    wav::write(output, &out, channels, DEVICE_RATE)?;
    Ok(())
}

/// Reads `input` and writes what the engine's source delivers, at its own rate and not
/// resampled: the DSD-to-PCM conversion alone, for any DSD rate.
pub fn decode_file(input: &Path, output: &Path) -> Result<(), Error> {
    let (pcm, channels, rate) = decode(input)?;
    wav::write(output, &pcm, channels, rate)?;
    Ok(())
}

fn decode(input: &Path) -> Result<(Vec<f32>, usize, u32), Error> {
    let mut src = source::open(input)?;
    let rate = src.info().rate;
    let channels = usize::from(src.info().channels);
    let mut pcm = Vec::new();
    while src.read(&mut pcm)? > 0 {}
    Ok((pcm, channels, rate))
}

/// Resamples interleaved `pcm` (`channels` at `rate`) and returns interleaved 48 kHz audio.
pub fn render(route: Route, pcm: &[f32], channels: usize, rate: u32) -> Result<Vec<f32>, Error> {
    let mid = to_44100(pcm, channels, rate)?;
    match route {
        Route::Fft => resample(&mid, channels, MID_RATE, DEVICE_RATE, ResamplerKind::Fft),
        Route::Sinc => sinc(&mid, channels),
        Route::Gapless => gapless(&mid, channels),
        Route::Seek => seek(&mid, channels),
    }
}

/// Maximum absolute sample difference, and the two frame counts.
pub fn max_abs_diff(a: &Path, b: &Path) -> Result<(f32, usize, usize), Error> {
    let (left, lc, lr) = wav::read(a)?;
    let (right, rc, rr) = wav::read(b)?;
    if lc != rc || lr != rr {
        return Err(Error::Message(format!("format differs: {lc} ch at {lr} Hz against {rc} ch at {rr} Hz")));
    }
    let frames_a = left.len() / lc;
    let frames_b = right.len() / rc;
    let n = left.len().min(right.len());
    let mut max = 0.0f32;
    for (x, y) in left[..n].iter().zip(&right[..n]) {
        max = max.max((x - y).abs());
    }
    Ok((max, frames_a, frames_b))
}

fn to_44100(pcm: &[f32], channels: usize, rate: u32) -> Result<Vec<f32>, Error> {
    if rate != DECODED_RATE {
        return Err(Error::Message(format!("expected {DECODED_RATE} Hz from the decoder, got {rate} Hz")));
    }
    resample(pcm, channels, DECODED_RATE, MID_RATE, ResamplerKind::Fft)
}

fn resample(
    pcm: &[f32],
    channels: usize,
    from: u32,
    to: u32,
    expect: ResamplerKind,
) -> Result<Vec<f32>, Error> {
    let mut resampler = Resampler32::new(from, to, channels)?;
    if resampler.kind() != expect {
        return Err(Error::Message(format!(
            "resampler {from} Hz to {to} Hz selected {:?}, expected {expect:?}",
            resampler.kind()
        )));
    }
    let mut out = Vec::new();
    push_all(&mut resampler, pcm, &mut out, CHUNK)?;
    resampler.finish(&mut out)?;
    Ok(out)
}

fn sinc(mid: &[f32], channels: usize) -> Result<Vec<f32>, Error> {
    // Same samples and the same rates as the FFT path. `new` would select FFT for this pair.
    let mut resampler = Resampler32::with_kind(MID_RATE, DEVICE_RATE, channels, ResamplerKind::Sinc)?;
    let mut out = Vec::new();
    push_all(&mut resampler, mid, &mut out, CHUNK)?;
    resampler.finish(&mut out)?;
    Ok(out)
}

fn gapless(mid: &[f32], channels: usize) -> Result<Vec<f32>, Error> {
    let Some(at) = boundary(mid, channels) else {
        return resample(mid, channels, MID_RATE, DEVICE_RATE, ResamplerKind::Fft);
    };
    let mut resampler = Resampler32::new(MID_RATE, DEVICE_RATE, channels)?;
    if resampler.kind() != ResamplerKind::Fft {
        return Err(Error::Message("gapless path did not select the FFT resampler".to_owned()));
    }
    let mut out = Vec::new();
    let (head, tail) = mid.split_at(at * channels);
    push_all(&mut resampler, head, &mut out, CHUNK)?;
    // A different chunk size, so a seam cannot hide on a chunk boundary.
    push_all(&mut resampler, tail, &mut out, 1500)?;
    resampler.finish(&mut out)?;
    Ok(out)
}

fn seek(mid: &[f32], channels: usize) -> Result<Vec<f32>, Error> {
    let Some(at) = boundary(mid, channels) else {
        return resample(mid, channels, MID_RATE, DEVICE_RATE, ResamplerKind::Fft);
    };
    let preroll = Resampler32::new(MID_RATE, DEVICE_RATE, channels)?.preroll_frames();
    if preroll >= at {
        return resample(mid, channels, MID_RATE, DEVICE_RATE, ResamplerKind::Fft);
    }
    let full = resample(mid, channels, MID_RATE, DEVICE_RATE, ResamplerKind::Fft)?;
    let mut resampler = Resampler32::new(MID_RATE, DEVICE_RATE, channels)?;
    resampler.reset_with_preroll(preroll as u64);
    let mut after = Vec::new();
    push_all(&mut resampler, &mid[(at - preroll) * channels..], &mut after, CHUNK)?;
    resampler.finish(&mut after)?;
    let target_out = (at as f64 * f64::from(DEVICE_RATE) / f64::from(MID_RATE)).round() as usize;
    let mut out = Vec::new();
    out.extend_from_slice(&full[..target_out.min(full.len())]);
    out.extend_from_slice(&after);
    Ok(out)
}

/// Frame index of the 1 s boundary, when the stream is long enough to hold it.
fn boundary(mid: &[f32], channels: usize) -> Option<usize> {
    if channels == 0 || mid.len() % channels != 0 {
        return None;
    }
    let frames = mid.len() / channels;
    let at = (MID_RATE * BOUNDARY_S) as usize;
    (frames >= (MID_RATE * MIN_SECONDS) as usize && at < frames).then_some(at)
}

fn push_all(
    resampler: &mut Resampler32,
    input: &[f32],
    out: &mut Vec<f32>,
    chunk: usize,
) -> Result<(), Error> {
    let step = chunk.saturating_mul(resampler.channels()).max(resampler.channels());
    for piece in input.chunks(step) {
        resampler.push(piece, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, frames: usize, hz: f32) -> Vec<f32> {
        (0..frames).map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin() * 0.5).collect()
    }

    #[test]
    fn fft_keeps_the_duration() {
        let frames = DECODED_RATE as usize; // 1 s: shorter than the boundary, still a full resample
        let out = render(Route::Fft, &sine(DECODED_RATE, frames, 1000.0), 1, DECODED_RATE).unwrap();
        let want = (frames as f64 * f64::from(DEVICE_RATE) / f64::from(DECODED_RATE)).round() as usize;
        assert_eq!(out.len(), want);
    }

    #[test]
    fn sinc_selects_the_fallback_and_stays_near_the_fft_length() {
        let frames = DECODED_RATE as usize * 3;
        let fft = render(Route::Fft, &sine(DECODED_RATE, frames, 1000.0), 1, DECODED_RATE).unwrap();
        let sinc = render(Route::Sinc, &sine(DECODED_RATE, frames, 1000.0), 1, DECODED_RATE).unwrap();
        let slack = (fft.len() as isize - sinc.len() as isize).unsigned_abs();
        assert!(slack < 20, "length delta {slack}");
        assert!(sinc.iter().any(|s| s.abs() > 0.1));
    }

    #[test]
    fn gapless_matches_the_fft_path_exactly() {
        let pcm = sine(DECODED_RATE, DECODED_RATE as usize * 3, 1000.0);
        let fft = render(Route::Fft, &pcm, 1, DECODED_RATE).unwrap();
        let gap = render(Route::Gapless, &pcm, 1, DECODED_RATE).unwrap();
        assert_eq!(gap, fft);
    }

    #[test]
    fn seek_stays_within_the_engine_bound() {
        let pcm = sine(DECODED_RATE, DECODED_RATE as usize * 3, 1000.0);
        let fft = render(Route::Fft, &pcm, 1, DECODED_RATE).unwrap();
        let sought = render(Route::Seek, &pcm, 1, DECODED_RATE).unwrap();
        let n = fft.len().min(sought.len());
        let max = fft[..n].iter().zip(&sought[..n]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!((fft.len() as isize - sought.len() as isize).abs() <= 1, "{} vs {}", fft.len(), sought.len());
        assert!(max < 0.005, "seek max abs diff {max}");
        // The landing is not the straight path's tail copied by accident: pre-roll is in use.
        let preroll = Resampler32::new(MID_RATE, DEVICE_RATE, 1).unwrap().preroll_frames();
        assert!(preroll < MID_RATE as usize && preroll > 0);
    }

    #[test]
    fn a_short_file_still_renders() {
        let pcm = sine(DECODED_RATE, DECODED_RATE as usize / 2, 440.0);
        assert!(!render(Route::Seek, &pcm, 1, DECODED_RATE).unwrap().is_empty());
        assert!(render(Route::Fft, &pcm, 1, 44_100).is_err());
    }

    #[test]
    fn wav_roundtrip_and_max_diff() {
        let dir = std::env::temp_dir().join(format!("dsdamp-quality-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        let samples = vec![0.0, 0.25, -0.5, 1.0];
        wav::write(&path, &samples, 2, DEVICE_RATE).unwrap();
        let (back, ch, rate) = wav::read(&path).unwrap();
        assert_eq!((ch, rate), (2, DEVICE_RATE));
        assert_eq!(back, samples);
        let other = dir.join("other.wav");
        let mut changed = samples.clone();
        changed[2] = -0.25;
        wav::write(&other, &changed, 2, DEVICE_RATE).unwrap();
        let (max, fa, fb) = max_abs_diff(&path, &other).unwrap();
        assert_eq!((fa, fb), (2, 2));
        assert!((max - 0.25).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(dir);
    }
}
