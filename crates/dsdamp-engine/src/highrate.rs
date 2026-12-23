//! Temporary: DSD above DSD64 (and the 48 kHz family) to PCM, until dsd2pcm converts it.
//!
//! dsd2pcm 0.2 converts DSD64 of the 44.1 kHz family only. This module is a stop-gap for the
//! other rates (issue 220) and goes away once dsdamp moves to a dsd2pcm release that has them.
//! It delivers what the DSD64 path delivers: PCM at 88.2 kHz (96 kHz for the 48 kHz family),
//! 100 % modulation at full scale, output `n` centred on input sample `32 n` times the rate's
//! multiple of DSD64. The samples are not rounded to 24 bits first: at these rates too little
//! noise is left in the band to dither that step.
//!
//! The 1-bit input is filtered straight to multi-bit PCM, never requantised to 1 bit:
//!
//! 1. a FIR over the bits, looked up a byte at a time, down to 8 x 44.1 kHz. Integer taps, so
//!    its sums are exact;
//! 2. a FIR in `f64` down to 2 x 44.1 kHz, flat to 40 kHz, stopping from 48 kHz (the band
//!    edges of the DSD64 path's filter).
//!
//! Both are Kaiser-windowed sincs computed here from Kaiser's published formulas; no
//! coefficients come from anywhere else. They are computed with IEEE-754 additions,
//! multiplications, divisions and square roots in a fixed order, so every platform gets the
//! same taps and the same output.

use crate::error::{Error, Result};
use crate::source::{DsdStream, Encoding, Source, TrackInfo, dsd_name};
use dsd_upsample::testsignal::sin_turns;
use dsd2pcm::decimator::IDLE;
use dsd2pcm::frames::{FRAME_BYTES_PER_CHANNEL, MAX_CHANNELS};
use std::fmt;

/// First-stage output samples per PCM frame.
const SECOND: usize = 4;
/// PCM frames converted per read: about 23 ms.
const RUN: usize = 2048;
/// First-stage outputs summed at a time.
const BLOCK: usize = 512;
/// Stopband attenuation asked of each Kaiser design, in dB. The DSD64 filter has 150.
const ATTENUATION_DB: f64 = 160.0;
/// The band edges, in Hz of the 44.1 kHz family (the other family scales with its clock).
pub(crate) const PASS_HZ: u32 = 40_000;
pub(crate) const STOP_HZ: u32 = 48_000;
/// The first stage's output rate, in Hz of the 44.1 kHz family.
pub(crate) const MID_HZ: u32 = 352_800;

