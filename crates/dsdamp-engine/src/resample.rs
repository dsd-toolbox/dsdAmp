//! Sample-rate conversion for output devices that do not take the track's rate.
//!
//! Standard rate pairs whose reduced ratio fits in a bounded FFT block use rubato's synchronous
//! FFT resampler (fixed input chunk). Odd or co-prime rate ratios (for example an untrusted file
//! header claiming 44,101 Hz against a 48,000 Hz device) would otherwise make the FFT block,
//! latency and memory grow with `rate / gcd(in, out)`, so they fall back to rubato's windowed
//! sinc resampler. Extreme rate ratios and invalid channel counts are refused with an error.
//!
//! Both backends hold the audio back by the filter delay and return the exact number of frames
//! the ratio gives, so a track keeps its length.

use crate::error::{Error, Result};
use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Async, Fft, FixedAsync, FixedSync, Indexing, Resampler, SincInterpolationParameters,
    SincInterpolationType, WindowFunction,
};

/// Input frames per chunk.
const CHUNK: usize = 1024;
/// Target sub-chunk size that `Fft::new` uses to pick `sub_chunks`.
const FFT_TARGET_SUBCHUNK: usize = 256;
/// Largest FFT block size (input or output frames) allowed for the synchronous FFT backend.
/// Covers every standard PCM pair up to 44.1 to 384 kHz (147:1280 -> 294:2560) while bounding
/// FFT memory and filter delay; larger reduced ratios fall back to the sinc resampler.
const MAX_FFT_SIZE: usize = 4096;
/// Largest supported rate ratio in either direction (`from / to` or `to / from`).
/// Prevents excessive buffer allocation when upsampling and guarantees every chunk produces
/// output frames when downsampling.
const MAX_RATIO: u64 = 64;
/// Maximum channel count accepted by a single resampler instance.
const MAX_CHANNELS: usize = 32;
/// Windowed sinc filter length for the fallback resampler.
const SINC_LEN: usize = 256;
/// Oversampling factor for the fallback sinc resampler.
const SINC_OVERSAMPLING: usize = 128;

/// Which rubato backend a [`Resampler32`] uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResamplerKind {
    /// Synchronous FFT resampler (small reduced rate ratio).
    Fft,
    /// Asynchronous windowed-sinc resampler (large or co-prime reduced rate ratio).
    Sinc,
}

/// Converts interleaved `f32` audio from one rate to another.
pub struct Resampler32 {
    inner: Box<dyn Resampler<f32>>,
    kind: ResamplerKind,
    channels: usize,
    /// Input frames not yet resampled (less than one chunk), interleaved.
    pending: Vec<f32>,
    /// One chunk of output, interleaved.
    out: Vec<f32>,
    /// Output frames still to drop: the filter delay.
    skip: usize,
    in_frames: u64,
    out_frames: u64,
    ratio: f64,
}

impl std::fmt::Debug for Resampler32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resampler32")
            .field("kind", &self.kind)
            .field("channels", &self.channels)
            .field("ratio", &self.ratio)
            .finish()
    }
}

fn err(e: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("resampling: {e}"))
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Reduced `(in, out)` rate pair if the resulting `Fft::new` block sizes stay within
/// [`MAX_FFT_SIZE`]. Passing the reduced pair to `Fft::new` gives the identical FFT plan while
/// avoiding integer multiplication overflow on large rates.
fn fft_reduced_rates(from: u32, to: u32) -> Option<(usize, usize)> {
    let g = gcd(from, to);
    let min_in = usize::try_from(from / g).ok()?;
    let min_out = usize::try_from(to / g).ok()?;
    if min_in > MAX_FFT_SIZE || min_out > MAX_FFT_SIZE {
        return None;
    }
    let fft_chunks = FFT_TARGET_SUBCHUNK.div_ceil(min_in).max(1);
    let fft_in = fft_chunks.checked_mul(min_in)?;
    let fft_out = fft_chunks.checked_mul(min_out)?;
    (fft_in <= MAX_FFT_SIZE && fft_out <= MAX_FFT_SIZE).then_some((min_in, min_out))
}

