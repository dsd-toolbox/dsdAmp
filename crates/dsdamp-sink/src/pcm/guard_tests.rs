use super::*;
use crate::pcm::{EqSettings, Gain, fill};
use rtrb::RingBuffer;
use std::f64::consts::TAU;

/// Where two signals first differ, so a failure doesn't print them.
fn differ(a: &[f32], b: &[f32]) -> Option<usize> {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).position(|(a, b)| a.to_bits() != b.to_bits())
}

/// The true peak of one channel, measured another way than the guard does: 16 points between
/// samples through a 128-tap window.
fn true_peak(samples: &[f32]) -> f64 {
    const REACH: usize = 64;
    let mut peak = samples.iter().fold(0.0f64, |p, s| p.max(f64::from(*s).abs()));
    for at in REACH..samples.len().saturating_sub(REACH) {
        // Only near the top: the rest can't hold the peak.
        if f64::from(samples[at].abs().max(samples[at + 1].abs())) < peak * 0.6 {
            continue;
        }
        for point in 1..16 {
            let frac = f64::from(point) / 16.0;
            let mut value = 0.0;
            for tap in 0..2 * REACH {
                let x = tap as f64 - (REACH as f64 - 1.0) - frac;
                let angle = std::f64::consts::PI * x;
                let window = 0.5 + 0.5 * (angle / REACH as f64).cos();
                value += f64::from(samples[at + tap + 1 - REACH]) * angle.sin() / angle * window;
            }
            peak = peak.max(value.abs());
        }
    }
    peak
}

fn db(level: f64) -> f64 {
    20.0 * level.log10()
}

/// Plays interleaved `input` through the callback in periods of `period` frames.
fn play(shared: &Shared, input: &[f32], channels: usize, period: usize) -> Vec<f32> {
    let (mut producer, mut consumer) = RingBuffer::new(input.len().max(1));
    for sample in input {
        producer.push(*sample).unwrap();
    }
    let mut out = Vec::new();
    let mut buf = vec![0.0; period * channels];
    while consumer.slots() > 0 {
        fill(&mut consumer, shared, channels, &mut buf);
        out.extend_from_slice(&buf);
    }
    // The device keeps asking after the end.
    for _ in 0..(RING / period + 1) {
        fill(&mut consumer, shared, channels, &mut buf);
        out.extend_from_slice(&buf);
    }
    out
}

fn stream(rate: u32, on: bool) -> Shared {
    let shared = Shared::default();
    shared.configure_ramp(rate);
    set_on(&shared, on);
    shared
}

fn sine(rate: u32, hz: f64, phase: f64, level: f64, frames: usize) -> Vec<f32> {
    (0..frames).map(|i| (level * (TAU * hz * i as f64 / f64::from(rate) + phase).sin()) as f32).collect()
}

/// Repeatable noise in `-level..level`.
fn noise(level: f32, len: usize) -> Vec<f32> {
    let mut state = 0x2545_F491u32;
    std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (f64::from(state) / f64::from(u32::MAX) * 2.0 - 1.0) as f32 * level
    })
    .take(len)
    .collect()
}

#[test]
fn a_signal_below_the_ceiling_is_only_delayed() {
    for rate in [44_100, 48_000, 96_000, 192_000, 384_000, 768_000] {
        let input = noise(0.3, 16_000);
        let shared = stream(rate, true);
        let out = play(&shared, &input, 2, 480);
        let delay = delay_frames(rate) as usize * 2;
        assert!(out[..delay].iter().all(|s| *s == 0.0));
        assert_eq!(differ(&out[delay..delay + input.len()], &input[..]), None, "{rate}");
        let report = shared.guard_report();
        assert!(report.active);
        assert_eq!((report.limited_frames, report.max_reduction_db), (0, 0.0));
        assert_eq!(shared.clipped_samples(), 0);
    }
}

#[test]
fn off_changes_nothing() {
    let input = noise(1.5, 8_000);
    let shared = stream(44_100, false);
    let out = play(&shared, &input, 2, 512);
    assert_eq!(differ(&out[..input.len()], &input[..]), None);
    assert_eq!(shared.guard_report(), PeakGuardReport::default());
}

