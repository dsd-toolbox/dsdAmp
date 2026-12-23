//! Equalizer and visualiser tap for the PCM callback.
//!
//! The callback ramps equalizer gains, runs peaking filters and clips only while a gain is
//! away from zero. It also stores a decimated window in memory allocated when the stream
//! shared state is built. Band levels are computed by [`read_visualiser`] on the caller
//! thread. Nothing here allocates or locks.

use super::Shared;
use std::sync::atomic::Ordering;

/// Peaking filters. Narrow enough to separate the ten bands (`1/√2` would be wider).
const Q: f32 = std::f32::consts::SQRT_2;
/// How long a full ±12 dB swing takes, matching the volume ramp.
const RAMP_SECONDS: f32 = 0.020;
/// Channels stored in the visualiser window. The engine plays at most two.
const STORED_CHANNELS: usize = 2;
/// Delay words: two channels, ten bands, one word each.
const DELAYS: usize = EQ_BANDS * STORED_CHANNELS;

/// Ten bands, low to high.
pub const EQ_BANDS: usize = 10;
/// Centre frequency of each band, in hertz.
pub const EQ_FREQUENCIES_HZ: [f32; EQ_BANDS] =
    [60.0, 170.0, 310.0, 600.0, 1_000.0, 3_000.0, 6_000.0, 12_000.0, 14_000.0, 16_000.0];
/// Lowest preamp or band gain, in decibels.
pub const EQ_MIN_DB: f32 = -12.0;
/// Highest preamp or band gain, in decibels.
pub const EQ_MAX_DB: f32 = 12.0;
/// Visualiser band levels, low to high.
pub const LEVEL_BANDS: usize = 16;
/// Frames kept in the decimated window.
pub const VIS_FRAMES: usize = 2048;

/// Preamp and ten band gains, in decibels. Zero leaves that stage out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqSettings {
    /// Decibels. `0` is unity and is not multiplied.
    pub preamp_db: f32,
    /// Decibels per band, low to high. `0` skips that filter.
    pub bands_db: [f32; EQ_BANDS],
}

impl Default for EqSettings {
    fn default() -> EqSettings {
        EqSettings { preamp_db: 0.0, bands_db: [0.0; EQ_BANDS] }
    }
}

/// The latest visualiser window. Empty when the output is not publishing PCM.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Visualiser {
    /// Interleaved frames, oldest first.
    pub samples: Vec<f32>,
    /// Linear magnitude of [`LEVEL_BANDS`] log-spaced bands, each clamped to `0..=1`.
    pub levels: [f32; LEVEL_BANDS],
    /// Sample rate of [`Self::samples`], after decimation.
    pub rate: u32,
    /// Channels in [`Self::samples`].
    pub channels: u16,
}

impl Default for Visualiser {
    fn default() -> Visualiser {
        Visualiser { samples: Vec::new(), levels: [0.0; LEVEL_BANDS], rate: 0, channels: 0 }
    }
}

pub(super) struct EqNow {
    target_preamp: f32,
    current_preamp: f32,
    target_band: [f32; EQ_BANDS],
    current_band: [f32; EQ_BANDS],
    step: f32,
    cos_w: [f32; EQ_BANDS],
    alpha: [f32; EQ_BANDS],
    band_ok: u16,
}

#[derive(Clone, Copy)]
struct Coeff {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    db: f32,
}

pub(super) fn blank_band_words() -> [std::sync::atomic::AtomicU32; EQ_BANDS] {
    std::array::from_fn(|_| std::sync::atomic::AtomicU32::new(0))
}

pub(super) fn blank_delay_words() -> [std::sync::atomic::AtomicU32; DELAYS] {
    std::array::from_fn(|_| std::sync::atomic::AtomicU32::new(0))
}

pub(super) fn blank_meter() -> Vec<std::sync::atomic::AtomicU32> {
    std::iter::repeat_with(|| std::sync::atomic::AtomicU32::new(0))
        .take(VIS_FRAMES * STORED_CHANNELS)
        .collect()
}