impl Resampler32 {
    /// A resampler from `from` to `to` frames per second.
    ///
    /// Uses the FFT backend when the reduced ratio fits within the bounded FFT block size, and
    /// falls back to the windowed-sinc backend for odd or co-prime ratios. Rejects zero rates,
    /// invalid channel counts and ratios beyond 64:1.
    pub fn new(from: u32, to: u32, channels: usize) -> Result<Resampler32> {
        if from == 0 || to == 0 {
            return Err(Error::Unsupported(format!("resampling: invalid sample rate ({from} to {to} Hz)")));
        }
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(Error::Unsupported(format!(
                "resampling: unsupported channel count {channels} (expected 1..={MAX_CHANNELS})"
            )));
        }
        let (f64_from, f64_to) = (u64::from(from), u64::from(to));
        if f64_from > f64_to.saturating_mul(MAX_RATIO) || f64_to > f64_from.saturating_mul(MAX_RATIO) {
            return Err(Error::Unsupported(format!(
                "resampling: rate ratio {from} to {to} Hz exceeds {MAX_RATIO}:1 limit"
            )));
        }
        let ratio = f64::from(to) / f64::from(from);
        let (inner, kind): (Box<dyn Resampler<f32>>, ResamplerKind) =
            if let Some((min_in, min_out)) = fft_reduced_rates(from, to) {
                let fft = Fft::<f32>::new(min_in, min_out, CHUNK, channels, FixedSync::Input).map_err(err)?;
                (Box::new(fft), ResamplerKind::Fft)
            } else {
                let params = SincInterpolationParameters {
                    sinc_len: SINC_LEN,
                    f_cutoff: None,
                    interpolation: SincInterpolationType::Cubic,
                    oversampling_factor: SINC_OVERSAMPLING,
                    window: WindowFunction::BlackmanHarris2,
                };
                let sinc = Async::<f32>::new_sinc(ratio, 1.0, &params, CHUNK, channels, FixedAsync::Input)
                    .map_err(err)?;
                (Box::new(sinc), ResamplerKind::Sinc)
            };
        let skip = inner.output_delay();
        let out_samples = inner
            .output_frames_max()
            .checked_mul(channels)
            .ok_or_else(|| Error::Unsupported("resampling: output buffer size overflow".to_owned()))?;
        let out = vec![0.0; out_samples];
        Ok(Resampler32 {
            inner,
            kind,
            channels,
            pending: Vec::new(),
            out,
            skip,
            in_frames: 0,
            out_frames: 0,
            ratio,
        })
    }

    /// Which rubato backend was selected for this rate pair.
    pub fn kind(&self) -> ResamplerKind {
        self.kind
    }

    /// The filter delay, in output frames.
    pub fn output_delay(&self) -> usize {
        self.inner.output_delay()
    }

    /// Resamples one buffer, `chunk` input frames (`partial` of them real, if given) starting
    /// at `pending`, and appends the output to `sink` without the delay and the excess.
    fn run(&mut self, partial: Option<usize>, limit: u64, sink: &mut Vec<f32>) -> Result<()> {
        let ch = self.channels;
        let need = self.inner.input_frames_next();
        self.pending.resize(need * ch, 0.0);
        let input = InterleavedSlice::new(&self.pending, ch, need).map_err(err)?;
        let frames_out = self.out.len() / ch;
        let mut output = InterleavedSlice::new_mut(&mut self.out, ch, frames_out).map_err(err)?;
        let indexing =
            Indexing { input_offset: 0, output_offset: 0, active_channels_mask: None, partial_len: partial };
        let (_, produced) =
            self.inner.process_into_buffer(&input, &mut output, Some(&indexing)).map_err(err)?;
        let drop = self.skip.min(produced);
        self.skip -= drop;
        let room = limit.saturating_sub(self.out_frames);
        let keep = usize::try_from(room).unwrap_or(usize::MAX).min(produced - drop);
        sink.extend_from_slice(&self.out[drop * ch..(drop + keep) * ch]);
        self.out_frames += keep as u64;
        Ok(())
    }

    /// Resamples `input` (interleaved) and appends what is ready to `sink`.
    pub fn push(&mut self, input: &[f32], sink: &mut Vec<f32>) -> Result<()> {
        if input.len() % self.channels != 0 {
            return Err(Error::Unsupported(format!(
                "resampling: input length {} is not a multiple of {} channels",
                input.len(),
                self.channels
            )));
        }
        self.in_frames += (input.len() / self.channels) as u64;
        let mut rest = input;
        loop {
            let need = self.inner.input_frames_next() * self.channels;
            let have = self.pending.len();
            let take = (need - have).min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() < need {
                return Ok(());
            }
            self.run(None, u64::MAX, sink)?;
            self.pending.clear();
        }
    }

    /// Resamples what is left and appends it to `sink`; the total is the input length times
    /// the ratio, rounded.
    pub fn finish(&mut self, sink: &mut Vec<f32>) -> Result<()> {
        let total = (self.in_frames as f64 * self.ratio).round() as u64;
        let mut last = Some(self.pending.len() / self.channels);
        while self.out_frames < total {
            let before_skip = self.skip;
            let before_out = self.out_frames;
            self.run(last.take(), total, sink)?;
            self.pending.clear();
            if self.skip == before_skip && self.out_frames == before_out {
                return Err(Error::Unsupported("resampling: resampler made no progress".to_owned()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, frames: usize, hz: f32) -> Vec<f32> {
        (0..frames).map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin() * 0.5).collect()
    }

    #[test]
    fn keeps_the_length_and_the_tone() {
        let mut r = Resampler32::new(88_200, 48_000, 1).unwrap();
        assert_eq!(r.kind(), ResamplerKind::Fft);
        let input = sine(88_200, 88_200, 1000.0);
        let mut out = Vec::new();
        for part in input.chunks(3000) {
            r.push(part, &mut out).unwrap();
        }
        r.finish(&mut out).unwrap();
        assert_eq!(out.len(), 48_000);
        let want = sine(48_000, 48_000, 1000.0);
        // Compare in the middle, where neither the start nor the end matter.
        let err: f32 = (4000..44_000).map(|i| (out[i] - want[i]).abs()).fold(0.0, f32::max);
        assert!(err < 0.01, "max error {err}");
    }

    #[test]
    fn upsamples_stereo() {
        let mut r = Resampler32::new(44_100, 48_000, 2).unwrap();
        assert_eq!(r.kind(), ResamplerKind::Fft);
        let mut input = Vec::new();
        for s in sine(44_100, 10_000, 500.0) {
            input.extend_from_slice(&[s, -s]);
        }
        let mut out = Vec::new();
        r.push(&input, &mut out).unwrap();
        r.finish(&mut out).unwrap();
        assert_eq!(out.len() / 2, (10_000.0f64 * 48_000.0 / 44_100.0).round() as usize);
        assert!(out.chunks_exact(2).all(|f| (f[0] + f[1]).abs() < 1e-4));
    }

    #[test]
    fn a_clip_shorter_than_the_filter_delay_keeps_its_length() {
        for frames in [0usize, 1, 100, 1500] {
            let mut r = Resampler32::new(44_100, 192_000, 1).unwrap();
            assert_eq!(r.kind(), ResamplerKind::Fft);
            let mut out = Vec::new();
            r.push(&sine(44_100, frames, 440.0), &mut out).unwrap();
            r.finish(&mut out).unwrap();
            assert_eq!(out.len(), (frames as f64 * 192_000.0 / 44_100.0).round() as usize, "{frames} frames");
        }
    }

    #[test]
    fn frame_counts_are_exact_across_rates_and_block_sizes() {
        // 44.1 to 48 kHz is 147:160, so a 1024-frame chunk gives a varying output count.
        for (from, to) in [
            (44_100, 48_000),
            (48_000, 44_100),
            (96_000, 48_000),
            (32_000, 48_000),
            (37_000, 48_000),
            (88_200, 44_100),
        ] {
            for block in [1usize, 777, 4096] {
                let frames = 20_000usize;
                let mut r = Resampler32::new(from, to, 1).unwrap();
                let input = sine(from, frames, 300.0);
                let mut out = Vec::new();
                for part in input.chunks(block) {
                    r.push(part, &mut out).unwrap();
                }
                r.finish(&mut out).unwrap();
                let want = (frames as f64 * f64::from(to) / f64::from(from)).round() as usize;
                assert_eq!(out.len(), want, "{from} to {to}, blocks of {block}");
            }
        }
    }

    #[test]
    fn coprime_rate_falls_back_to_sinc_with_bounded_delay_and_accurate_tone() {
        // 44,101 and 48,000 are co-prime (gcd = 1): FFT would need a 48,000-frame block and a
        // 24,000-frame delay; the sinc fallback keeps the delay tiny and preserves the tone.
        for (from, to) in [(44_101, 48_000), (48_000, 44_101)] {
            let mut r = Resampler32::new(from, to, 1).unwrap();
            assert_eq!(r.kind(), ResamplerKind::Sinc);
            assert!(r.output_delay() <= 256, "unexpected delay {} for {from} -> {to}", r.output_delay());
            let input = sine(from, from as usize, 1000.0);
            let mut out = Vec::new();
            for part in input.chunks(1337) {
                r.push(part, &mut out).unwrap();
            }
            r.finish(&mut out).unwrap();
            assert_eq!(out.len(), to as usize);
            let want = |phase: f64| -> f32 {
                (4000..40_000)
                    .map(|i| {
                        let t = (i as f64 + phase) / f64::from(to);
                        let expected = (std::f64::consts::TAU * 1000.0 * t).sin() as f32 * 0.5;
                        (out[i] - expected).abs()
                    })
                    .fold(0.0, f32::max)
            };
            // `Async::output_delay` is truncated to whole frames, leaving up to ~1 sample of
            // constant sub-sample group delay; accounting for that constant offset verifies the
            // waveform itself is accurate.
            let best_err = (-20..=20).map(|step| want(f64::from(step) * 0.1)).fold(f32::INFINITY, f32::min);
            assert!(best_err < 0.005, "max error {best_err} for {from} -> {to}");
        }
    }

    #[test]
    fn untrusted_header_rates_and_channels_are_bounded_or_rejected() {
        // Invalid zero rates, invalid channel counts and ratios above 64:1 must return Err.
        for (from, to, ch) in [
            (0, 48_000, 2),
            (48_000, 0, 2),
            (44_100, 48_000, 0),
            (44_100, 48_000, MAX_CHANNELS + 1),
            (1, 48_000, 2),
            (48_000, 1, 2),
            (1_000, 65_000, 1),
            (65_000, 1_000, 1),
            (u32::MAX, 48_000, 2),
            (48_000, u32::MAX, 2),
        ] {
            assert!(Resampler32::new(from, to, ch).is_err(), "expected error for ({from}, {to}, {ch})");
        }

        // Ratios at the 64:1 boundary and huge near-equal primes succeed with bounded delay.
        for (from, to) in [
            (1_000, 64_000),
            (64_000, 1_000),
            (44_101, 48_001),
            (u32::MAX - 1, u32::MAX),
            (u32::MAX, u32::MAX),
        ] {
            let mut r = Resampler32::new(from, to, 2).unwrap();
            assert!(r.output_delay() <= 8192, "delay {} for {from} -> {to}", r.output_delay());
            let frames = 200usize;
            let input = vec![0.25f32; frames * 2];
            let mut out = Vec::new();
            r.push(&input, &mut out).unwrap();
            r.finish(&mut out).unwrap();
            let want = (frames as f64 * f64::from(to) / f64::from(from)).round() as usize;
            assert_eq!(out.len(), want * 2, "{from} -> {to}");
        }
    }
}