#[test]
fn the_true_peak_stays_below_full_scale() {
    // A quarter of the rate, 45 degrees off: samples at 0.7071 of the curve's peak.
    for (rate, hz, phase) in [
        (44_100, 11_025.0, TAU / 8.0),
        (44_100, 997.0, 0.0),
        (44_100, 19_997.0, 0.3),
        (48_000, 60.0, 0.0),
        (96_000, 19_997.0, 0.3),
        (192_000, 19_997.0, 0.3),
        (352_800, 19_997.0, 0.3),
    ] {
        let mut input = sine(rate, hz, phase, 1.9, 12_000);
        // A tone that starts or ends all at once rises above itself.
        for at in 0..4_000 {
            let share = (0.5 - 0.5 * (TAU * at as f64 / 8_000.0).cos()) as f32;
            input[at] *= share;
            input[11_999 - at] *= share;
        }
        let shared = stream(rate, true);
        let out = play(&shared, &input, 1, 512);
        let peak = db(true_peak(&out));
        assert!(peak < 0.0, "{rate} Hz, {hz} Hz tone: {peak:.3} dBTP");
        assert!(peak > -1.0, "{rate} Hz, {hz} Hz tone turned down too far: {peak:.3} dBTP");
        assert_eq!(shared.clipped_samples(), 0);
        let report = shared.guard_report();
        assert!((report.max_reduction_db - 5.8).abs() < 0.3, "{report:?}");
        assert!((f64::from(report.true_peak_db.unwrap()) - db(1.9)).abs() < 0.2, "{report:?}");
    }
}

#[test]
fn a_peak_between_samples_is_seen_when_no_sample_is_over() {
    let input = sine(44_100, 11_025.0, TAU / 8.0, 1.3, 12_000);
    assert!(input.iter().all(|s| s.abs() < 0.93));
    let shared = stream(44_100, true);
    let out = play(&shared, &input, 1, 512);
    assert!(shared.guard_report().limited_frames > 0);
    assert!(true_peak(&out) < 1.0);
}

/// Forty tones of random phase from 200 Hz to 19.7 kHz, with sudden loud parts.
fn dense(rate: u32, frames: usize) -> Vec<f32> {
    let phases = noise(std::f32::consts::PI, 40);
    let mut out = vec![0.0f32; frames];
    for (tone, phase) in phases.iter().enumerate() {
        let hz = 200.0 + 500.0 * tone as f64;
        for (sum, s) in out.iter_mut().zip(sine(rate, hz, f64::from(*phase), 0.4, frames)) {
            *sum += s;
        }
    }
    out
}

#[test]
fn dense_music_like_signals_stay_below_full_scale() {
    for rate in [44_100, 96_000] {
        let input = dense(rate, 20_000);
        assert!(db(true_peak(&input)) > 9.0);
        let shared = stream(rate, true);
        let out = play(&shared, &input, 1, 333);
        // Up to where the input is cut off, which is a click of its own.
        let peak = db(true_peak(&out[..20_000]));
        assert!(peak < 0.0, "{rate} Hz: {peak:.3} dBTP");
    }
}

#[test]
fn white_noise_and_single_clicks_are_held_too() {
    let mut input = vec![0.0f32; 1_000];
    input.extend(noise(3.0, 6_000));
    input.extend(vec![0.1; 3_000]);
    input.push(4.0);
    input.extend(vec![0.1; 3_000]);
    let shared = stream(44_100, true);
    let out = play(&shared, &input, 1, 333);
    let peak = db(true_peak(&out));
    // Sound right up to half the rate is more than the check points are made for.
    assert!(peak < 0.5, "{peak:.3} dBTP");
    assert!(out.iter().all(|s| s.abs() <= 1.0));
}

#[test]
fn the_period_length_does_not_matter() {
    let input: Vec<f32> = noise(2.0, 9_000);
    let whole = play(&stream(48_000, true), &input, 2, 4_500);
    for period in [1, 7, 64, 1_024] {
        let out = play(&stream(48_000, true), &input, 2, period);
        let len = input.len();
        assert_eq!(differ(&out[..len], &whole[..len]), None, "{period}");
    }
}

#[test]
fn all_channels_get_one_gain() {
    let loud = sine(48_000, 500.0, 0.0, 1.8, 6_000);
    let quiet = noise(0.2, 6_000);
    let input: Vec<f32> = loud.iter().zip(&quiet).flat_map(|(l, q)| [*l, *q]).collect();
    let shared = stream(48_000, true);
    let out = play(&shared, &input, 2, 256);
    let delay = delay_frames(48_000) as usize;
    for (at, (l, q)) in loud.iter().zip(&quiet).enumerate().skip(100) {
        let frame = &out[(at + delay) * 2..];
        if l.abs() > 0.1 && q.abs() > 0.01 {
            assert!((frame[0] / l - frame[1] / q).abs() < 1e-5, "{at}");
        }
    }
}

