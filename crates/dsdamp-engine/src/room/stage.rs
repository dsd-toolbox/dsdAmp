//! The convolution for the PCM path: uniformly partitioned overlap-save.
//!
//! dsd-upsample has the same convolution for its own chain, but keeps it private and takes only
//! 44.1 kHz-family rates. Once it is public this module should use it instead.
//!
//! The transforms and the products are `f64`. A long filter sums tens of thousands of products,
//! and in `f32` that error would sit near the last bits of 24-bit audio; in `f64` the only
//! rounding that matters is the one to the `f32` output. The thread is the decoder's, not the
//! output callback's, so the cost is affordable. rustfft picks SIMD code for the processor, so
//! the last bit of a sample may differ between machines, as it may after the resampler.

use super::StreamTaps;
use crate::error::{Error, Result};
use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// The shortest block, in frames.
const MIN_BLOCK: usize = 1024;

type Bins = Vec<Complex<f64>>;

struct Channel {
    /// Spectra of the response's partitions; empty for a channel left as it is.
    response: Vec<Bins>,
    /// Spectra of the last input blocks, a ring with the newest at `head`.
    history: Vec<Bins>,
    /// The previous block and the one being filled.
    input: Vec<f64>,
    /// The block just computed.
    output: Vec<f64>,
}

/// Convolves an interleaved stream with one response per channel. The filter's delay is
/// removed, and after [`RoomStage::finish`] there are as many frames out as in.
pub(crate) struct RoomStage {
    channels: Vec<Channel>,
    block: usize,
    forward: Arc<dyn RealToComplex<f64>>,
    inverse: Arc<dyn ComplexToReal<f64>>,
    head: usize,
    /// Frames in the block being filled.
    filled: usize,
    delay: usize,
    /// Output frames still to drop.
    skip: usize,
    frames_in: u64,
    frames_out: u64,
    time: Vec<f64>,
    sum: Bins,
    scratch: Bins,
}

impl std::fmt::Debug for RoomStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomStage")
            .field("channels", &self.channels.len())
            .field("block", &self.block)
            .field("delay", &self.delay)
            .finish_non_exhaustive()
    }
}

fn err(e: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("room correction: {e}"))
}

/// Frames per block: longer for a long filter, so that the number of partitions stays small,
/// but at most an eighth of a second, a quarter of what the output's ring holds.
fn block_for(taps: usize, rate: u32) -> usize {
    let most = (rate as usize / 8 + 1).next_power_of_two() / 2;
    (taps / 8).next_power_of_two().min(most).max(MIN_BLOCK)
}

impl RoomStage {
    pub(crate) fn new(filter: &StreamTaps) -> Result<RoomStage> {
        let taps = filter.taps.iter().flatten().map(Vec::len).max().unwrap_or(1);
        let block = block_for(taps, filter.rate);
        let parts = taps.div_ceil(block);
        let mut planner = RealFftPlanner::<f64>::new();
        let forward = planner.plan_fft_forward(2 * block);
        let inverse = planner.plan_fft_inverse(2 * block);
        let mut scratch = vec![Complex::default(); forward.get_scratch_len().max(inverse.get_scratch_len())];
        let bins = forward.make_output_vec();
        // The transforms are not scaled; the response carries it.
        let scale = 1.0 / (2 * block) as f64;
        // A channel without a response is the input, late by the delay that is removed.
        let mut unit = vec![0.0; filter.delay + 1];
        unit[filter.delay] = 1.0;
        let mut time = vec![0.0; 2 * block];
        let mut channels = Vec::with_capacity(filter.taps.len());
        for response in &filter.taps {
            let response = response.as_ref().unwrap_or(&unit);
            let mut spectra = Vec::with_capacity(parts);
            for part in response.chunks(block) {
                time.fill(0.0);
                for (slot, v) in time.iter_mut().zip(part) {
                    *slot = v * scale;
                }
                let mut out = bins.clone();
                forward
                    .process_with_scratch(&mut time, &mut out, &mut scratch[..forward.get_scratch_len()])
                    .map_err(err)?;
                spectra.push(out);
            }
            channels.push(Channel {
                response: spectra,
                history: vec![bins.clone(); parts],
                input: vec![0.0; 2 * block],
                output: vec![0.0; block],
            });
        }
        Ok(RoomStage {
            channels,
            block,
            forward,
            inverse,
            head: 0,
            filled: 0,
            delay: filter.delay,
            skip: filter.delay,
            frames_in: 0,
            frames_out: 0,
            time,
            sum: bins,
            scratch,
        })
    }

