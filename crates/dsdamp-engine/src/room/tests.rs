use super::stage::RoomStage;
use super::*;
use dsd2pcm::io::DsdWrite as _;
use dsd2pcm::wav::{WavFormat, WavWriter};
use std::fs::File;
use std::io::BufWriter;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dsdamp-room-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A 32-bit float WAV of interleaved `samples`.
fn write_ir(path: &Path, rate: u32, channels: u16, samples: &[f32]) {
    let raw: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let out = BufWriter::new(File::create(path).unwrap());
    let mut w = WavWriter::new(out, WavFormat::F32, channels, rate).unwrap();
    w.write_raw(&raw).unwrap();
    w.finish().unwrap();
}

fn filter(name: &str, rate: u32, channels: u16, samples: &[f32]) -> RoomFilter {
    let dir = scratch(name);
    let path = dir.join("ir.wav");
    write_ir(&path, rate, channels, samples);
    let f = RoomFilter::open(&path).unwrap();
    let _ = std::fs::remove_dir_all(dir);
    f
}

/// Deterministic noise in -0.5..0.5.
fn noise(n: usize, mut seed: u32) -> Vec<f32> {
    (0..n)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (f64::from(seed) / f64::from(u32::MAX) - 0.5) as f32
        })
        .collect()
}

/// A decaying response whose largest value is at `peak`.
fn response(len: usize, peak: usize, seed: u32) -> Vec<f32> {
    let mut h: Vec<f32> = noise(len, seed)
        .into_iter()
        .enumerate()
        .map(|(i, v)| v * 0.2 * (-(i.abs_diff(peak) as f32) / (len as f32 / 6.0)).exp())
        .collect();
    h[peak] = 0.8;
    h
}

fn run(f: &RoomFilter, rate: u32, channels: usize, input: &[f32], chunk: usize) -> Vec<f32> {
    let mut stage = RoomStage::new(&f.for_stream(rate, channels).unwrap()).unwrap();
    let mut out = Vec::new();
    for part in input.chunks(chunk * channels) {
        stage.push(part, &mut out).unwrap();
    }
    stage.finish(&mut out).unwrap();
    out
}

/// The convolution written out, with the response's peak at time zero.
fn direct(h: &[f32], delay: usize, x: &[f32]) -> Vec<f64> {
    (0..x.len())
        .map(|n| {
            let last = n + delay;
            (0..h.len().min(last + 1))
                .filter(|k| last - k < x.len())
                .map(|k| f64::from(h[k]) * f64::from(x[last - k]))
                .sum()
        })
        .collect()
}

#[test]
fn a_unit_impulse_is_transparent() {
    let mut h = vec![0.0; 3000];
    h[700] = 1.0;
    let f = filter("unit", 44_100, 1, &h);
    assert!(f.peak_gain_db().abs() < 1e-9);
    let x = noise(2 * 10_000, 1);
    // The delay of 700 is gone and every sample is back to the bit.
    assert_eq!(run(&f, 44_100, 2, &x, 777), x);
}

#[test]
fn matches_the_direct_convolution_whatever_the_chunks() {
    // Lengths either side of a partition, and one that uses several.
    for (len, peak) in [(1, 0), (1023, 5), (1024, 1023), (1025, 0), (5000, 1500)] {
        let h = response(len, peak, 7);
        let f = filter(&format!("direct-{len}"), 44_100, 1, &h);
        let x = noise(6000, 3);
        let want = direct(&h, peak, &x);
        let got = run(&f, 44_100, 1, &x, 4096);
        assert_eq!(got.len(), x.len());
        // Nothing beyond the rounding of the result to f32 (half a unit in the last place).
        for (g, w) in got.iter().zip(&want) {
            assert!((f64::from(*g) - w).abs() <= w.abs() * 2f64.powi(-24) + 1e-13, "{len} taps: {g} for {w}");
        }
        for chunk in [1, 333, 6000] {
            assert_eq!(run(&f, 44_100, 1, &x, chunk), got, "chunks of {chunk}");
        }
    }
}