/// The modified Bessel function I0, by its power series.
fn bessel_i0(x: f64) -> f64 {
    let q = x * x / 4.0;
    let (mut term, mut sum, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-18 {
        term *= q / (k * k);
        sum += term;
        k += 1.0;
    }
    sum
}

/// A low-pass FIR of odd length, from the centre tap outwards, with unit gain at DC before
/// rounding: a sinc cut off midway between `pass` and `stop`, under a Kaiser window.
pub(crate) fn kaiser_half(fs: u32, pass: u32, stop: u32) -> Vec<f64> {
    let beta = 0.1102 * (ATTENUATION_DB - 8.7);
    let width = std::f64::consts::TAU * f64::from(stop - pass) / f64::from(fs);
    let m = ((ATTENUATION_DB - 7.95) / (2.285 * width) / 2.0).ceil();
    let edges = u64::from(pass + stop); // twice the cutoff
    let norm = bessel_i0(beta);
    (0..=m as u32)
        .map(|k| {
            let r = f64::from(k) / m;
            let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm;
            let sinc = if k == 0 {
                edges as f64 / f64::from(fs)
            } else {
                sin_turns(edges * u64::from(k), 2 * u64::from(fs)) / (std::f64::consts::PI * f64::from(k))
            };
            sinc * window
        })
        .collect()
}

/// The first stage's taps from the centre outwards, for DSD at `multiple` times DSD64, scaled
/// by 2^30 `multiple`. A tap is at most 1 / (8 `multiple`), so eight of them stay below 2^30.
pub(crate) fn first_stage(multiple: u32) -> Vec<i32> {
    kaiser_half(MID_HZ * 8 * multiple, STOP_HZ, MID_HZ - STOP_HZ)
        .iter()
        .map(|t| (t * f64::from(1u32 << 30) * f64::from(multiple)).round_ties_even() as i32)
        .collect()
}

/// The filters of one DSD rate. They hold no signal, so converting is a function of the bytes
/// around each output and does not depend on where a read or a seek starts.
struct Decimator {
    /// Input bytes per first-stage output.
    step: usize,
    /// For each byte of the first stage's window, in groups of four, the filter's sum for each
    /// byte value.
    lut: Vec<[[i32; 256]; 4]>,
    /// The second stage from its centre tap outwards, scaled so that 100 % modulation is 1.0.
    second: Vec<f64>,
}

impl Decimator {
    /// Filters for DSD at `multiple` times the DSD64 rate (1, 2, 4, 8 or 16).
    fn new(multiple: u32) -> Decimator {
        let first = first_stage(multiple);
        let dc = 2 * first.iter().map(|&t| i64::from(t)).sum::<i64>() - i64::from(first[0]);
        // The window is a whole number of groups, and the centre tap falls on the first bit of
        // the byte in its middle.
        let groups = first.len().div_ceil(16);
        let byte_sum = |byte: usize, value: usize| -> i32 {
            (0..8)
                .map(|bit| {
                    let tap = first.get((8 * byte + bit).abs_diff(16 * groups)).copied().unwrap_or(0);
                    if value & (0x80 >> bit) == 0 { -tap } else { tap }
                })
                .sum()
        };
        let lut = (0..groups)
            .map(|g| std::array::from_fn(|j| std::array::from_fn(|value| byte_sum(4 * g + j, value))))
            .collect();
        let second = kaiser_half(MID_HZ, PASS_HZ, STOP_HZ);
        let gain = 2.0 * second.iter().sum::<f64>() - second[0];
        let scale = 1.0 / gain / dc as f64;
        Decimator { step: multiple as usize, lut, second: second.iter().map(|t| t * scale).collect() }
    }

    /// Input bytes per PCM frame.
    fn frame_bytes(&self) -> usize {
        self.step * SECOND
    }

    /// Input bytes needed before the byte an output is centred on.
    fn before(&self) -> usize {
        (self.second.len() - 1) * self.step + self.lut.len() * 2
    }

    /// Input bytes needed for `frames` outputs.
    fn span(&self, frames: usize) -> usize {
        ((frames - 1) * SECOND + 2 * (self.second.len() - 1)) * self.step + self.lut.len() * 4
    }

    /// Converts one channel. `bytes` starts [`Self::before`] bytes ahead of the first output's
    /// centre and holds [`Self::span`] bytes. Writes every `stride`th sample of `out`.
    fn convert(&self, bytes: &[u8], mid: &mut Vec<f64>, out: &mut [f32], stride: usize) {
        let reach = self.second.len() - 1;
        let frames = out.len().div_ceil(stride);
        mid.clear();
        mid.resize((frames - 1) * SECOND + 2 * reach + 1, 0.0);
        // Four tables at a time, over a block of outputs, so that both stay in the first-level
        // cache.
        for (block, mid) in mid.chunks_mut(BLOCK).enumerate() {
            let mut sums = [0i64; BLOCK];
            let sums = &mut sums[..mid.len()];
            let bytes = &bytes[block * BLOCK * self.step..];
            for (j, tables) in self.lut.iter().enumerate() {
                for (sum, b) in sums.iter_mut().zip(bytes[4 * j..].windows(4).step_by(self.step)) {
                    let [t0, t1, t2, t3] = tables;
                    *sum += i64::from(t0[usize::from(b[0])])
                        + i64::from(t1[usize::from(b[1])])
                        + i64::from(t2[usize::from(b[2])])
                        + i64::from(t3[usize::from(b[3])]);
                }
            }
            for (m, &sum) in mid.iter_mut().zip(&*sums) {
                *m = sum as f64; // exact: below 2^35
            }
        }
        for (o, w) in out.iter_mut().step_by(stride).zip(mid.windows(2 * reach + 1).step_by(SECOND)) {
            *o = self.second_stage(w).clamp(-1.0, 1.0) as f32;
        }
    }

    /// The second stage over a window of its whole length: mirrored samples share a tap, and
    /// the products add up in four lanes of a fixed order.
    fn second_stage(&self, window: &[f64]) -> f64 {
        let reach = self.second.len() - 1;
        let (left, right) = (&window[..reach], &window[reach + 1..]);
        let mut lanes = [0.0f64; 4];
        for ((t, a), b) in self.second[1..].chunks(4).zip(left.rchunks(4)).zip(right.chunks(4)) {
            for (lane, ((t, a), b)) in lanes.iter_mut().zip(t.iter().zip(a.iter().rev()).zip(b)) {
                *lane += t * (a + b);
            }
        }
        self.second[0] * window[reach] + ((lanes[0] + lanes[1]) + (lanes[2] + lanes[3]))
    }
}

/// A DSF or DFF above DSD64, or of the 48 kHz family, converted to PCM for PCM-only sinks.
pub(crate) struct HighRateSource {
    reader: Box<dyn DsdStream>,
    filter: Decimator,
    info: TrackInfo,
    channels: usize,
    /// PCM frames delivered or skipped so far.
    pos: u64,
    /// Where the track ends: `info.frames`, or earlier if the input did.
    end: u64,
    /// Unconverted input per channel. Its first byte is `start` of the track; bytes before
    /// the track are its neighbour's, or idle.
    chan: Vec<Vec<u8>>,
    start: i64,
    /// Bytes of the track read per channel, and whether that was all.
    read_to: u64,
    eof: bool,
    mid: Vec<f64>,
}

impl fmt::Debug for HighRateSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HighRateSource").field("info", &self.info).finish_non_exhaustive()
    }
}

