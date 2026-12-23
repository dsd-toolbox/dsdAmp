//! Tests of the temporary high-rate DSD conversion ([`crate::highrate`]).

use crate::error::Result;
use crate::highrate::{HighRateSource, MID_HZ, PASS_HZ, STOP_HZ, first_stage, kaiser_half};
use crate::source::{self, Container, DsdStream, Encoding, Source, TrackInfo};
use dsd_upsample::testsignal::{Sine, write_dsd};
use dsd2pcm::frames::FRAME_BYTES_PER_CHANNEL;
use std::path::PathBuf;

const DSD64: u32 = 2_822_400;
const MULTIPLES: [u32; 5] = [1, 2, 4, 8, 16];

/// A track in memory, a window of `data` (one buffer per channel) with its neighbours.
#[derive(Debug)]
struct Memory {
    info: TrackInfo,
    data: Vec<Vec<u8>>,
    track: std::ops::Range<usize>,
    pos: usize,
    /// Most bytes returned per read, to vary the read sizes.
    chunk: usize,
}

impl Memory {
    fn new(rate: u32, data: Vec<Vec<u8>>) -> Memory {
        let track = 0..data[0].len();
        let info = TrackInfo {
            path: PathBuf::from("memory"),
            title: String::new(),
            artist: None,
            container: Container::Dff,
            encoding: Encoding::Dsd { rate },
            channels: data.len() as u16,
            rate,
            frames: 8 * track.len() as u64,
            converted: false,
            bit_depth: Some(1),
            bit_rate_bps: None,
        };
        Memory { info, data, track, pos: 0, chunk: 5000 }
    }

    fn window(mut self, track: std::ops::Range<usize>) -> Memory {
        self.info.frames = 8 * track.len() as u64;
        self.pos = track.start;
        self.track = track;
        self
    }

    fn interleaved(&self, at: usize) -> Option<Vec<u8>> {
        let end = at + FRAME_BYTES_PER_CHANNEL;
        (end <= self.data[0].len())
            .then(|| (at..end).flat_map(|i| self.data.iter().map(move |c| c[i])).collect())
    }

    fn open(self) -> Result<HighRateSource> {
        let info = self.info.clone();
        HighRateSource::new(Box::new(self), info)
    }
}

impl DsdStream for Memory {
    fn info(&self) -> &TrackInfo {
        &self.info
    }

    fn read_bytes(&mut self, max_bytes: usize, out: &mut [Vec<u8>]) -> Result<usize> {
        let end = self.track.end.min(self.pos + max_bytes.min(self.chunk));
        for (o, c) in out.iter_mut().zip(&self.data) {
            o.extend_from_slice(&c[self.pos..end]);
        }
        let got = end - self.pos;
        self.pos = end;
        Ok(got)
    }

    fn seek_frame(&mut self, dsd_frame: u64) -> Result<Option<Vec<u8>>> {
        self.pos = (self.track.start + dsd_frame as usize * FRAME_BYTES_PER_CHANNEL).min(self.track.end);
        Ok(self.pos.checked_sub(FRAME_BYTES_PER_CHANNEL).and_then(|at| self.interleaved(at)))
    }

    fn leading_neighbour(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(self.track.start.checked_sub(FRAME_BYTES_PER_CHANNEL).and_then(|at| self.interleaved(at)))
    }

    fn has_trailing_neighbour(&self) -> bool {
        self.track.end < self.data[0].len()
    }

    fn trailing_neighbour(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(self.interleaved(self.track.end))
    }
}

/// Repeatable pseudo-random bytes (xorshift), a different stream per `seed`.
fn noise(bytes: usize, seed: u64) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15 ^ seed;
    (0..bytes)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect()
}

fn read_all(src: &mut dyn Source) -> Vec<f32> {
    let mut out = Vec::new();
    while src.read(&mut out).unwrap() > 0 {}
    out
}

fn db(x: f64) -> f64 {
    20.0 * x.abs().max(1e-30).log10()
}

/// The gain at `hz` of a symmetric FIR given from its centre tap outwards, DC at 1.
fn response(half: &[f64], fs: u32, hz: f64) -> f64 {
    let w = std::f64::consts::TAU * hz / f64::from(fs);
    let at = |w: f64| {
        half[0] + 2.0 * half[1..].iter().enumerate().map(|(k, t)| t * (w * (k + 1) as f64).cos()).sum::<f64>()
    };
    at(w) / at(0.0)
}

