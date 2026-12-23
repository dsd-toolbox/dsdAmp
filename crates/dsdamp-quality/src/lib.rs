//! Turns a generated DSF or WAV into the PCM the resampler paths produce, so dsd-measure can
//! score them.
//!
//! Every path decodes with the engine (DSD64 becomes 88.2 kHz) and then resamples 88.2 kHz to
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
//! - [`Route::Odd`]: 44,100 Hz to 48,001 Hz. The two rates are co-prime, so [`Resampler32::new`]
//!   selects the windowed sinc as playback does for a 44,101 Hz file on a 48,000 Hz device. The odd
//!   rate is on the output side because dsd-measure reads any output rate from the WAV header: the
//!   samples stay the ones the FFT path gets, with no relabelled rate and no extra resample.
//! - [`Route::OddGapless`]: the odd path, pushed as two pieces split at 1 s.
//! - [`Route::OddSeek`]: the odd path with a reset and pre-roll at 0.6 s, before dsd-measure's
//!   first analysis window. A co-prime ratio has no whole output frame at the pre-roll's start, so
//!   playback after a seek sits less than one output frame off the unseeked timeline. In a splice
//!   that is a phase step the listener never hears next to the old audio; keeping it out of the
//!   window measures the landed audio itself.
//!
//! [`response`] measures the gain of one resampler across the treble. The gate's profile has no
//! frequency response, so this is a report beside the gate, not part of it.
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
/// Device rate co-prime with [`MID_RATE`], so the engine falls back to the windowed sinc.
const ODD_RATE: u32 = 48_001;
/// Split and seek point, in seconds of the 44.1 kHz stream. Inside dsd-measure's first analysis window.
const BOUNDARY_S: u32 = 1;
/// Seek point of the odd path, in tenths of a second: ahead of dsd-measure's first analysis window.
const ODD_SEEK_TENTHS: u32 = 6;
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
    /// 44,100 Hz to 48,001 Hz, where the engine itself selects the windowed sinc.
    Odd,
    /// Odd path fed as two consecutive pieces.
    OddGapless,
    /// Odd path with a reset and pre-roll at 0.6 s.
    OddSeek,
}

impl Route {
    /// Parses the command name.
    pub fn parse(name: &str) -> Option<Route> {
        Some(match name {
            "fft" => Route::Fft,
            "sinc" => Route::Sinc,
            "gapless" => Route::Gapless,
            "seek" => Route::Seek,
            "odd" => Route::Odd,
            "odd-gapless" => Route::OddGapless,
            "odd-seek" => Route::OddSeek,
            _ => return None,
        })
    }