/// Coefficients, the decibel step and the visualiser window for `rate`.
pub(super) fn configure(shared: &Shared, rate: u32) {
    let rate = rate.max(1);
    let rate_f = rate as f32;
    let step = (EQ_MAX_DB - EQ_MIN_DB) / (rate_f * RAMP_SECONDS);
    let hop = (rate / 20 / VIS_FRAMES as u32).max(1);
    shared.generation.fetch_add(1, Ordering::Release);
    store_f32(&shared.eq_step, step);
    let mut ok = 0u16;
    for (band, &freq) in EQ_FREQUENCIES_HZ.iter().enumerate() {
        if freq >= rate_f * 0.5 {
            store_f32(&shared.cos_w[band], 1.0);
            store_f32(&shared.alpha[band], 0.0);
            continue;
        }
        let omega = std::f32::consts::TAU * freq / rate_f;
        let sin_w = omega.sin();
        store_f32(&shared.cos_w[band], omega.cos());
        store_f32(&shared.alpha[band], sin_w / (2.0 * Q));
        ok |= 1 << band;
    }
    shared.band_ok.store(ok, Ordering::Relaxed);
    shared.generation.fetch_add(1, Ordering::Release);
    shared.vis_gen.fetch_add(1, Ordering::Release);
    shared.vis_phase.store(0, Ordering::Relaxed);
    shared.vis_pos.store(0, Ordering::Relaxed);
    shared.vis_filled.store(0, Ordering::Relaxed);
    shared.vis_hop.store(hop, Ordering::Relaxed);
    shared.vis_rate.store(rate, Ordering::Relaxed);
    shared.vis_gen.fetch_add(1, Ordering::Release);
    shared.vis_on.store(true, Ordering::Release);
}

pub(super) fn write_eq(shared: &Shared, eq: EqSettings, snap: bool) {
    let preamp = clamp_db(eq.preamp_db);
    let mut bands = [0.0f32; EQ_BANDS];
    for (slot, db) in bands.iter_mut().zip(eq.bands_db) {
        *slot = clamp_db(db);
    }
    shared.generation.fetch_add(1, Ordering::Release);
    store_f32(&shared.target_preamp, preamp);
    for (word, db) in shared.target_band.iter().zip(bands) {
        store_f32(word, db);
    }
    if snap {
        store_f32(&shared.current_preamp, preamp);
        for (word, db) in shared.current_band.iter().zip(bands) {
            store_f32(word, db);
        }
        for word in shared.z1.iter().chain(shared.z2.iter()) {
            word.store(0, Ordering::Relaxed);
        }
    }
    shared.generation.fetch_add(1, Ordering::Release);
}

pub(super) fn load_eq(shared: &Shared) -> EqNow {
    let mut target_band = [0.0; EQ_BANDS];
    let mut current_band = [0.0; EQ_BANDS];
    let mut cos_w = [1.0; EQ_BANDS];
    let mut alpha = [0.0; EQ_BANDS];
    for band in 0..EQ_BANDS {
        target_band[band] = load_f32(&shared.target_band[band]);
        current_band[band] = load_f32(&shared.current_band[band]);
        cos_w[band] = load_f32(&shared.cos_w[band]);
        alpha[band] = load_f32(&shared.alpha[band]);
    }
    EqNow {
        target_preamp: load_f32(&shared.target_preamp),
        current_preamp: load_f32(&shared.current_preamp),
        target_band,
        current_band,
        step: load_f32(&shared.eq_step),
        cos_w,
        alpha,
        band_ok: shared.band_ok.load(Ordering::Relaxed),
    }
}

pub(super) fn eq_idle(eq: &EqNow) -> bool {
    zero_db(eq.target_preamp)
        && zero_db(eq.current_preamp)
        && eq.target_band.iter().chain(eq.current_band.iter()).all(|db| zero_db(*db))
}