/// Ripple and rejection of the taps in use: flat within 0.00001 dB to 40 kHz, and everything
/// that would fold below 40 kHz at least 150 dB down.
#[test]
fn filters_are_flat_and_reject_every_alias() {
    let second = kaiser_half(MID_HZ, PASS_HZ, STOP_HZ);
    let grid = |from: u32, to: u32, n: u32| {
        (0..=n).map(move |i| f64::from(from) + f64::from(to - from) * f64::from(i) / f64::from(n))
    };
    let worst = |it: &mut dyn Iterator<Item = f64>| it.fold(f64::MIN, f64::max);
    let stop2 = worst(&mut grid(STOP_HZ, MID_HZ / 2, 3000).map(|f| db(response(&second, MID_HZ, f))));
    assert!(stop2 < -150.0, "second stage stopband {stop2:.1} dB");
    for multiple in MULTIPLES {
        let first: Vec<f64> = first_stage(multiple).iter().map(|&t| f64::from(t)).collect();
        let fs = DSD64 * multiple;
        let ripple = worst(
            &mut grid(0, PASS_HZ, 100)
                .map(|f| db(response(&first, fs, f) * response(&second, MID_HZ, f)).abs()),
        );
        let images = (1..=4 * multiple).flat_map(|k| grid(k * MID_HZ - STOP_HZ, k * MID_HZ + STOP_HZ, 12));
        let stop1 = worst(&mut images.map(|f| db(response(&first, fs, f))));
        println!("DSD{}: ripple {ripple:.7} dB, stopbands {stop1:.1} and {stop2:.1} dB", 64 * multiple);
        assert!(ripple < 1e-5, "DSD{}: ripple {ripple} dB", 64 * multiple);
        assert!(stop1 < -150.0, "DSD{}: first stage stopband {stop1:.1} dB", 64 * multiple);
    }
}

