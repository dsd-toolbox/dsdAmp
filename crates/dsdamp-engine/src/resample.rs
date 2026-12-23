//! Sample-rate conversion for output devices that do not take the track's rate.
//!
//! Standard rate pairs whose reduced ratio fits in a bounded FFT block use rubato's synchronous
//! FFT resampler (fixed input chunk). Odd or co-prime rate ratios (for example an untrusted file
//! header claiming 44,101 Hz against a 48,000 Hz device) would otherwise make the FFT block,
//! latency and memory grow with `rate / gcd(in, out)`, so they fall back to rubato's windowed
//! sinc resampler. Extreme rate ratios and invalid channel counts are refused with an error.
//!
//! Both backends hold the audio back by the filter delay and return the exact number of frames
//! the ratio gives, so a track keeps its length. That count is `input * out_rate / in_rate`,
//! rounded half away from zero in integer arithmetic. A stored `f64` ratio is not used: for
//! 95 frames at 12,800 Hz into 65,280 Hz the true length is 484.5, and `N * (out/in)` in `f64`
//! falls just short of the half and would round the other way.
//!
//! The sinc kernel is 256 taps. Accumulating that many products in `f32` leaves a full-scale
//! tone with a few decibels more harmonic distortion than the FFT backend. The coefficients and
//! the dot product therefore run in `f64`, and only the samples at the boundary are `f32`. The
//! window, the length and the phase-table interpolation stay as they are: a shorter kernel or a
//! wider window would move that distortion by weakening the stopband, which the delay bound
//! (8,192 frames at 64:1) does not allow a longer kernel to buy back.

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
    inner: Backend,
    kind: ResamplerKind,
    from: u32,
    to: u32,
    channels: usize,
    /// Input frames not yet resampled (less than one chunk), interleaved.
    pending: Vec<f32>,
    /// One chunk of output, interleaved.
    out: Vec<f32>,
    /// Output frames still to drop: the filter delay plus any seek pre-roll.
    skip: usize,
    /// Output frames belonging to seek pre-roll (excluded from [`Self::finish`] and
    /// [`Self::expected_output_frames`]).
    preroll_out: u64,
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

