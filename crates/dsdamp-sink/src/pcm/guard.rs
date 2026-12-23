//! The true-peak guard: a look-ahead limiter for the PCM callback.
//!
//! A converter turns samples back into a curve, and that curve can rise above the samples it
//! passes through. The guard interpolates the curve between samples (its true peak), and where
//! it would pass [`GUARD_CEILING_DB`] it turns the level down beforehand and lets it come back
//! slowly. It runs last, after the equalizer and the volume, so it sees what the device gets.
//!
//! Per frame: the peak of every channel over the interval since the frame before gives the gain
//! that interval needs; a sliding minimum holds it for the look-ahead window; a slow release
//! lets it return; a moving average over the same window rounds the corners. Every value
//! averaged for a frame is at or below the gain that frame needs, so the average is too. One
//! gain serves all channels, so the image does not move. Gains are whole numbers (Q30) and the
//! average is a sum of them, so it cannot drift: a signal that never needs the guard comes out
//! bit for bit, only later by [`delay_frames`].
//!
//! The guard is off by default and then nothing here touches a sample. Switching it while
//! playing cross-fades between the plain and the delayed signal, so it does not click.
//!
//! Everything lives in memory allocated with the stream. The callback is the only writer of
//! the state; it uses atomics, does not allocate and does not lock.

use super::Shared;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

/// The level the true peak is held to, in dBTP. The 0.2 dB below full scale covers what the
/// interpolation can miss: at 352,800 points per second or more, a 20 kHz peak halfway between
/// two points reads 0.14 dB low.
pub const GUARD_CEILING_DB: f32 = -0.2;

/// Look-ahead, and the time a gain change is spread over.
const WINDOW_SECONDS: f64 = 0.001_5;
/// Time constant of the release.
const RELEASE_SECONDS: f64 = 0.2;
/// Frames of the cross-fade when the guard is switched while playing.
const FADE: u32 = 256;
/// Points per second at which the curve is checked, at least.
const CHECK_RATE: u32 = 352_800;
const MIN_WINDOW: u32 = 32;
const MAX_WINDOW: u32 = 1_536;
/// Interpolation points between two samples in [`KERNEL`]. Higher rates use every second,
/// fourth or eighth of them.
const PHASES: usize = 8;
/// Samples the interpolation looks at.
const TAPS: usize = 24;
/// Frames of the interpolation's own delay.
const HALF: u32 = TAPS as u32 / 2 - 1;
/// Frames in the delay line and the two gain rings. A power of two above
/// [`MAX_WINDOW`]` + `[`HALF`]` + 1`.
const RING: usize = 2_048;
const MASK: u32 = RING as u32 - 1;
/// Channels the guard can hold. A stream with more passes through unguarded.
const CHANNELS: usize = 8;
/// Unity gain.
const ONE: u32 = 1 << 30;

type Kernel = [[f32; TAPS]; PHASES - 1];

/// The interpolation filters, one per point between two samples. Made before the stream runs.
static KERNEL: OnceLock<Kernel> = OnceLock::new();

/// Zeroth-order modified Bessel function of the first kind, for the window.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..40 {
        term *= (x / (2.0 * f64::from(k))).powi(2);
        sum += term;
    }
    sum
}

/// A Kaiser-windowed sinc per point, each summing to one.
fn kernel() -> Kernel {
    const BETA: f64 = 5.0;
    let half = TAPS as f64 / 2.0;
    std::array::from_fn(|phase| {
        let at = f64::from(HALF) + (phase + 1) as f64 / PHASES as f64;
        let taps: [f64; TAPS] = std::array::from_fn(|tap| {
            let x = tap as f64 - at;
            let angle = std::f64::consts::PI * x;
            let window = bessel_i0(BETA * (1.0 - (x / half).powi(2)).max(0.0).sqrt()) / bessel_i0(BETA);
            angle.sin() / angle * window
        });
        let sum: f64 = taps.iter().sum();
        taps.map(|t| (t / sum) as f32)
    })
}

/// What the guard has done on the current stream.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct PeakGuardReport {
    /// The guard is working on the stream. False while it is off, and on a path it leaves alone.
    pub active: bool,
    /// Frames it turned down.
    pub limited_frames: u64,
    /// How far it turns the level down now, in decibels. `0` is untouched.
    pub reduction_db: f32,
    /// The furthest it has turned the level down.
    pub max_reduction_db: f32,
    /// The highest true peak that reached it, in dBTP. `None` before any sound did.
    pub true_peak_db: Option<f32>,
}