#[test]
fn channels_get_their_own_response_and_a_shared_delay() {
    let (left, right) = (response(2000, 100, 1), response(2000, 130, 2));
    let both: Vec<f32> = left.iter().zip(&right).flat_map(|(l, r)| [*l, *r]).collect();
    let f = filter("stereo", 48_000, 2, &both);
    assert_eq!((f.channels(), f.len(), f.rate()), (2, 2000, 48_000));
    let (a, b) = (noise(3000, 5), noise(3000, 6));
    let x: Vec<f32> = a.iter().zip(&b).flat_map(|(l, r)| [*l, *r]).collect();
    let got = run(&f, 48_000, 2, &x, 512);
    let close = |c: usize, want: Vec<f64>| {
        got.iter().skip(c).step_by(2).zip(want).all(|(g, w)| (f64::from(*g) - w).abs() < 1e-7)
    };
    assert!(close(0, direct(&left, 100, &a)));
    // The right channel stays 30 samples later than the left, as measured.
    assert!(close(1, direct(&right, 100, &b)));
    // Mono: the mean of the two, since both speakers play it.
    let mean: Vec<f32> = left.iter().zip(&right).map(|(l, r)| (l + r) / 2.0).collect();
    let mono = run(&f, 48_000, 1, &a, 512);
    let want = direct(&mean, 100, &a);
    assert!(mono.iter().zip(want).all(|(g, w)| (f64::from(*g) - w).abs() < 1e-7));
    // A third channel has no response and passes, in time with the others.
    let three: Vec<f32> = a.iter().flat_map(|s| [0.0, 0.0, *s]).collect();
    let third: Vec<f32> = run(&f, 48_000, 3, &three, 512).into_iter().skip(2).step_by(3).collect();
    assert_eq!(third, a);
}

#[test]
fn a_reset_forgets_the_audio_before_it() {
    let f = filter("reset", 44_100, 1, &response(4000, 50, 9));
    let x = noise(5000, 4);
    let fresh = run(&f, 44_100, 1, &x, 1000);
    let mut stage = RoomStage::new(&f.for_stream(44_100, 1).unwrap()).unwrap();
    let mut out = Vec::new();
    stage.push(&noise(3333, 8), &mut out).unwrap();
    stage.reset();
    out.clear();
    stage.push(&x, &mut out).unwrap();
    stage.finish(&mut out).unwrap();
    assert_eq!(out, fresh);
}

/// Magnitude of `h` at `hz`, in decibels, and its phase with sample `delay` as time zero.
fn at(h: &[f64], delay: usize, hz: f64, rate: u32) -> (f64, f64) {
    let w = std::f64::consts::TAU * hz / f64::from(rate);
    let (mut re, mut im) = (0.0, 0.0);
    for (i, v) in h.iter().enumerate() {
        let t = i as f64 - delay as f64;
        re += v * (w * t).cos();
        im -= v * (w * t).sin();
    }
    (10.0 * (re * re + im * im).log10(), im.atan2(re))
}

#[test]
fn a_response_at_another_rate_keeps_its_magnitude() {
    // A minimum-phase-like response: it starts at full height, the hard case for resampling.
    let h: Vec<f32> = (0..2000).map(|i| 0.5 * (-(i as f32) / 40.0).exp() * (i as f32 / 9.0).cos()).collect();
    let f = filter("rates", 44_100, 1, &h);
    let own: Vec<f64> = h.iter().map(|v| f64::from(*v)).collect();
    let mut worst = 0.0f64;
    for rate in [48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000] {
        let taps = f.for_stream(rate, 1).unwrap();
        let stream = taps.taps[0].as_ref().unwrap();
        for hz in [20.0, 100.0, 1000.0, 5000.0, 10_000.0, 18_000.0] {
            let (want, phase) = at(&own, 0, hz, 44_100);
            let (got, got_phase) = at(stream, taps.delay, hz, rate);
            worst = worst.max((got - want).abs());
            // Time zero falls on a sample of the stream, so nothing is shifted.
            let turn = (got_phase - phase).rem_euclid(std::f64::consts::TAU);
            let turn = turn.min(std::f64::consts::TAU - turn);
            assert!(turn < 1e-3, "{hz} Hz at {rate}: {turn}");
        }
    }
    println!("worst magnitude error {worst:.6} dB");
    assert!(worst < 0.01, "{worst} dB");
}