/// The multiple of DSD64 and the PCM rate for a DSD rate this module converts.
fn plan(dsd_rate: u32) -> Option<(u32, u32)> {
    [88_200, 96_000].into_iter().find_map(|pcm| {
        let multiple = dsd_rate / (32 * pcm);
        (dsd_rate % (32 * pcm) == 0 && matches!(multiple, 1 | 2 | 4 | 8 | 16)).then_some((multiple, pcm))
    })
}

impl HighRateSource {
    pub(crate) fn new(mut reader: Box<dyn DsdStream>, raw: TrackInfo) -> Result<HighRateSource> {
        let Encoding::Dsd { rate: dsd_rate } = raw.encoding else {
            return Err(Error::Unsupported("not a DSD source".to_owned()));
        };
        let (multiple, rate) = plan(dsd_rate).ok_or_else(|| {
            Error::Unsupported(format!(
                "{} can only play on a DSD-capable DAC in this version",
                dsd_name(dsd_rate)
            ))
        })?;
        if !(1..=u16::from(MAX_CHANNELS)).contains(&raw.channels) {
            return Err(Error::Unsupported(format!("{} DSD channels", raw.channels)));
        }
        let channels = usize::from(raw.channels);
        let before = reader.leading_neighbour()?;
        let mut source = HighRateSource {
            reader,
            filter: Decimator::new(multiple),
            info: TrackInfo {
                rate,
                frames: raw.frames.div_ceil(32 * u64::from(multiple)),
                converted: true,
                ..raw
            },
            channels,
            pos: 0,
            end: 0,
            chan: vec![Vec::new(); channels],
            start: 0,
            read_to: 0,
            eof: false,
            mid: Vec::new(),
        };
        source.end = source.info.frames;
        source.restart(0, before.as_deref());
        Ok(source)
    }

    /// Starts reading at SACD-sized frame `frame` of the track, after the interleaved frame
    /// `before` (idle if there is none).
    fn restart(&mut self, frame: u64, before: Option<&[u8]>) {
        for (c, bytes) in self.chan.iter_mut().enumerate() {
            bytes.clear();
            match before {
                Some(b) => bytes.extend(b.iter().skip(c).step_by(self.channels)),
                None => bytes.resize(FRAME_BYTES_PER_CHANNEL, IDLE),
            }
        }
        self.read_to = frame * FRAME_BYTES_PER_CHANNEL as u64;
        self.start = self.read_to as i64 - self.chan[0].len() as i64;
        self.eof = false;
    }

    /// At the end of the input: what follows is the next track's first frame, if the disc has
    /// one there, then idle. A file that ends early ends the track early.
    fn end_of_input(&mut self) -> Result<()> {
        self.eof = true;
        self.end = self.end.min(self.read_to.div_ceil(self.filter.frame_bytes() as u64));
        if self.reader.has_trailing_neighbour() {
            if let Some(after) = self.reader.trailing_neighbour()? {
                for (c, bytes) in self.chan.iter_mut().enumerate() {
                    bytes.extend(after.iter().skip(c).step_by(self.channels));
                }
            }
        }
        Ok(())
    }
}

impl Source for HighRateSource {
    fn info(&self) -> &TrackInfo {
        &self.info
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<usize> {
        let left = |s: &Self| usize::try_from(s.end.saturating_sub(s.pos)).unwrap_or(usize::MAX).min(RUN);
        let mut frames = left(self);
        if frames == 0 {
            return Ok(0);
        }
        let first = self.pos as i64 * self.filter.frame_bytes() as i64 - self.filter.before() as i64;
        let skip = usize::try_from(first - self.start).unwrap_or(0);
        let end = skip + self.filter.span(frames);
        while !self.eof && self.chan[0].len() < end {
            let got = self.reader.read_bytes(end - self.chan[0].len(), &mut self.chan)?;
            self.read_to += got as u64;
            if got == 0 {
                self.end_of_input()?;
                frames = left(self);
            }
        }
        if frames == 0 {
            return Ok(0);
        }
        let at = out.len();
        out.resize(at + frames * self.channels, 0.0);
        for (c, bytes) in self.chan.iter_mut().enumerate() {
            if bytes.len() < end {
                bytes.resize(end, IDLE);
            }
            let window = &bytes[skip..skip + self.filter.span(frames)];
            self.filter.convert(window, &mut self.mid, &mut out[at + c..], self.channels);
        }
        // Keep what the next read's window starts with.
        let used = skip + frames * self.filter.frame_bytes();
        for bytes in &mut self.chan {
            bytes.drain(..used);
        }
        self.start += used as i64;
        self.pos += frames as u64;
        Ok(frames)
    }

    fn seek(&mut self, frame: u64) -> Result<u64> {
        let target = frame.min(self.info.frames);
        // The frame before the one that holds the target covers the filters' reach.
        let sacd_frame = target * self.filter.frame_bytes() as u64 / FRAME_BYTES_PER_CHANNEL as u64;
        let before = self.reader.seek_frame(sacd_frame)?;
        self.restart(sacd_frame, before.as_deref());
        self.pos = target;
        Ok(target)
    }
}