/// The guard's part of [`Shared`].
#[derive(Debug)]
pub(super) struct Guard {
    /// Set by the player.
    on: AtomicBool,
    window: AtomicU32,
    stride: AtomicU32,
    /// Share of the way back to unity per frame, as a fraction of 2^32.
    release: AtomicU32,

    // The callback's state.
    /// Look-ahead in use; `0` while the guard is idle.
    span: AtomicU32,
    /// Frames taken in.
    step: AtomicU32,
    /// Frames until the delay line holds nothing but the stream.
    filling: AtomicU32,
    /// `0` is the plain signal, [`FADE`] the guarded one.
    mix: AtomicU32,
    delay: Vec<AtomicU32>,
    /// The released gains being averaged, and their sum.
    gains: Vec<AtomicU32>,
    sum: AtomicU64,
    /// Candidates for the sliding minimum: rising gains and the steps they came in.
    queue: Vec<AtomicU32>,
    queue_steps: Vec<AtomicU32>,
    queue_head: AtomicU32,
    queue_len: AtomicU32,

    // The report.
    limited: AtomicU64,
    lowest: AtomicU32,
    peak: AtomicU32,
}

fn words(len: usize) -> Vec<AtomicU32> {
    std::iter::repeat_with(|| AtomicU32::new(0)).take(len).collect()
}

impl Default for Guard {
    fn default() -> Guard {
        Guard {
            on: AtomicBool::new(false),
            window: AtomicU32::new(0),
            stride: AtomicU32::new(1),
            release: AtomicU32::new(0),
            span: AtomicU32::new(0),
            step: AtomicU32::new(0),
            filling: AtomicU32::new(0),
            mix: AtomicU32::new(0),
            delay: words(RING * CHANNELS),
            gains: words(RING),
            sum: AtomicU64::new(0),
            queue: words(RING),
            queue_steps: words(RING),
            queue_head: AtomicU32::new(0),
            queue_len: AtomicU32::new(0),
            limited: AtomicU64::new(0),
            lowest: AtomicU32::new(ONE),
            peak: AtomicU32::new(0),
        }
    }
}

fn window_frames(rate: u32) -> u32 {
    ((f64::from(rate) * WINDOW_SECONDS).ceil() as u32).clamp(MIN_WINDOW, MAX_WINDOW)
}

/// Frames the guard holds the signal back at `rate`: about 1.75 ms at 44.1 kHz.
pub fn delay_frames(rate: u32) -> u32 {
    window_frames(rate) + HALF
}

/// Prepares the guard for a stream at `rate`. Not called by the callback.
pub(super) fn configure(shared: &Shared, rate: u32) {
    KERNEL.get_or_init(kernel);
    let guard = &shared.guard;
    let rate = rate.max(1);
    let mut points = 1;
    while points < PHASES as u32 && rate.saturating_mul(points) < CHECK_RATE {
        points *= 2;
    }
    guard.stride.store(PHASES as u32 / points, Relaxed);
    let share = 1.0 - (-1.0 / (f64::from(rate) * RELEASE_SECONDS)).exp();
    guard.release.store((share * 4_294_967_296.0) as u32, Relaxed);
    guard.window.store(window_frames(rate), Relaxed);
}

pub(super) fn set_on(shared: &Shared, on: bool) {
    shared.guard.on.store(on, Relaxed);
}

/// Whether [`run`] will look at the samples. The stages before it then leave overs to it.
pub(super) fn engaged(shared: &Shared, channels: usize) -> bool {
    let guard = &shared.guard;
    let ready = guard.window.load(Relaxed) != 0 && channels <= CHANNELS;
    ready && (guard.on.load(Relaxed) || guard.span.load(Relaxed) != 0)
}

pub(super) fn report(shared: &Shared) -> PeakGuardReport {
    let guard = &shared.guard;
    let span = guard.span.load(Relaxed);
    let peak = f32::from_bits(guard.peak.load(Relaxed));
    let db = |gain: f64| (-20.0 * gain.max(1e-6).log10()).max(0.0) as f32;
    let now = if span == 0 { 1.0 } else { guard.sum.load(Relaxed) as f64 / unity(span) as f64 };
    PeakGuardReport {
        active: guard.on.load(Relaxed) && span != 0,
        limited_frames: guard.limited.load(Relaxed),
        reduction_db: db(now),
        max_reduction_db: db(f64::from(guard.lowest.load(Relaxed)) / f64::from(ONE)),
        true_peak_db: (peak > 0.0).then(|| 20.0 * peak.log10()),
    }
}