/// The same tone at every rate: the level and the timing of the DSD64 path, and a clean sine.
#[test]
fn a_tone_matches_the_dsd64_path_at_every_rate() {
    let dir = std::env::temp_dir().join(format!("dsdamp-engine-highrate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tone = Sine { freq: 1000, level_db: 0.0, seconds: 0.03, channels: 1 };
    for mult in [64, 128, 256, 512, 1024] {
        let path = dir.join(format!("{mult}.dsf"));
        write_dsd(&path, mult, &tone).unwrap();
        let mut src = source::open(&path).unwrap();
        let info = src.info().clone();
        assert_eq!(info.describe(), format!("DSF, DSD{mult}, 1 ch, converted to PCM 88.2 kHz"));
        assert_eq!((info.rate, info.frames, info.converted), (88_200, 2646, true));
        let pcm = read_all(src.as_mut());
        assert_eq!(pcm.len(), 2646);
        // Fit the tone over whole periods; what is left is noise and distortion.
        let mid: Vec<f64> = pcm[441..2205].iter().map(|&s| f64::from(s)).collect();
        let n = mid.len() as f64;
        let w = |i: usize| std::f64::consts::TAU * 1000.0 * i as f64 / 88_200.0;
        let s = 2.0 / n * mid.iter().enumerate().map(|(i, x)| x * w(i).sin()).sum::<f64>();
        let c = 2.0 / n * mid.iter().enumerate().map(|(i, x)| x * w(i).cos()).sum::<f64>();
        let rest = mid.iter().enumerate().map(|(i, x)| (x - s * w(i).sin() - c * w(i).cos()).powi(2));
        let residue = db((rest.sum::<f64>() / n).sqrt() / (s.hypot(c) / 2f64.sqrt()));
        let gain = db(s.hypot(c) / 0.5);
        let delay = c.atan2(s) / (std::f64::consts::TAU * 1000.0) * f64::from(DSD64);
        println!("DSD{mult}: gain {gain:.6} dB, delay {delay:.6} DSD64 samples, residue {residue:.1} dB");
        assert!(gain.abs() < 2e-3, "DSD{mult}: gain {gain} dB");
        assert!(delay.abs() < 1e-2, "DSD{mult}: {delay} DSD64 samples late");
        // The whole band to 44.1 kHz: the DSD64 path's own noise is about -55 dB there.
        assert!(mult == 64 || residue < -95.0, "DSD{mult}: residue {residue:.1} dB");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A seek anywhere continues with exactly the samples of an unbroken read.
#[test]
fn a_seek_is_sample_exact() {
    for multiple in [1, 2, 16] {
        let bytes = 9_000 * multiple as usize + 3;
        let data = vec![noise(bytes, 1), noise(bytes, 2)];
        let mut src = Memory::new(DSD64 * multiple, data).open().unwrap();
        let frames = src.info().frames;
        assert_eq!(frames, (8 * bytes as u64).div_ceil(32 * u64::from(multiple)));
        let full = read_all(&mut src);
        assert_eq!(full.len() as u64, 2 * frames);
        for target in [1, 74, 1999, frames - 1, frames, 0] {
            assert_eq!(src.seek(target).unwrap(), target);
            assert!(read_all(&mut src) == full[2 * target as usize..], "x{multiple}: seek to {target}");
        }
        assert_eq!(src.seek(u64::MAX).unwrap(), frames);
        assert!(read_all(&mut src).is_empty());
    }
}

/// Two tracks that follow each other on a disc convert to the samples of the undivided one.
#[test]
fn neighbours_make_a_track_change_seamless() {
    for multiple in [2, 16] {
        let bytes = 12 * FRAME_BYTES_PER_CHANNEL;
        let split = 6 * FRAME_BYTES_PER_CHANNEL; // whole PCM frames at both rates
        let data = vec![noise(bytes, 3), noise(bytes, 4)];
        let track = |window| Memory::new(DSD64 * multiple, data.clone()).window(window).open().unwrap();
        let whole = read_all(&mut track(0..bytes));
        let mut second = track(split..bytes);
        let mut joined = read_all(&mut track(0..split));
        let at = joined.len();
        joined.extend(read_all(&mut second));
        assert!(joined == whole, "x{multiple}: split differs");
        second.seek(0).unwrap();
        assert!(read_all(&mut second) == whole[at..], "x{multiple}: seek back to the start differs");
    }
}

#[test]
fn every_length_and_channel_count_is_exact() {
    for channels in [1, 2, 6u64] {
        for bytes in [1, 8, 9, 8 * 2048 + 1] {
            let all: Vec<Vec<u8>> = (0..channels).map(|c| noise(bytes, c)).collect();
            let mut src = Memory::new(DSD64 * 2, all.clone()).open().unwrap();
            let pcm = read_all(&mut src);
            assert_eq!(pcm.len(), bytes.div_ceil(8) * channels as usize);
            // Each channel is what it is on its own.
            let last = all.len() - 1;
            let alone = read_all(&mut Memory::new(DSD64 * 2, vec![all[last].clone()]).open().unwrap());
            assert!(pcm.iter().skip(last).step_by(all.len()).eq(&alone));
        }
    }
    let empty = Memory::new(DSD64 * 2, vec![Vec::new()]).open();
    assert!(read_all(&mut empty.unwrap()).is_empty());
    let seven = Memory::new(DSD64 * 2, vec![vec![0x69; 8]; 7]).open();
    assert_eq!(seven.unwrap_err().to_string(), "unsupported: 7 DSD channels");
}

/// The idle pattern is silence, up to the end and past it, and full modulation is full scale.
#[test]
fn idle_is_silence_and_full_modulation_does_not_overshoot() {
    for multiple in MULTIPLES {
        let bytes = 2_000 * multiple as usize;
        let read =
            |value| read_all(&mut Memory::new(DSD64 * multiple, vec![vec![value; bytes]]).open().unwrap());
        assert!(read(0x69).iter().all(|s| s.abs() < 1e-7), "x{multiple}: idle is not silent");
        let full = read(0xFF);
        assert!(full.iter().all(|s| s.abs() <= 1.0));
        assert!((full[full.len() / 2] - 1.0).abs() < 1e-6);
    }
}

/// An input that ends before its declared length ends the track there, not in endless idle.
#[test]
fn a_short_input_ends_the_track() {
    let mut memory = Memory::new(DSD64 * 4, vec![noise(30_000, 9)]);
    memory.info.frames = u64::MAX / 2;
    let mut src = memory.open().unwrap();
    assert_eq!(read_all(&mut src).len(), 30_000 / 16);
    src.seek(100).unwrap();
    assert_eq!(read_all(&mut src).len(), 30_000 / 16 - 100);
}

#[test]
fn the_48_khz_family_comes_out_at_96_khz() {
    for multiple in MULTIPLES {
        let src = Memory::new(3_072_000 * multiple, vec![vec![0x69; 4000]]).open().unwrap();
        assert_eq!(src.info().rate, 96_000);
        assert_eq!(src.info().frames, 1000_u64.div_ceil(u64::from(multiple)));
        let name = format!("DFF, DSD{} (48 kHz family), 1 ch, converted to PCM 96 kHz", 64 * multiple);
        assert_eq!(src.info().describe(), name);
    }
}

#[test]
fn a_rate_without_a_filter_says_what_can_play_it() {
    for (rate, name) in [(DSD64 * 32, "DSD2048"), (DSD64 * 3, "DSD192"), (2_000_000, "DSD at 2000000 Hz")] {
        let error = Memory::new(rate, vec![vec![0x69; 8]]).open().unwrap_err().to_string();
        let want = format!("unsupported: {name} can only play on a DSD-capable DAC in this version");
        assert_eq!(error, want);
    }
}

/// The same bytes on every platform and build profile (CI runs this on all of them). A changed
/// value means changed audio: measure it again (AGENTS.md, audio quality gate).
#[test]
fn output_is_the_same_on_every_platform() {
    let hashes = MULTIPLES.map(|multiple| {
        let data = vec![noise(20_000 * multiple as usize, 7)];
        let pcm = read_all(&mut Memory::new(DSD64 * multiple, data).open().unwrap());
        pcm.iter()
            .flat_map(|s| s.to_le_bytes())
            .fold(0xCBF2_9CE4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3))
    });
    let want = [
        0x05F5_A303_62DF_6B49,
        0xF194_99C0_E7FE_8E6F,
        0xAD11_196D_9621_1D56,
        0x4296_4571_0AB7_49AB,
        0xA2A4_CE73_9E86_B3F6,
    ];
    assert_eq!(hashes, want, "{hashes:#018X?}");
}
