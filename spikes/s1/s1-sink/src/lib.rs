// SPDX-License-Identifier: MIT OR Apache-2.0
//! S1 spike: a draft of the `Sink` trait, shaped against a push driver (ALSA: the player's
//! thread writes a period when the driver has room) and a callback driver (ASIO, CoreAudio:
//! the driver calls in once per period and the buffer must be full when the call returns).
//!
//! The common shape is a *pull*: a sink owns its timing and asks a [`FrameSource`] to fill one
//! period at a time. A push backend runs its own thread that waits for room, pulls a period
//! and writes it; a callback backend pulls from inside the driver's callback. Either way the
//! engine only fills periods from rings that other threads keep ahead, and the code that runs
//! on the real-time path is the same.
//!
//! Throwaway code: M1 writes the real `dsdamp-sink`. See `docs/spikes/s1.md`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The DSD idle pattern (silence), as a byte.
pub const DSD_IDLE: u8 = 0x69;

/// How the samples of one DSD frame are laid out for the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DsdFrame {
    /// ALSA `DSD_U8`: one byte per channel per frame.
    U8,
    /// ALSA `DSD_U32_LE`: four bytes per channel per frame, oldest byte most significant,
    /// stored little-endian.
    U32Le,
    /// ALSA `DSD_U32_BE`: as [`DsdFrame::U32Le`], stored big-endian.
    U32Be,
    /// ASIO `ASIOSTDSDInt8MSB1`: one byte per channel per frame, oldest bit first (planar).
    AsioInt8Msb1,
    /// ASIO `ASIOSTDSDInt8LSB1`: as above with the oldest bit in the least significant bit.
    AsioInt8Lsb1,
}

impl DsdFrame {
    /// DSD bytes per channel in one frame.
    pub fn bytes_per_channel(self) -> usize {
        match self {
            DsdFrame::U8 | DsdFrame::AsioInt8Msb1 | DsdFrame::AsioInt8Lsb1 => 1,
            DsdFrame::U32Le | DsdFrame::U32Be => 4,
        }
    }
}

/// What the engine wants to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSpec {
    /// DSD bit rate per channel in Hz (DSD64 = 2,822,400).
    pub dsd_rate: u32,
    /// Channels.
    pub channels: u16,
}

/// How the driver's buffer holds the channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// One buffer, channels interleaved frame by frame (ALSA, WASAPI, CoreAudio).
    Interleaved,
    /// One buffer per channel (ASIO).
    Planar,
}

/// What the sink agreed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Negotiated {
    /// The stream.
    pub spec: StreamSpec,
    /// The frame layout chosen.
    pub frame: DsdFrame,
    /// Interleaved or planar.
    pub layout: Layout,
    /// Frames per period: one `fill` call.
    pub period_frames: usize,
    /// Periods the driver holds ahead of the DAC: its share of the latency.
    pub periods: usize,
}

impl Negotiated {
    /// Frames per second.
    pub fn frame_rate(&self) -> f64 {
        f64::from(self.spec.dsd_rate) / 8.0 / self.frame.bytes_per_channel() as f64
    }

    /// Bytes per channel in one period.
    pub fn period_bytes_per_channel(&self) -> usize {
        self.period_frames * self.frame.bytes_per_channel()
    }

    /// One period as a duration.
    pub fn period(&self) -> Duration {
        Duration::from_secs_f64(self.period_frames as f64 / self.frame_rate())
    }
}

/// One period of the driver's buffer.
#[derive(Debug)]
pub enum Period<'a, 'b> {
    /// All channels interleaved.
    Interleaved(&'a mut [u8]),
    /// One slice per channel.
    Planar(&'a mut [&'b mut [u8]]),
}

/// Fills periods. Runs on the sink's real-time thread or inside the driver's callback, so
/// `fill` must not block, allocate or do I/O.
pub trait FrameSource: Send {
    /// Fills the whole period and returns how many frames came from audio; the rest are the
    /// idle pattern (an underrun when the stream has not ended).
    fn fill(&mut self, period: Period<'_, '_>) -> usize;
}

/// Counters a sink updates; the only state its real-time path writes.
#[derive(Debug, Default)]
pub struct SinkStats {
    /// Periods played.
    pub periods: AtomicU64,
    /// Periods with fewer audio frames than asked for.
    pub short_periods: AtomicU64,
    /// Idle frames written in place of audio.
    pub idle_frames: AtomicU64,
    /// Worst lateness of a period start against its deadline, in nanoseconds.
    pub max_late_ns: AtomicU64,
    /// Periods that started later than one period after their deadline.
    pub late_periods: AtomicU64,
}

/// Errors of the draft trait.
#[derive(Debug)]
#[non_exhaustive]
pub enum SinkError {
    /// The device cannot take the stream as asked.
    Unsupported(String),
    /// The sink is not in the state the call needs.
    State(&'static str),
    /// The driver or the OS failed.
    Backend(String),
}

impl std::fmt::Display for SinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SinkError::Unsupported(s) => write!(f, "unsupported: {s}"),
            SinkError::State(s) => write!(f, "wrong state: {s}"),
            SinkError::Backend(s) => write!(f, "backend: {s}"),
        }
    }
}

impl std::error::Error for SinkError {}

/// The draft trait every output backend implements.
pub trait Sink {
    /// Agrees a format, layout and period size with the device. Nothing plays yet.
    fn negotiate(&mut self, want: &StreamSpec) -> Result<Negotiated, SinkError>;
    /// Starts pulling periods from `source` on the sink's own clock.
    fn start(&mut self, source: Box<dyn FrameSource>) -> Result<(), SinkError>;
    /// Stops and hands the source back.
    fn stop(&mut self) -> Result<Box<dyn FrameSource>, SinkError>;
    /// Live counters.
    fn stats(&self) -> Arc<SinkStats>;
}