pub(crate) fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Output frames for `input_frames` at `from` Hz into `to` Hz, rounded half away from zero.
///
/// `from == 0` returns 0. The product uses `u128`, so a fuzzed `u64` frame count cannot wrap.
/// The result saturates at `u64::MAX`.
fn rounded_output_frames(from: u32, to: u32, input_frames: u64) -> u64 {
    if from == 0 {
        return 0;
    }
    let from = u128::from(from);
    let to = u128::from(to);
    let frames = u128::from(input_frames).saturating_mul(to).saturating_add(from / 2) / from;
    u64::try_from(frames).unwrap_or(u64::MAX)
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

/// The selected rubato resampler. The sinc arm keeps its own `f64` state.
enum Backend {
    Fft(Box<dyn Resampler<f32>>),
    Sinc(SincF64),
}

impl Backend {
    fn output_delay(&self) -> usize {
        match self {
            Backend::Fft(inner) => inner.output_delay(),
            Backend::Sinc(inner) => inner.output_delay(),
        }
    }

    fn output_frames_max(&self) -> usize {
        match self {
            Backend::Fft(inner) => inner.output_frames_max(),
            Backend::Sinc(inner) => inner.output_frames_max(),
        }
    }

    fn input_frames_next(&self) -> usize {
        match self {
            Backend::Fft(inner) => inner.input_frames_next(),
            Backend::Sinc(inner) => inner.input_frames_next(),
        }
    }

    fn reset(&mut self) {
        match self {
            Backend::Fft(inner) => inner.reset(),
            Backend::Sinc(inner) => inner.reset(),
        }
    }

    fn process(
        &mut self,
        pending: &[f32],
        out: &mut [f32],
        channels: usize,
        partial: Option<usize>,
    ) -> Result<usize> {
        match self {
            Backend::Fft(inner) => process_fft(inner.as_mut(), pending, out, channels, partial),
            Backend::Sinc(inner) => inner.process(pending, out, channels, partial),
        }
    }
}

/// Windowed sinc with `f64` coefficients and `f64` accumulation.
struct SincF64 {
    inner: Async<f64>,
    /// Interleaved input chunk. Allocated once, to the maximum input size.
    input: Vec<f64>,
    /// Interleaved output chunk. Allocated once, to the maximum output size.
    output: Vec<f64>,
}

impl SincF64 {
    fn new(ratio: f64, channels: usize) -> Result<SincF64> {
        let params = SincInterpolationParameters {
            sinc_len: SINC_LEN,
            f_cutoff: None,
            interpolation: SincInterpolationType::Cubic,
            oversampling_factor: SINC_OVERSAMPLING,
            window: WindowFunction::BlackmanHarris2,
        };
        let inner =
            Async::<f64>::new_sinc(ratio, 1.0, &params, CHUNK, channels, FixedAsync::Input).map_err(err)?;
        let input = vec![0.0; samples_for(inner.input_frames_max(), channels)?];
        let output = vec![0.0; samples_for(inner.output_frames_max(), channels)?];
        Ok(SincF64 { inner, input, output })
    }

    fn output_delay(&self) -> usize {
        self.inner.output_delay()
    }

    fn output_frames_max(&self) -> usize {
        self.inner.output_frames_max()
    }

    fn input_frames_next(&self) -> usize {
        self.inner.input_frames_next()
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn process(
        &mut self,
        pending: &[f32],
        out: &mut [f32],
        channels: usize,
        partial: Option<usize>,
    ) -> Result<usize> {
        let frames_in = self.inner.input_frames_next();
        let frames_out = self.inner.output_frames_next();
        let in_samples = samples_for(frames_in, channels)?;
        let out_samples = samples_for(frames_out, channels)?;
        if pending.len() < in_samples || out.len() < out_samples {
            return Err(Error::Unsupported(
                "resampling: sinc chunk does not fit the prepared buffers".to_owned(),
            ));
        }
        if self.input.len() < in_samples || self.output.len() < out_samples {
            return Err(Error::Unsupported("resampling: sinc scratch buffer is short".to_owned()));
        }
        for (dst, src) in self.input[..in_samples].iter_mut().zip(&pending[..in_samples]) {
            *dst = f64::from(*src);
        }
        let input = InterleavedSlice::new(&self.input[..in_samples], channels, frames_in).map_err(err)?;
        let mut produced_buf =
            InterleavedSlice::new_mut(&mut self.output[..out_samples], channels, frames_out).map_err(err)?;
        let indexing =
            Indexing { input_offset: 0, output_offset: 0, active_channels_mask: None, partial_len: partial };
        let (_, produced) =
            self.inner.process_into_buffer(&input, &mut produced_buf, Some(&indexing)).map_err(err)?;
        let written = samples_for(produced, channels)?;
        if written > out.len() || written > self.output.len() {
            return Err(Error::Unsupported("resampling: sinc wrote past the output buffer".to_owned()));
        }
        for (dst, src) in out[..written].iter_mut().zip(&self.output[..written]) {
            *dst = *src as f32;
        }
        Ok(produced)
    }
}

fn samples_for(frames: usize, channels: usize) -> Result<usize> {
    frames
        .checked_mul(channels)
        .ok_or_else(|| Error::Unsupported("resampling: buffer size overflow".to_owned()))
}

fn process_fft(
    inner: &mut dyn Resampler<f32>,
    pending: &[f32],
    out: &mut [f32],
    channels: usize,
    partial: Option<usize>,
) -> Result<usize> {
    let frames_in = inner.input_frames_next();
    let frames_out = out.len() / channels;
    let input = InterleavedSlice::new(pending, channels, frames_in).map_err(err)?;
    let mut output = InterleavedSlice::new_mut(out, channels, frames_out).map_err(err)?;
    let indexing =
        Indexing { input_offset: 0, output_offset: 0, active_channels_mask: None, partial_len: partial };
    let (_, produced) = inner.process_into_buffer(&input, &mut output, Some(&indexing)).map_err(err)?;
    Ok(produced)
}

impl Resampler32 {
    /// A resampler from `from` to `to` frames per second.
    ///
    /// Uses the FFT backend when the reduced ratio fits within the bounded FFT block size, and
    /// falls back to the windowed-sinc backend for odd or co-prime ratios. Rejects zero rates,
    /// invalid channel counts and ratios beyond 64:1.
    pub fn new(from: u32, to: u32, channels: usize) -> Result<Resampler32> {
        // A zero rate makes `gcd` return 0. Leave that for `with_kind` to reject.
        let kind = if from != 0 && to != 0 && fft_reduced_rates(from, to).is_some() {
            ResamplerKind::Fft
        } else {
            ResamplerKind::Sinc
        };
        Self::with_kind(from, to, channels, kind)
    }

    /// A resampler that uses `kind` even when [`Self::new`] would pick the other backend.
    ///
    /// Requesting [`ResamplerKind::Fft`] for a ratio that does not fit the bounded FFT block is
    /// refused. Requesting [`ResamplerKind::Sinc`] for a ratio that would fit is allowed, so the
    /// two backends can be compared on one rate pair. Playback calls [`Self::new`].
    pub fn with_kind(from: u32, to: u32, channels: usize, kind: ResamplerKind) -> Result<Resampler32> {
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
        if kind == ResamplerKind::Fft && fft_reduced_rates(from, to).is_none() {
            return Err(Error::Unsupported(format!(
                "resampling: {from} Hz to {to} Hz does not fit the FFT resampler"
            )));
        }
        let ratio = f64::from(to) / f64::from(from);
        let inner = match kind {
            ResamplerKind::Fft => {
                let (min_in, min_out) = fft_reduced_rates(from, to).ok_or_else(|| {
                    Error::Unsupported("resampling: FFT ratio missing after the fit check".to_owned())
                })?;
                let fft = Fft::<f32>::new(min_in, min_out, CHUNK, channels, FixedSync::Input).map_err(err)?;
                Backend::Fft(Box::new(fft))
            }
            ResamplerKind::Sinc => Backend::Sinc(SincF64::new(ratio, channels)?),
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
            from,
            to,
            channels,
            pending: Vec::new(),
            out,
            skip,
            preroll_out: 0,
            in_frames: 0,
            out_frames: 0,
            ratio,
        })
    }

    /// Which rubato backend was selected for this rate pair.
    pub fn kind(&self) -> ResamplerKind {
        self.kind
    }

    /// Input sample rate in frames per second.
    pub fn from_rate(&self) -> u32 {
        self.from
    }

    /// Output sample rate in frames per second.
    pub fn to_rate(&self) -> u32 {
        self.to
    }

    /// Interleaved channel count.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Whether this resampler matches `(from, to, channels)` and can be kept across tracks.
    pub fn matches(&self, from: u32, to: u32, channels: usize) -> bool {
        self.from == from && self.to == to && self.channels == channels
    }

    /// The filter delay, in output frames.
    pub fn output_delay(&self) -> usize {
        self.inner.output_delay()
    }

    /// Recommended input frames to feed before a seek target so the filter is at steady state
    /// when output reaches the target frame. When the reduced input ratio is small, rounds up
    /// to a multiple of `from / gcd(from, to)` so the pre-roll corresponds to an exact integer
    /// number of output frames (zero fractional-sample phase offset).
    pub fn preroll_frames(&self) -> usize {
        let delay_in = (self.inner.output_delay() as f64 / self.ratio).ceil() as usize;
        let base = delay_in.saturating_mul(4).max(CHUNK);
        let min_in = (self.from / gcd(self.from, self.to)) as usize;
        if min_in > 0 && min_in <= MAX_FFT_SIZE { base.next_multiple_of(min_in) } else { base }
    }

    /// Resets the resampler to a clean state, trimming the filter delay again on the next
    /// stream start.
    pub fn reset(&mut self) {
        self.reset_with_preroll(0);
    }

    /// Resets the resampler for a seek that will feed `preroll_in` input frames immediately
    /// before the seek target. Both the filter delay and the pre-roll output are trimmed, so
    /// the first emitted frame is steady-state audio at the seek target with no click or lost
    /// transient.
    pub fn reset_with_preroll(&mut self, preroll_in: u64) {
        self.inner.reset();
        self.pending.clear();
        let preroll_out = rounded_output_frames(self.from, self.to, preroll_in);
        self.skip =
            self.inner.output_delay().saturating_add(usize::try_from(preroll_out).unwrap_or(usize::MAX));
        self.preroll_out = preroll_out;
        self.in_frames = 0;
        self.out_frames = 0;
    }

    /// Total post-preroll output frames that all input frames pushed so far correspond to.
    ///
    /// Rounded half away from zero (`input * out_rate / in_rate`), then the seek pre-roll is
    /// subtracted.
    pub fn expected_output_frames(&self) -> u64 {
        rounded_output_frames(self.from, self.to, self.in_frames).saturating_sub(self.preroll_out)
    }

    /// Resamples one buffer, `chunk` input frames (`partial` of them real, if given) starting
    /// at `pending`, and appends the output to `sink` without the delay and the excess.
    fn run(&mut self, partial: Option<usize>, limit: u64, sink: &mut Vec<f32>) -> Result<()> {
        let ch = self.channels;
        let need = self.inner.input_frames_next();
        self.pending.resize(need * ch, 0.0);
        let produced = self.inner.process(&self.pending, &mut self.out, ch, partial)?;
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
    /// the ratio, rounded (excluding any seek pre-roll).
    pub fn finish(&mut self, sink: &mut Vec<f32>) -> Result<()> {
        let total = self.expected_output_frames();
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
    fn half_frame_boundary_rounds_away_from_zero() {
        // 95 * 65280 / 12800 = 484.5 exactly. Half away from zero is 485 frames.
        // The emitted length is checked against that literal, not against the helper,
        // so a wrong helper cannot satisfy this test by itself.
        let from = 12_800;
        let to = 65_280;
        let frames = 95usize;
        let channels = 9usize;
        assert_eq!(rounded_output_frames(from, to, frames as u64), 485);
        let mut r = Resampler32::new(from, to, channels).unwrap();
        let mut out = Vec::new();
        r.push(&vec![0.25f32; frames * channels], &mut out).unwrap();
        r.finish(&mut out).unwrap();
        assert_eq!(out.len(), 485 * channels);
        assert_eq!(r.expected_output_frames(), 485);

        // The same rates fit the FFT backend. Force sinc as well: the length target is shared,
        // and finish has to be able to emit the rounded-up frame from either backend.
        let mut sinc = Resampler32::with_kind(from, to, 1, ResamplerKind::Sinc).unwrap();
        let mut sinc_out = Vec::new();
        sinc.push(&vec![0.25f32; frames], &mut sinc_out).unwrap();
        sinc.finish(&mut sinc_out).unwrap();
        assert_eq!(sinc_out.len(), 485);
    }

    #[test]
    fn sinc_can_be_forced_on_a_ratio_the_fft_would_take() {
        let fft = Resampler32::new(44_100, 48_000, 1).unwrap();
        assert_eq!(fft.kind(), ResamplerKind::Fft);
        let sinc = Resampler32::with_kind(44_100, 48_000, 1, ResamplerKind::Sinc).unwrap();
        assert_eq!(sinc.kind(), ResamplerKind::Sinc);
        assert!(Resampler32::with_kind(44_101, 48_000, 1, ResamplerKind::Fft).is_err());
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

    #[test]
    fn gapless_same_rate_matches_joined_file_with_no_seam() {
        for (from, to) in [(44_100u32, 48_000u32), (44_101, 48_000)] {
            let total_in = from as usize * 2;
            let split = 33_333usize;
            let mono = sine(from, total_in, 1000.0);
            let mut joined = Vec::with_capacity(total_in * 2);
            for s in mono {
                joined.extend_from_slice(&[s, -s]);
            }
            let (part_a, part_b) = joined.split_at(split * 2);

            let mut r_gapless = Resampler32::new(from, to, 2).unwrap();
            let mut out_gapless = Vec::new();
            for chunk in part_a.chunks(2048) {
                r_gapless.push(chunk, &mut out_gapless).unwrap();
            }
            for chunk in part_b.chunks(1500) {
                r_gapless.push(chunk, &mut out_gapless).unwrap();
            }
            r_gapless.finish(&mut out_gapless).unwrap();

            let mut r_joined = Resampler32::new(from, to, 2).unwrap();
            let mut out_joined = Vec::new();
            r_joined.push(&joined, &mut out_joined).unwrap();
            r_joined.finish(&mut out_joined).unwrap();

            assert_eq!(out_gapless.len(), out_joined.len(), "{from} -> {to}");
            assert_eq!(out_gapless, out_joined, "seam detected for {from} -> {to}");
        }
    }

    #[test]
    fn seek_reset_and_preroll_into_sine_has_no_discontinuity() {
        for (from, to) in [(44_100u32, 48_000u32), (88_200, 48_000), (44_101, 48_000)] {
            let total_in = from as usize * 2;
            let input = sine(from, total_in, 1000.0);

            // Reference: continuous resample of the whole sine wave.
            let mut ref_r = Resampler32::new(from, to, 1).unwrap();
            let mut full = Vec::new();
            ref_r.push(&input, &mut full).unwrap();
            ref_r.finish(&mut full).unwrap();

            // Warm up a resampler with unrelated audio, then reset + pre-roll to seek to 0.5 s.
            let mut r = Resampler32::new(from, to, 1).unwrap();
            let mut junk = Vec::new();
            r.push(&vec![0.8f32; 5000], &mut junk).unwrap();

            let target_in = (from / 2) as usize;
            let preroll = target_in.min(r.preroll_frames());
            r.reset_with_preroll(preroll as u64);
            let mut after = Vec::new();
            for chunk in input[target_in - preroll..].chunks(1024) {
                r.push(chunk, &mut after).unwrap();
            }
            r.finish(&mut after).unwrap();

            let target_out = (target_in as f64 * f64::from(to) / f64::from(from)).round() as usize;
            let want_len = full.len() - target_out;
            assert!((after.len() as isize - want_len as isize).abs() <= 1, "{from} -> {to}");

            // Check that the seek landing has no click or discontinuity relative to the
            // continuous sine wave (for the sinc backend allow up to 1 sample of constant
            // integer output_delay rounding when comparing against the continuous stream).
            let check_len = 2000.min(after.len()).min(full.len() - target_out - 2);
            let best_err = if r.kind() == ResamplerKind::Fft {
                (0..check_len).map(|i| (after[i] - full[target_out + i]).abs()).fold(0.0, f32::max)
            } else {
                // For co-prime sinc rates, integer rounding of output_delay, preroll and
                // target_out leaves a constant sub-2-sample group delay; accounting for that
                // constant offset verifies the waveform itself has no click or transient error.
                (-25..=25)
                    .map(|step| {
                        let phase = f64::from(step) * 0.1;
                        (0..check_len)
                            .map(|i| {
                                let t = (target_out as f64 + i as f64 + phase) / f64::from(to);
                                let expected = (std::f64::consts::TAU * 1000.0 * t).sin() as f32 * 0.5;
                                (after[i] - expected).abs()
                            })
                            .fold(0.0, f32::max)
                    })
                    .fold(f32::INFINITY, f32::min)
            };
            assert!(best_err < 0.005, "seek discontinuity {best_err} for {from} -> {to}");

            // Also verify no sample-to-sample jump larger than the sine's max slope + margin.
            let max_step = std::f32::consts::TAU * 1000.0 / to as f32 * 0.5 + 0.01;
            for w in after[..check_len].windows(2) {
                assert!(
                    (w[1] - w[0]).abs() < max_step,
                    "click at seek boundary: step {} > {max_step} for {from} -> {to}",
                    (w[1] - w[0]).abs()
                );
            }
        }
    }

    #[test]
    fn sinc_full_scale_thd_stays_past_the_f32_floor() {
        // f32 accumulation of this kernel sat near -149 dB. The stored f32 result of the f64
        // kernel has to stay well past that, on the gated rate pair and on a co-prime ratio.
        for (from, to) in [(44_100u32, 48_000u32), (44_101, 48_000)] {
            let thd = full_scale_thd(from, to);
            assert!(thd < -158.0, "{from} Hz to {to} Hz THD {thd:.3} dB");
        }
    }

    fn full_scale_thd(from: u32, to: u32) -> f64 {
        let frames = from as usize * 2;
        let mut interleaved = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (std::f64::consts::TAU * 1000.0 * i as f64 / f64::from(from)).sin() as f32;
            interleaved.extend_from_slice(&[s, s]);
        }
        let mut resampler = Resampler32::with_kind(from, to, 2, ResamplerKind::Sinc).unwrap();
        let mut out = Vec::new();
        resampler.push(&interleaved, &mut out).unwrap();
        resampler.finish(&mut out).unwrap();
        let take = 48_000usize;
        let nframes = out.len() / 2;
        let start = (nframes / 2).saturating_sub(take / 2);
        let left: Vec<f32> = (0..take).map(|i| out[(start + i) * 2]).collect();
        harmonic_db(&left, f64::from(to), 1000.0)
    }

    fn harmonic_db(samples: &[f32], rate: f64, fundamental: f64) -> f64 {
        let fund = bin_power(samples, rate, fundamental);
        let harm: f64 = (2..=10u8).map(|h| bin_power(samples, rate, fundamental * f64::from(h))).sum();
        10.0 * (harm / fund).log10()
    }

    fn bin_power(samples: &[f32], rate: f64, freq: f64) -> f64 {
        let n = samples.len() as f64;
        let mut sin_sum = 0.0f64;
        let mut cos_sum = 0.0f64;
        for (i, &sample) in samples.iter().enumerate() {
            let angle = std::f64::consts::TAU * freq * i as f64 / rate;
            let value = f64::from(sample);
            sin_sum += value * angle.sin();
            cos_sum += value * angle.cos();
        }
        2.0 * (sin_sum * sin_sum + cos_sum * cos_sum) / (n * n)
    }
}