/// The sum of `span` gains of one.
fn unity(span: u32) -> u64 {
    u64::from(span) * u64::from(ONE)
}

fn load(word: &AtomicU32) -> f32 {
    f32::from_bits(word.load(Relaxed))
}

/// The callback's copy of the state, for one call.
struct Pass<'a> {
    guard: &'a Guard,
    kernel: &'a Kernel,
    channels: usize,
    ceiling: f32,
    stride: usize,
    release: u64,
    span: u32,
    step: u32,
    sum: u64,
    released: u32,
    head: u32,
    len: u32,
    /// The last [`TAPS`] samples of each channel, oldest first.
    recent: [[f32; TAPS]; CHANNELS],
    peak: f32,
}

impl Pass<'_> {
    /// Takes `frame` in and returns the gain for the frame that leaves the delay line, out of
    /// [`unity`].
    fn advance(&mut self, frame: &[f32]) -> u64 {
        self.step = self.step.wrapping_add(1);
        let slot = (self.step & MASK) as usize * CHANNELS;
        for (channel, sample) in frame.iter().enumerate() {
            // Not a number would stay in the averages for good.
            let sample = if sample.is_finite() { *sample } else { 0.0 };
            self.guard.delay[slot + channel].store(sample.to_bits(), Relaxed);
            let recent = &mut self.recent[channel];
            recent.copy_within(1.., 0);
            recent[TAPS - 1] = sample;
        }
        let needed = self.needed();
        let held = self.hold(needed);
        self.released = if held <= self.released {
            held
        } else {
            let rise = (u64::from(held - self.released) * self.release) >> 32;
            // The last 0.35 dB at a steady pace, so unity is reached and not only approached.
            let rise = rise.max(self.release / 100).max(1);
            held.min(self.released + u32::try_from(rise).unwrap_or(0))
        };
        let gone = self.step.wrapping_sub(self.span) & MASK;
        let old = self.guard.gains[gone as usize].load(Relaxed);
        self.guard.gains[(self.step & MASK) as usize].store(self.released, Relaxed);
        self.sum = self.sum + u64::from(self.released) - u64::from(old);
        self.sum
    }

    /// The gain that keeps the newest interval the interpolation can see under the ceiling.
    fn needed(&mut self) -> u32 {
        let mut peak = 0.0f32;
        for recent in &self.recent[..self.channels] {
            peak = peak.max(recent[HALF as usize + 1].abs());
            for taps in self.kernel.iter().skip(self.stride - 1).step_by(self.stride) {
                let value: f32 = taps.iter().zip(recent).map(|(t, s)| t * s).sum();
                peak = peak.max(value.abs());
            }
        }
        self.peak = self.peak.max(peak);
        if peak > self.ceiling { (self.ceiling / peak * ONE as f32) as u32 } else { ONE }
    }

    /// The lowest of the last `span + 1` gains.
    fn hold(&mut self, gain: u32) -> u32 {
        let (values, steps) = (&self.guard.queue, &self.guard.queue_steps);
        while self.len > 0 {
            let last = (self.head.wrapping_add(self.len - 1) & MASK) as usize;
            if values[last].load(Relaxed) < gain {
                break;
            }
            self.len -= 1;
        }
        let tail = (self.head.wrapping_add(self.len) & MASK) as usize;
        values[tail].store(gain, Relaxed);
        steps[tail].store(self.step, Relaxed);
        self.len += 1;
        // The newest entry is never too old, so the queue never empties here.
        while self.step.wrapping_sub(steps[(self.head & MASK) as usize].load(Relaxed)) > self.span {
            self.head = self.head.wrapping_add(1);
            self.len -= 1;
        }
        values[(self.head & MASK) as usize].load(Relaxed)
    }
}