/// Packs per-channel MSB-first DSD bytes into interleaved `frame` layout.
///
/// `chans` must all hold `frames * frame.bytes_per_channel()` bytes and `out` must hold that
/// times the channel count.
pub fn pack_interleaved(frame: DsdFrame, chans: &[&[u8]], out: &mut [u8]) {
    let ch = chans.len();
    let b = frame.bytes_per_channel();
    for (c, src) in chans.iter().enumerate() {
        for (f, word) in src.chunks_exact(b).enumerate() {
            let dst = &mut out[(f * ch + c) * b..(f * ch + c + 1) * b];
            match frame {
                DsdFrame::U32Le => {
                    for (d, s) in dst.iter_mut().zip(word.iter().rev()) {
                        *d = *s;
                    }
                }
                DsdFrame::AsioInt8Lsb1 => dst[0] = word[0].reverse_bits(),
                DsdFrame::U8 | DsdFrame::U32Be | DsdFrame::AsioInt8Msb1 => dst.copy_from_slice(word),
            }
        }
    }
}

/// A null sink on a simulated device clock, modelling a push driver.
///
/// Its thread sleeps until each period's deadline (start + k x period), pulls the period and
/// discards it. A late wake-up is counted, as a real device would underrun if the driver's
/// own buffer ran dry.
#[derive(Debug)]
pub struct ClockSink {
    period_frames: usize,
    periods: usize,
    neg: Option<Negotiated>,
    stats: Arc<SinkStats>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Box<dyn FrameSource>>>,
}

impl ClockSink {
    /// A sink with periods of `period_frames` frames and a driver buffer of `periods`
    /// periods.
    pub fn new(period_frames: usize, periods: usize) -> ClockSink {
        ClockSink {
            period_frames,
            periods,
            neg: None,
            stats: Arc::default(),
            stop: Arc::default(),
            thread: None,
        }
    }
}

impl Sink for ClockSink {
    fn negotiate(&mut self, want: &StreamSpec) -> Result<Negotiated, SinkError> {
        if want.dsd_rate % (44_100 * 64) != 0 || want.channels == 0 {
            return Err(SinkError::Unsupported(format!("{want:?}")));
        }
        let neg = Negotiated {
            spec: *want,
            frame: DsdFrame::U32Le,
            layout: Layout::Interleaved,
            period_frames: self.period_frames,
            periods: self.periods,
        };
        self.neg = Some(neg);
        Ok(neg)
    }

    fn start(&mut self, mut source: Box<dyn FrameSource>) -> Result<(), SinkError> {
        let neg = self.neg.ok_or(SinkError::State("not negotiated"))?;
        if self.thread.is_some() {
            return Err(SinkError::State("already running"));
        }
        let stats = Arc::clone(&self.stats);
        let stop = Arc::clone(&self.stop);
        let len = neg.period_frames * neg.frame.bytes_per_channel() * usize::from(neg.spec.channels);
        let thread = std::thread::Builder::new()
            .name("sink-clock".into())
            .spawn(move || {
                let mut buf = vec![0u8; len];
                let period = neg.period();
                let t0 = Instant::now();
                let mut k: u32 = 0;
                let mut sum = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let deadline = t0 + period * k;
                    let now = Instant::now();
                    if let Some(wait) = deadline.checked_duration_since(now) {
                        std::thread::sleep(wait);
                    }
                    let late = Instant::now().saturating_duration_since(deadline);
                    let late_ns = u64::try_from(late.as_nanos()).unwrap_or(u64::MAX);
                    stats.max_late_ns.fetch_max(late_ns, Ordering::Relaxed);
                    if late > period {
                        stats.late_periods.fetch_add(1, Ordering::Relaxed);
                    }
                    let got = source.fill(Period::Interleaved(&mut buf));
                    if got < neg.period_frames {
                        stats.short_periods.fetch_add(1, Ordering::Relaxed);
                        stats.idle_frames.fetch_add((neg.period_frames - got) as u64, Ordering::Relaxed);
                    }
                    // The null device: touch the bytes so the fill is not optimised away.
                    sum = sum.wrapping_add(u64::from(buf[0]) + u64::from(buf[len - 1]));
                    stats.periods.fetch_add(1, Ordering::Relaxed);
                    k += 1;
                }
                std::hint::black_box(sum);
                source
            })
            .map_err(|e| SinkError::Backend(e.to_string()))?;
        self.thread = Some(thread);
        Ok(())
    }

    fn stop(&mut self) -> Result<Box<dyn FrameSource>, SinkError> {
        let t = self.thread.take().ok_or(SinkError::State("not running"))?;
        self.stop.store(true, Ordering::Relaxed);
        let src = t.join().map_err(|_| SinkError::Backend("sink thread panicked".into()))?;
        self.stop.store(false, Ordering::Relaxed);
        Ok(src)
    }

    fn stats(&self) -> Arc<SinkStats> {
        Arc::clone(&self.stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn u32le_puts_the_oldest_byte_last_in_memory() {
        let l = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let r = [11u8, 12, 13, 14, 15, 16, 17, 18];
        let mut out = [0u8; 16];
        pack_interleaved(DsdFrame::U32Le, &[&l, &r], &mut out);
        assert_eq!(out, [4, 3, 2, 1, 14, 13, 12, 11, 8, 7, 6, 5, 18, 17, 16, 15]);
    }

    #[test]
    fn asio_lsb1_reverses_bits() {
        let mut out = [0u8; 2];
        pack_interleaved(DsdFrame::AsioInt8Lsb1, &[&[0b1000_0001], &[0b1100_0000]], &mut out);
        assert_eq!(out, [0b1000_0001, 0b0000_0011]);
    }
}
