//! Sample-rate conversion for output devices that do not take the track's rate (rubato's FFT
//! resampler, fixed input chunk). It holds the audio back by the filter delay and returns the
//! exact number of frames the ratio gives, so a track keeps its length.

use crate::error::{Error, Result};
use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};

/// Input frames per chunk.
const CHUNK: usize = 1024;

/// Converts interleaved `f32` audio from one rate to another.
pub(crate) struct Resampler32 {
    fft: Fft<f32>,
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
        f.debug_struct("Resampler32").field("channels", &self.channels).field("ratio", &self.ratio).finish()
    }
}

fn err(e: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("resampling: {e}"))
}

impl Resampler32 {
    /// A resampler from `from` to `to` frames per second.
    pub(crate) fn new(from: u32, to: u32, channels: usize) -> Result<Resampler32> {
        let fft =
            Fft::<f32>::new(from as usize, to as usize, CHUNK, channels, FixedSync::Input).map_err(err)?;
        let skip = fft.output_delay();
        let out = vec![0.0; fft.output_frames_max() * channels];
        Ok(Resampler32 {
            ratio: f64::from(to) / f64::from(from),
            fft,
            channels,
            pending: Vec::new(),
            out,
            skip,
            in_frames: 0,
            out_frames: 0,
        })
    }

    /// Resamples one buffer, `chunk` input frames (`partial` of them real, if given) starting
    /// at `pending`, and appends the output to `sink` without the delay and the excess.
    fn run(&mut self, partial: Option<usize>, limit: u64, sink: &mut Vec<f32>) -> Result<()> {
        let ch = self.channels;
        let need = self.fft.input_frames_next();
        self.pending.resize(need * ch, 0.0);
        let input = InterleavedSlice::new(&self.pending, ch, need).map_err(err)?;
        let frames_out = self.out.len() / ch;
        let mut output = InterleavedSlice::new_mut(&mut self.out, ch, frames_out).map_err(err)?;
        let indexing =
            Indexing { input_offset: 0, output_offset: 0, active_channels_mask: None, partial_len: partial };
        let (_, produced) =
            self.fft.process_into_buffer(&input, &mut output, Some(&indexing)).map_err(err)?;
        let drop = self.skip.min(produced);
        self.skip -= drop;
        let room = limit.saturating_sub(self.out_frames);
        let keep = usize::try_from(room).unwrap_or(usize::MAX).min(produced - drop);
        sink.extend_from_slice(&self.out[drop * ch..(drop + keep) * ch]);
        self.out_frames += keep as u64;
        Ok(())
    }

    /// Resamples `input` (interleaved) and appends what is ready to `sink`.
    pub(crate) fn push(&mut self, input: &[f32], sink: &mut Vec<f32>) -> Result<()> {
        self.in_frames += (input.len() / self.channels) as u64;
        let mut rest = input;
        loop {
            let need = self.fft.input_frames_next() * self.channels;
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
    pub(crate) fn finish(&mut self, sink: &mut Vec<f32>) -> Result<()> {
        let total = (self.in_frames as f64 * self.ratio).round() as u64;
        let mut last = Some(self.pending.len() / self.channels);
        while self.out_frames < total {
            self.run(last.take(), total, sink)?;
            self.pending.clear();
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
}