    /// Forgets the audio so far, for a jump to another place in it.
    pub(crate) fn reset(&mut self) {
        for channel in &mut self.channels {
            for bins in &mut channel.history {
                bins.fill(Complex::default());
            }
            channel.input.fill(0.0);
        }
        self.head = 0;
        self.filled = 0;
        self.skip = self.delay;
        self.frames_in = 0;
        self.frames_out = 0;
    }

    /// Takes whole interleaved frames and appends the frames that are ready to `out`.
    pub(crate) fn push(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<()> {
        let width = self.channels.len();
        self.frames_in += (input.len() / width) as u64;
        let mut rest = input;
        while !rest.is_empty() {
            let frames = (self.block - self.filled).min(rest.len() / width);
            if frames == 0 {
                return Err(err("a partial frame"));
            }
            let (now, later) = rest.split_at(frames * width);
            let at = self.block + self.filled;
            for (c, channel) in self.channels.iter_mut().enumerate() {
                for (slot, v) in channel.input[at..at + frames].iter_mut().zip(now[c..].iter().step_by(width))
                {
                    *slot = f64::from(*v);
                }
            }
            self.filled += frames;
            rest = later;
            if self.filled == self.block {
                self.run(out)?;
            }
        }
        Ok(())
    }

    /// Appends the frames held back, up to the number of frames pushed. What the filter still
    /// rings after the last frame is cut, so a track keeps its length.
    pub(crate) fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        while self.frames_out < self.frames_in {
            let at = self.block + self.filled;
            for channel in &mut self.channels {
                channel.input[at..].fill(0.0);
            }
            self.run(out)?;
        }
        Ok(())
    }

    /// Convolves the full block and appends it, less the delay and what is past the input.
    fn run(&mut self, out: &mut Vec<f32>) -> Result<()> {
        let parts = self.channels.first().map_or(0, |c| c.history.len());
        for channel in &mut self.channels {
            self.time.copy_from_slice(&channel.input);
            self.forward
                .process_with_scratch(
                    &mut self.time,
                    &mut channel.history[self.head],
                    &mut self.scratch[..self.forward.get_scratch_len()],
                )
                .map_err(err)?;
            self.sum.fill(Complex::default());
            for (p, response) in channel.response.iter().enumerate() {
                let block = &channel.history[(self.head + parts - p) % parts];
                for ((sum, x), h) in self.sum.iter_mut().zip(block).zip(response) {
                    *sum += x * h;
                }
            }
            // Exactly real by definition; the inverse transform insists on it.
            for edge in [0, self.block] {
                self.sum[edge].im = 0.0;
            }
            self.inverse
                .process_with_scratch(
                    &mut self.sum,
                    &mut self.time,
                    &mut self.scratch[..self.inverse.get_scratch_len()],
                )
                .map_err(err)?;
            channel.output.copy_from_slice(&self.time[self.block..]);
            channel.input.copy_within(self.block.., 0);
        }
        self.head = (self.head + 1) % parts.max(1);
        self.filled = 0;
        let from = self.skip.min(self.block);
        self.skip -= from;
        let left = usize::try_from(self.frames_in - self.frames_out).unwrap_or(usize::MAX);
        let to = self.block.min(from.saturating_add(left));
        out.reserve((to - from) * self.channels.len());
        for frame in from..to {
            out.extend(self.channels.iter().map(|c| c.output[frame] as f32));
        }
        self.frames_out += (to - from) as u64;
        Ok(())
    }
}