/// Ramps `eq`, runs the filters and, with `clip`, clips. No allocation and no locks.
pub(super) fn apply_eq(
    shared: &Shared,
    seen: u64,
    eq: &mut EqNow,
    channels: usize,
    out: &mut [f32],
    clip: bool,
) {
    let channels = channels.max(1);
    let frames = out.len() / channels;
    if frames == 0 {
        return;
    }
    let mut z1 = load_delays(&shared.z1);
    let mut z2 = load_delays(&shared.z2);
    let mut coeff = [Coeff { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, db: f32::NAN }; EQ_BANDS];
    let mut clipped = 0u64;
    for frame in 0..frames {
        eq.current_preamp = super::approach(eq.current_preamp, eq.target_preamp, eq.step);
        for band in 0..EQ_BANDS {
            eq.current_band[band] = super::approach(eq.current_band[band], eq.target_band[band], eq.step);
        }
        let base = frame * channels;
        let width = channels.min(STORED_CHANNELS);
        let slot = &mut out[base..base + width];
        let mut shaped = apply_preamp(slot, eq.current_preamp);
        shaped |= apply_bands(slot, eq, &mut coeff, &mut z1, &mut z2);
        if clip && shaped {
            for sample in slot {
                if sample.abs() > 1.0 {
                    *sample = sample.clamp(-1.0, 1.0);
                    clipped += 1;
                }
            }
        }
    }
    shared.count_clipped(clipped);
    if shared.generation.load(Ordering::Acquire) == seen {
        store_f32(&shared.current_preamp, eq.current_preamp);
        for (word, db) in shared.current_band.iter().zip(eq.current_band) {
            store_f32(word, db);
        }
        store_delays(&shared.z1, &z1);
        store_delays(&shared.z2, &z2);
    }
}

/// Appends decimated frames from `samples`. No allocation and no locks.
pub(super) fn tap(shared: &Shared, channels: usize, samples: &[f32]) {
    if !shared.vis_on.load(Ordering::Relaxed) || channels == 0 || samples.is_empty() {
        return;
    }
    let hop = shared.vis_hop.load(Ordering::Relaxed);
    if hop == 0 || shared.vis.len() < VIS_FRAMES * STORED_CHANNELS {
        return;
    }
    shared.vis_gen.fetch_add(1, Ordering::Release);
    let mut phase = shared.vis_phase.load(Ordering::Relaxed);
    let mut pos = shared.vis_pos.load(Ordering::Relaxed) as usize;
    let mut filled = shared.vis_filled.load(Ordering::Relaxed);
    let width = channels.min(STORED_CHANNELS);
    let frames = samples.len() / channels;
    for frame in 0..frames {
        phase += 1;
        if phase < hop {
            continue;
        }
        phase = 0;
        let base = frame * channels;
        let dst = pos * STORED_CHANNELS;
        for channel in 0..STORED_CHANNELS {
            let sample = if channel < width { samples[base + channel] } else { 0.0 };
            store_f32(&shared.vis[dst + channel], sample);
        }
        pos = (pos + 1) % VIS_FRAMES;
        filled = filled.saturating_add(1).min(VIS_FRAMES as u32);
    }
    shared.vis_phase.store(phase, Ordering::Relaxed);
    shared.vis_pos.store(pos as u32, Ordering::Relaxed);
    shared.vis_filled.store(filled, Ordering::Relaxed);
    shared.vis_channels.store(width as u32, Ordering::Relaxed);
    shared.vis_gen.fetch_add(1, Ordering::Release);
}

pub fn read_visualiser(shared: &Shared) -> Visualiser {
    if !shared.vis_on.load(Ordering::Acquire) {
        return Visualiser::default();
    }
    for _ in 0..4 {
        let generation = shared.vis_gen.load(Ordering::Acquire);
        if generation % 2 != 0 {
            std::hint::spin_loop();
            continue;
        }
        let copied = copy_window(shared);
        if shared.vis_gen.load(Ordering::Acquire) == generation {
            return with_levels(copied);
        }
    }
    Visualiser::default()
}

struct Window {
    samples: Vec<f32>,
    rate: u32,
    channels: usize,
}