    /// The rate the path writes.
    pub fn device_rate(self) -> u32 {
        match self {
            Route::Fft | Route::Sinc | Route::Gapless | Route::Seek => DEVICE_RATE,
            Route::Odd | Route::OddGapless | Route::OddSeek => ODD_RATE,
        }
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

/// Reads `input`, renders `route` and writes a 32-bit float WAV at
/// [`Route::device_rate`].
pub fn process_file(route: Route, input: &Path, output: &Path) -> Result<(), Error> {
    let mut src = source::open(input)?;
    let rate = src.info().rate;
    let channels = usize::from(src.info().channels);
    let mut pcm = Vec::new();
    loop {
        let n = src.read(&mut pcm)?;
        if n == 0 {
            break;
        }
    }
    let out = render(route, &pcm, channels, rate)?;
    wav::write(output, &out, channels, route.device_rate())?;
    Ok(())
}

/// Resamples interleaved `pcm` (`channels` at `rate`) and returns interleaved audio at
/// [`Route::device_rate`].
pub fn render(route: Route, pcm: &[f32], channels: usize, rate: u32) -> Result<Vec<f32>, Error> {
    let mid = to_44100(pcm, channels, rate)?;
    match route {
        Route::Fft => resample(&mid, channels, MID_RATE, DEVICE_RATE, ResamplerKind::Fft),
        Route::Sinc => sinc(&mid, channels),
        Route::Gapless => gapless(&mid, channels, DEVICE_RATE, ResamplerKind::Fft),
        Route::Seek => {
            seek(&mid, channels, (MID_RATE * BOUNDARY_S) as usize, DEVICE_RATE, ResamplerKind::Fft)
        }
        Route::Odd => resample(&mid, channels, MID_RATE, ODD_RATE, ResamplerKind::Sinc),
        Route::OddGapless => gapless(&mid, channels, ODD_RATE, ResamplerKind::Sinc),
        Route::OddSeek => {
            seek(&mid, channels, (MID_RATE * ODD_SEEK_TENTHS / 10) as usize, ODD_RATE, ResamplerKind::Sinc)
        }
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

fn gapless(mid: &[f32], channels: usize, to: u32, kind: ResamplerKind) -> Result<Vec<f32>, Error> {
    let at = (MID_RATE * BOUNDARY_S) as usize;
    if !splits(mid, channels) {
        return resample(mid, channels, MID_RATE, to, kind);
    }
    let mut resampler = Resampler32::new(MID_RATE, to, channels)?;
    if resampler.kind() != kind {
        return Err(Error::Message(format!("gapless path did not select {kind:?}")));
    }
    let mut out = Vec::new();
    let (head, tail) = mid.split_at(at * channels);
    push_all(&mut resampler, head, &mut out, CHUNK)?;
    // A different chunk size, so a seam cannot hide on a chunk boundary.
    push_all(&mut resampler, tail, &mut out, 1500)?;
    resampler.finish(&mut out)?;
    Ok(out)
}

/// Seeks to input frame `at` and splices the landed audio onto the unseeked timeline.
fn seek(mid: &[f32], channels: usize, at: usize, to: u32, kind: ResamplerKind) -> Result<Vec<f32>, Error> {
    let full = resample(mid, channels, MID_RATE, to, kind)?;
    let mut resampler = Resampler32::new(MID_RATE, to, channels)?;
    let preroll = resampler.preroll_frames();
    if !splits(mid, channels) || preroll >= at {
        return Ok(full);
    }
    resampler.reset_with_preroll(preroll as u64);
    let mut after = Vec::new();
    push_all(&mut resampler, &mid[(at - preroll) * channels..], &mut after, CHUNK)?;
    resampler.finish(&mut after)?;
    let target_out = (at as f64 * f64::from(to) / f64::from(MID_RATE)).round() as usize;
    let mut out = Vec::new();
    out.extend_from_slice(&full[..(target_out * channels).min(full.len())]);
    out.extend_from_slice(&after);
    Ok(out)
}

/// Gain in dB of the resampler the engine selects from `from` to `to` Hz, for one half-scale
/// sine per entry of `tones` (Hz, below both Nyquist frequencies).
pub fn response(from: u32, to: u32, tones: &[f64]) -> Result<(ResamplerKind, Vec<f64>), Error> {
    let kind = Resampler32::new(from, to, 1)?.kind();
    let mut gains = Vec::with_capacity(tones.len());
    for &hz in tones {
        let step = std::f64::consts::TAU * hz / f64::from(from);
        let input: Vec<f32> = (0..from).map(|i| (0.5 * (step * f64::from(i)).sin()) as f32).collect();
        // The resampler is not flushed: only the settled middle is read.
        let mut out = Vec::new();
        push_all(&mut Resampler32::new(from, to, 1)?, &input, &mut out, CHUNK)?;
        let middle = &out[out.len() / 5..out.len() * 4 / 5];
        gains.push(20.0 * (amplitude(middle, hz, f64::from(to)) / 0.5).log10());
    }
    Ok((kind, gains))
}

/// Amplitude of the `hz` component of `x`, through a Hann window.
fn amplitude(x: &[f32], hz: f64, rate: f64) -> f64 {
    let (mut re, mut im, mut sum) = (0.0, 0.0, 0.0);
    for (i, s) in x.iter().enumerate() {
        let window = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / x.len() as f64).cos();
        let phase = std::f64::consts::TAU * hz * i as f64 / rate;
        re += window * f64::from(*s) * phase.cos();
        im += window * f64::from(*s) * phase.sin();
        sum += window;
    }
    2.0 * re.hypot(im) / sum
}

/// Whether the stream holds whole frames and is long enough for a split or a seek.
fn splits(mid: &[f32], channels: usize) -> bool {
    channels != 0 && mid.len() % channels == 0 && mid.len() / channels >= (MID_RATE * MIN_SECONDS) as usize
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

    // The phase is `f64`: in `f32` its rounding is louder than what the resampler adds.
    fn sine(rate: u32, frames: usize, hz: f64) -> Vec<f32> {
        let step = std::f64::consts::TAU * hz / f64::from(rate);
        (0..frames).map(|i| (0.5 * (step * i as f64).sin()) as f32).collect()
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
    fn the_odd_rate_selects_the_sinc_and_joins_exactly() {
        assert_eq!(Resampler32::new(MID_RATE, ODD_RATE, 1).unwrap().kind(), ResamplerKind::Sinc);
        let pcm = sine(DECODED_RATE, DECODED_RATE as usize * 3, 1000.0);
        let odd = render(Route::Odd, &pcm, 1, DECODED_RATE).unwrap();
        assert_eq!(odd.len(), ODD_RATE as usize * 3);
        assert_eq!(render(Route::OddGapless, &pcm, 1, DECODED_RATE).unwrap(), odd);
    }

    #[test]
    fn an_odd_rate_seek_lands_clean_within_one_frame_of_the_timeline() {
        let hz = 1000.0;
        let pcm = sine(DECODED_RATE, DECODED_RATE as usize * 3, hz);
        let odd = render(Route::Odd, &pcm, 1, DECODED_RATE).unwrap();
        let sought = render(Route::OddSeek, &pcm, 1, DECODED_RATE).unwrap();
        assert!(odd.len().abs_diff(sought.len()) <= 1, "{} vs {}", odd.len(), sought.len());
        let at = (f64::from(ODD_RATE) * f64::from(ODD_SEEK_TENTHS) / 10.0).round() as usize;
        assert_ne!(odd[at..at + 100], sought[at..at + 100], "the seek did not run");
        // Fit the settled tone, then hold the first landed frames to that fit.
        let step = std::f64::consts::TAU * hz / f64::from(ODD_RATE);
        let phase = |x: &[f32]| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, s) in x.iter().enumerate().skip(at + 4800).take(48_001) {
                re += f64::from(*s) * (step * i as f64).cos();
                im += f64::from(*s) * (step * i as f64).sin();
            }
            re.atan2(im)
        };
        let shift = (phase(&sought) - phase(&odd)) / step;
        assert!(shift.abs() < 1.0, "landed {shift} frames off");
        let fit = phase(&sought);
        for (i, got) in sought.iter().enumerate().skip(at).take(4800) {
            let want = 0.5 * (step * i as f64 + fit).sin();
            assert!((f64::from(*got) - want).abs() < 1e-6, "frame {i}: {got} vs {want}");
        }
    }

    #[test]
    fn response_reads_a_flat_passband() {
        let (kind, gains) = response(44_100, 48_000, &[1000.0, 20_000.0]).unwrap();
        assert_eq!(kind, ResamplerKind::Fft);
        assert!(gains.iter().all(|g| g.abs() < 0.01), "{gains:?}");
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