#[test]
fn it_lets_go_and_reaches_unity_again() {
    let mut input = vec![1.5f32; 2_000];
    let tail = noise(0.2, 120_000);
    input.extend(&tail);
    let shared = stream(44_100, true);
    let out = play(&shared, &input, 1, 512);
    let delay = delay_frames(44_100) as usize;
    let last = 20_000;
    let end = delay + input.len();
    assert_eq!(differ(&out[end - last..end], &tail[tail.len() - last..]), None);
    assert_eq!(shared.guard_report().reduction_db, 0.0);
    assert!(shared.guard_report().max_reduction_db > 3.0);
}

#[test]
fn it_catches_equalizer_boosts_the_callback_would_clip() {
    let boost = EqSettings { preamp_db: 9.0, ..EqSettings::default() };
    let input = sine(44_100, 997.0, 0.0, 0.9, 20_000);
    for on in [false, true] {
        let shared = stream(44_100, on);
        shared.install_eq(boost);
        shared.install_gain(Gain { volume_db: -1.0, guard: on, ..Gain::default() });
        let out = play(&shared, &input, 1, 512);
        assert_eq!(shared.clipped_samples() > 0, !on);
        // A limited sine is still a sine: the steady part follows the input at one gain.
        let delay = if on { delay_frames(44_100) as usize } else { 0 };
        let (a, b) = (&input[15_000..18_000], &out[15_000 + delay..18_000 + delay]);
        let dot = |x: &[f32], y: &[f32]| -> f64 {
            x.iter().zip(y).map(|(x, y)| f64::from(*x) * f64::from(*y)).sum()
        };
        let gain = dot(a, b) / dot(a, a);
        let rest: Vec<f32> = a.iter().zip(b).map(|(a, b)| b - *a * gain as f32).collect();
        let distortion = db((dot(&rest, &rest) / dot(b, b)).sqrt());
        assert!(if on { distortion < -50.0 } else { distortion > -20.0 }, "{on}: {distortion:.1} dB");
    }
}

#[test]
fn switching_while_playing_does_not_click() {
    let rate = 44_100;
    let input = sine(rate, 100.0, 0.0, 0.5, 30_000);
    let shared = stream(rate, false);
    let (mut producer, mut consumer) = RingBuffer::new(input.len());
    for sample in &input {
        producer.push(*sample).unwrap();
    }
    let mut out = Vec::new();
    let mut buf = [0.0f32; 500];
    for call in 0..60 {
        match call {
            10 | 40 | 45 => set_on(&shared, true),
            30 | 41 => set_on(&shared, false),
            _ => {}
        }
        assert_eq!(fill(&mut consumer, &shared, 1, &mut buf), 500);
        out.extend_from_slice(&buf);
    }
    // The tone itself moves 0.0072 per sample; the fade adds its share of the delay.
    let step = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(step < 0.02, "{step}");
    assert_eq!(differ(&out[..5_000], &input[..5_000]), None);
    let delay = delay_frames(rate) as usize;
    assert_eq!(differ(&out[10_000..15_000], &input[10_000 - delay..15_000 - delay]), None);
    assert_eq!(differ(&out[16_000..20_000], &input[16_000..20_000]), None);
}

#[test]
fn hostile_samples_do_not_stick() {
    let mut input = noise(0.2, 4_000);
    input[1_000] = f32::NAN;
    input[1_001] = f32::INFINITY;
    input[1_002] = f32::MAX;
    input[1_003] = f32::MIN;
    let tail = input[60..].to_vec();
    input.extend(noise(0.2, 150_000));
    let shared = stream(44_100, true);
    let out = play(&shared, &input, 1, 512);
    assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    let end = delay_frames(44_100) as usize + input.len();
    // Back from nearly silent to exactly unity.
    assert_eq!(differ(&out[end - 1_000..end], &input[input.len() - 1_000..]), None);
    assert!(!tail.is_empty());
}

#[test]
fn more_channels_than_it_holds_pass_through() {
    let input = noise(1.4, 9 * 500);
    let shared = stream(48_000, true);
    let out = play(&shared, &input, 9, 100);
    assert_eq!(differ(&out[..input.len()], &input[..]), None);
    assert!(!shared.guard_report().active);
}

#[test]
fn it_still_reports_after_being_switched_off() {
    let shared = stream(48_000, true);
    play(&shared, &sine(48_000, 1_000.0, 0.0, 1.5, 4_000), 1, 480);
    set_on(&shared, false);
    play(&shared, &[0.0; 960], 1, 480);
    let report = shared.guard_report();
    assert!(!report.active && report.limited_frames > 0 && report.reduction_db == 0.0);
}