fn with_levels(window: Window) -> Visualiser {
    let levels = band_levels(&window.samples, window.channels, window.rate);
    Visualiser {
        samples: window.samples,
        levels,
        rate: window.rate,
        channels: u16::try_from(window.channels).unwrap_or(0),
    }
}

fn copy_window(shared: &Shared) -> Window {
    let filled = shared.vis_filled.load(Ordering::Relaxed) as usize;
    let hop = shared.vis_hop.load(Ordering::Relaxed).max(1);
    let rate = shared.vis_rate.load(Ordering::Relaxed) / hop;
    let channels = shared.vis_channels.load(Ordering::Relaxed).clamp(1, STORED_CHANNELS as u32) as usize;
    if filled == 0 || rate == 0 || shared.vis.len() < VIS_FRAMES * STORED_CHANNELS {
        return Window { samples: Vec::new(), rate: 0, channels: 0 };
    }
    let pos = shared.vis_pos.load(Ordering::Relaxed) as usize % VIS_FRAMES;
    let start = if filled < VIS_FRAMES { 0 } else { pos };
    let mut samples = Vec::with_capacity(filled * channels);
    for step in 0..filled {
        let frame = (start + step) % VIS_FRAMES;
        let dst = frame * STORED_CHANNELS;
        for channel in 0..channels {
            samples.push(load_f32(&shared.vis[dst + channel]));
        }
    }
    Window { samples, rate, channels }
}

fn band_levels(samples: &[f32], channels: usize, rate: u32) -> [f32; LEVEL_BANDS] {
    let channels = channels.max(1);
    let frames = samples.len() / channels;
    if frames < 32 || rate == 0 {
        return [0.0; LEVEL_BANDS];
    }
    let centers = level_centers(rate);
    let mut levels = [0.0; LEVEL_BANDS];
    let mut channel_samples = Vec::with_capacity(frames);
    for channel in 0..channels {
        channel_samples.clear();
        for frame in 0..frames {
            channel_samples.push(samples[frame * channels + channel]);
        }
        for (band, freq) in centers.into_iter().enumerate() {
            levels[band] = f32::max(levels[band], goertzel(&channel_samples, freq, rate as f32));
        }
    }
    levels
}

fn level_centers(rate: u32) -> [f32; LEVEL_BANDS] {
    let nyquist = rate as f32 * 0.5;
    let low = 30.0;
    let high = (nyquist * 0.9).max(low + 1.0);
    let span = (high / low).ln();
    let mut centers = [0.0; LEVEL_BANDS];
    for (band, center) in centers.iter_mut().enumerate() {
        let t = (band as f32 + 0.5) / LEVEL_BANDS as f32;
        *center = low * (t * span).exp();
    }
    centers
}