#[test]
fn a_conversion_gets_the_filter_at_a_rate_it_has() {
    let h = response(1000, 10, 3);
    let f = filter("conversion", 44_100, 1, &h);
    for (input, rate) in [
        (44_100, 44_100),
        (48_000, 44_100),
        (88_200, 88_200),
        (96_000, 88_200),
        (384_000, 352_800),
        (2_822_400, 352_800),
        (11_289_600, 352_800),
    ] {
        let room = f.for_conversion(input).unwrap();
        assert_eq!(room.rate(), rate, "input {input}");
        assert!((room.peak_gain_db() - f.peak_gain_db()).abs() < 0.3, "input {input}");
        // dsd-upsample takes it.
        use dsd_upsample::{InputFormat, Options, Output, Stream};
        let mut opts = Options::new(Output::Dsd { mult: 128 });
        opts.room = Some(room);
        let format = if input > 1_000_000 {
            InputFormat::Dsd { rate: input }
        } else {
            InputFormat::Pcm { rate: input }
        };
        Stream::new(format, 2, &opts).unwrap();
    }
    assert!(f.for_conversion(22_050).is_err());
    // A 96 kHz response keeps what it has above 22 kHz, at the family's 88.2 kHz.
    let high = filter("conversion-96", 96_000, 1, &h);
    assert_eq!(high.for_conversion(44_100).unwrap().rate(), 88_200);
    // Too long once resampled for DSD input: an error, not a shortened filter.
    let long = filter("conversion-long", 44_100, 1, &response(20_000, 10, 3));
    assert!(long.for_conversion(44_100).is_ok());
    let error = long.for_conversion(2_822_400).unwrap_err().to_string();
    assert!(error.contains("131072"), "{error}");
}

#[test]
fn unusable_files_are_refused() {
    let dir = scratch("refused");
    let path = dir.join("ir.wav");
    let refused = |why: &str| {
        let error = RoomFilter::open(&path).unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
    };
    write_ir(&path, 44_100, 1, &[0.0; 64]);
    refused("all zeros");
    write_ir(&path, 22_050, 1, &[1.0]);
    refused("22050 Hz");
    write_ir(&path, 44_100, 1, &vec![0.1; MAX_TAPS + 1]);
    refused("131073 taps");
    write_ir(&path, 44_100, 1, &[]);
    refused("taps");
    let dsf = dir.join("tone.dsf");
    let out = BufWriter::new(File::create(&dsf).unwrap());
    let mut w = dsd2pcm::dsf::DsfWriter::new(out, 1, 2_822_400, None).unwrap();
    w.write_bytes(&[vec![0x69; 64]]).unwrap();
    w.finish(512).unwrap();
    assert!(RoomFilter::open(&dsf).unwrap_err().to_string().contains("not DSD"));
    std::fs::write(&path, b"RIFF\xFF\xFF\xFF\xFFWAVEfmt ").unwrap();
    assert!(RoomFilter::open(&path).is_err());
    assert!(RoomFilter::open(&dir).is_err());
    assert!(RoomFilter::open(&dir.join("missing.wav")).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_long_filter_keeps_up() {
    // The longest response the reader takes, on a stereo stream. Not a benchmark: it shows
    // the block size and the partition count stay bounded.
    let f = filter("long", 44_100, 1, &response(MAX_TAPS, 1000, 2));
    let x = noise(2 * 44_100, 1);
    let started = std::time::Instant::now();
    assert_eq!(run(&f, 44_100, 2, &x, 1024).len(), x.len());
    println!("1 s of stereo through {MAX_TAPS} taps, set-up included: {:?}", started.elapsed());
}