/// Clears the state for a stream that starts to be guarded.
fn engage(shared: &Shared) {
    let guard = &shared.guard;
    let span = guard.window.load(Relaxed);
    for word in &guard.delay {
        word.store(0, Relaxed);
    }
    for word in &guard.gains {
        word.store(ONE, Relaxed);
    }
    guard.sum.store(unity(span), Relaxed);
    guard.queue_head.store(0, Relaxed);
    guard.queue_len.store(0, Relaxed);
    guard.step.store(0, Relaxed);
    // Before the first frame nothing has been heard yet, so the delay is silence in front.
    // Later the plain signal plays on until the delay line has caught up.
    let fresh = shared.played_frames() == 0;
    guard.mix.store(if fresh { FADE } else { 0 }, Relaxed);
    guard.filling.store(if fresh { 0 } else { span + HALF + 1 }, Relaxed);
    guard.span.store(span, Relaxed);
}

/// Guards `out`, silence after the end of the ring included: that is when the last frames
/// leave the delay line. No allocation and no locks. Returns the samples clipped, which only a
/// cross-fade can leave over full scale.
pub(super) fn run(shared: &Shared, channels: usize, out: &mut [f32]) -> u64 {
    if !engaged(shared, channels) || channels == 0 {
        return 0;
    }
    let guard = &shared.guard;
    let Some(kernel) = KERNEL.get() else { return 0 };
    if guard.span.load(Relaxed) == 0 {
        engage(shared);
    }
    let on = guard.on.load(Relaxed);
    let span = guard.span.load(Relaxed);
    let step = guard.step.load(Relaxed);
    let mut pass = Pass {
        guard,
        kernel,
        channels,
        ceiling: 10f32.powf(GUARD_CEILING_DB / 20.0),
        stride: guard.stride.load(Relaxed) as usize,
        release: u64::from(guard.release.load(Relaxed)),
        span,
        step,
        sum: guard.sum.load(Relaxed),
        released: guard.gains[(step & MASK) as usize].load(Relaxed),
        head: guard.queue_head.load(Relaxed),
        len: guard.queue_len.load(Relaxed),
        recent: [[0.0; TAPS]; CHANNELS],
        peak: load(&guard.peak),
    };
    for (channel, recent) in pass.recent[..channels].iter_mut().enumerate() {
        for (age, sample) in recent.iter_mut().rev().enumerate() {
            let slot = (step.wrapping_sub(age as u32) & MASK) as usize;
            *sample = load(&guard.delay[slot * CHANNELS + channel]);
        }
    }
    let full = unity(span);
    let (mut mix, mut filling) = (guard.mix.load(Relaxed), guard.filling.load(Relaxed));
    let (mut limited, mut lowest, mut clipped) = (0u64, full, 0u64);
    for frame in out.chunks_exact_mut(channels) {
        let sum = pass.advance(frame);
        filling = filling.saturating_sub(1);
        if !on {
            mix = mix.saturating_sub(1);
        } else if filling == 0 {
            mix = (mix + 1).min(FADE);
        }
        if mix == 0 {
            clipped += clip(frame);
            continue;
        }
        if sum < full {
            limited += 1;
            lowest = lowest.min(sum);
        }
        let gain = (sum as f64 / full as f64) as f32;
        let slot = (pass.step.wrapping_sub(span + HALF) & MASK) as usize * CHANNELS;
        for (channel, sample) in frame.iter_mut().enumerate() {
            let mut held = load(&guard.delay[slot + channel]);
            if sum < full {
                held *= gain;
            }
            *sample = if mix == FADE {
                held
            } else {
                let share = mix as f32 / FADE as f32;
                *sample * (1.0 - share) + held * share
            };
        }
        if mix != FADE {
            clipped += clip(frame);
        }
    }
    let lowest = u32::try_from(lowest / u64::from(span)).unwrap_or(ONE);
    guard.lowest.store(guard.lowest.load(Relaxed).min(lowest), Relaxed);
    guard.limited.fetch_add(limited, Relaxed);
    guard.peak.store(pass.peak.to_bits(), Relaxed);
    guard.step.store(pass.step, Relaxed);
    guard.sum.store(pass.sum, Relaxed);
    guard.queue_head.store(pass.head, Relaxed);
    guard.queue_len.store(pass.len, Relaxed);
    guard.filling.store(filling, Relaxed);
    guard.mix.store(mix, Relaxed);
    if !on && mix == 0 {
        guard.span.store(0, Relaxed);
    }
    clipped
}

/// Clips `frame` to full scale and returns how many samples were over it.
fn clip(frame: &mut [f32]) -> u64 {
    let mut clipped = 0;
    for sample in frame {
        if sample.abs() > 1.0 {
            *sample = sample.clamp(-1.0, 1.0);
            clipped += 1;
        }
    }
    clipped
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;