fn goertzel(samples: &[f32], freq: f32, rate: f32) -> f32 {
    let n = samples.len();
    if n == 0 || freq <= 0.0 || freq >= rate * 0.5 {
        return 0.0;
    }
    let coeff = 2.0 * (std::f32::consts::TAU * freq / rate).cos();
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    for sample in samples {
        let s0 = *sample + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    let magnitude = power.max(0.0).sqrt() / (n as f32 * 0.5);
    magnitude.clamp(0.0, 1.0)
}

fn apply_preamp(frame: &mut [f32], db: f32) -> bool {
    if zero_db(db) {
        return false;
    }
    let gain = 10f32.powf(db / 20.0);
    for sample in frame {
        *sample *= gain;
    }
    true
}

fn apply_bands(
    frame: &mut [f32],
    eq: &EqNow,
    coeff: &mut [Coeff; EQ_BANDS],
    z1: &mut [f32; DELAYS],
    z2: &mut [f32; DELAYS],
) -> bool {
    let mut shaped = false;
    for band in 0..EQ_BANDS {
        let live = eq.band_ok & (1 << band) != 0;
        let db = eq.current_band[band];
        if !live || zero_db(db) {
            for channel in 0..frame.len() {
                z1[channel * EQ_BANDS + band] = 0.0;
                z2[channel * EQ_BANDS + band] = 0.0;
            }
            continue;
        }
        if coeff[band].db != db {
            coeff[band] = peaking(eq.cos_w[band], eq.alpha[band], db);
        }
        let c = coeff[band];
        for (channel, sample) in frame.iter_mut().enumerate() {
            let index = channel * EQ_BANDS + band;
            let (y, next1, next2) = biquad(*sample, c, z1[index], z2[index]);
            *sample = y;
            z1[index] = next1;
            z2[index] = next2;
        }
        shaped = true;
    }
    shaped
}

fn peaking(cos_w: f32, alpha: f32, db: f32) -> Coeff {
    let a = 10f32.powf(db / 40.0);
    let a0 = 1.0 + alpha / a;
    Coeff {
        b0: (1.0 + alpha * a) / a0,
        b1: (-2.0 * cos_w) / a0,
        b2: (1.0 - alpha * a) / a0,
        a1: (-2.0 * cos_w) / a0,
        a2: (1.0 - alpha / a) / a0,
        db,
    }
}

fn biquad(x: f32, c: Coeff, z1: f32, z2: f32) -> (f32, f32, f32) {
    let y = c.b0 * x + z1;
    let next1 = c.b1 * x - c.a1 * y + z2;
    let next2 = c.b2 * x - c.a2 * y;
    (y, next1, next2)
}

fn clamp_db(db: f32) -> f32 {
    if db.is_finite() { db.clamp(EQ_MIN_DB, EQ_MAX_DB) } else { 0.0 }
}

fn zero_db(db: f32) -> bool {
    db.to_bits() == 0.0f32.to_bits()
}

fn load_f32(word: &std::sync::atomic::AtomicU32) -> f32 {
    f32::from_bits(word.load(Ordering::Relaxed))
}

fn store_f32(word: &std::sync::atomic::AtomicU32, value: f32) {
    word.store(value.to_bits(), Ordering::Relaxed);
}

fn load_delays(words: &[std::sync::atomic::AtomicU32; DELAYS]) -> [f32; DELAYS] {
    let mut out = [0.0; DELAYS];
    for (slot, word) in out.iter_mut().zip(words) {
        *slot = load_f32(word);
    }
    out
}

fn store_delays(words: &[std::sync::atomic::AtomicU32; DELAYS], values: &[f32; DELAYS]) {
    for (word, value) in words.iter().zip(values) {
        store_f32(word, *value);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Gain, Shared, fill};
    use super::{EQ_FREQUENCIES_HZ, EqSettings, level_centers};
    use rtrb::RingBuffer;

    fn reset_shaped() {
        super::super::SHAPED_CALLS.with(|calls| calls.set(0));
    }

    fn shaped() -> u64 {
        super::super::SHAPED_CALLS.with(std::cell::Cell::get)
    }

    fn play(shared: &Shared, channels: usize, input: &[f32]) -> Vec<f32> {
        let (mut producer, mut consumer) = RingBuffer::new(input.len().max(8).saturating_mul(2));
        for sample in input {
            producer.push(*sample).unwrap();
        }
        let mut out = vec![0.0; input.len()];
        assert_eq!(fill(&mut consumer, shared, channels, &mut out), input.len() / channels);
        out
    }

    fn rms(samples: &[f32]) -> f32 {
        let n = samples.len().max(1) as f32;
        (samples.iter().map(|v| v * v).sum::<f32>() / n).sqrt()
    }

    #[test]
    fn zero_eq_does_not_enter_the_shaper() {
        reset_shaped();
        let shared = Shared::default();
        shared.install_eq(EqSettings::default());
        let out = play(&shared, 2, &[0.25, -0.5, 0.125, 0.75]);
        assert_eq!(out, [0.25, -0.5, 0.125, 0.75]);
        assert_eq!(shaped(), 0);
    }

    #[test]
    fn preamp_scales_exactly_and_a_boost_clips() {
        reset_shaped();
        let shared = Shared::default();
        shared.install_eq(EqSettings { preamp_db: -6.0, ..EqSettings::default() });
        let scale = 10f32.powf(-6.0 / 20.0);
        let out = play(&shared, 1, &[0.5, -0.25]);
        assert!((out[0] - 0.5 * scale).abs() < 1e-6);
        assert!((out[1] - -0.25 * scale).abs() < 1e-6);
        assert_eq!(shaped(), 1);

        reset_shaped();
        let shared = Shared::default();
        shared.install_eq(EqSettings { preamp_db: 12.0, ..EqSettings::default() });
        let out = play(&shared, 1, &[0.9, -0.9, 0.1]);
        assert_eq!(out[0], 1.0);
        assert_eq!(out[1], -1.0);
        assert!((out[2] - 0.1 * 10f32.powf(12.0 / 20.0)).abs() < 1e-5);
    }

    #[test]
    fn disabled_gain_skips_the_equalizer() {
        reset_shaped();
        let shared = Shared::default();
        shared.install_gain(Gain { enabled: false, ..Gain::default() });
        shared.install_eq(EqSettings { preamp_db: 12.0, ..EqSettings::default() });
        let out = play(&shared, 1, &[0.25, -0.5]);
        assert_eq!(out, [0.25, -0.5]);
        assert_eq!(shaped(), 0);
    }

    #[test]
    fn a_band_at_its_frequency_moves_rms_and_zero_bands_do_not() {
        let rate = 44_100u32;
        let freq = EQ_FREQUENCIES_HZ[4];
        let mut input = Vec::with_capacity(4_096);
        for i in 0..4_096 {
            input.push(0.05 * (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin());
        }
        let shared = Shared::default();
        shared.configure_ramp(rate);
        shared.install_eq(EqSettings { preamp_db: 0.0, bands_db: [0.0; 10] });
        let dry = play(&shared, 1, &input);
        assert_eq!(dry, input);

        let mut bands = [0.0; 10];
        bands[4] = 12.0;
        shared.install_eq(EqSettings { preamp_db: 0.0, bands_db: bands });
        let wet = play(&shared, 1, &input);
        let ratio = rms(&wet[2_048..]) / rms(&dry[2_048..]);
        let expect = 10f32.powf(12.0 / 20.0);
        assert!((ratio - expect).abs() < 0.15, "{ratio} vs {expect}");

        bands[4] = -12.0;
        shared.install_eq(EqSettings { preamp_db: 0.0, bands_db: bands });
        let cut = play(&shared, 1, &input);
        let ratio = rms(&cut[2_048..]) / rms(&dry[2_048..]);
        let expect = 10f32.powf(-12.0 / 20.0);
        assert!((ratio - expect).abs() < 0.05, "{ratio} vs {expect}");
    }

    #[test]
    fn the_meter_stores_decimated_frames_without_shaping() {
        reset_shaped();
        let shared = Shared::default();
        shared.configure_ramp(352_800);
        let mut input = Vec::with_capacity(32);
        for i in 0..32 {
            input.push(i as f32);
        }
        let out = play(&shared, 1, &input);
        assert_eq!(out, input);
        assert_eq!(shaped(), 0);
        let vis = shared.copy_visualiser();
        assert_eq!(vis.channels, 1);
        assert_eq!(vis.samples, vec![7.0, 15.0, 23.0, 31.0]);
    }

    #[test]
    fn goertzel_peaks_on_the_matching_band() {
        let rate = 44_100u32;
        let centers = level_centers(rate);
        let band = 5usize;
        let mut input = Vec::with_capacity(2_048);
        for i in 0..2_048 {
            input.push(0.5 * (std::f32::consts::TAU * centers[band] * i as f32 / rate as f32).sin());
        }
        let shared = Shared::default();
        shared.configure_ramp(rate);
        let _ = play(&shared, 1, &input);
        let vis = shared.copy_visualiser();
        let loudest = vis.levels.iter().enumerate().max_by(|a, b| a.1.partial_cmp(b.1).unwrap()).unwrap().0;
        assert_eq!(loudest, band);
        assert!(vis.levels[band] > 0.25, "{}", vis.levels[band]);
    }
}
