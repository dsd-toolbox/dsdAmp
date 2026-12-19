//! PCM output: an interleaved `f32` stream that a producer fills through a lock-free ring
//! and an output callback (or thread) drains.
//!
//! The engine asks a [`PcmSink`] for a stream with [`PcmSink::open`]. The sink answers with
//! the rate and channel count it will really play ([`StreamInfo`]); the engine converts to
//! that and pushes samples into [`PcmStream::producer`]. The output side only copies whole
//! frames out of the ring with [`fill`]: no allocation, no locks, no I/O. It counts the
//! frames it played and the callbacks the ring ran dry in, and outputs silence while paused.
//! A seek marks the samples already committed; [`fill`] drops only that prefix, so samples
//! pushed after the mark stay even when the callback runs late.

use crate::error::Result;
use rtrb::{Consumer, Producer, RingBuffer};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// The format the engine would like: the source's rate and channel count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSpec {
    /// Interleaved channels, 1 or more.
    pub channels: u16,
    /// Frames per second.
    pub rate: u32,
}

/// Whether the operating system's mixer resamples the stream after the sink receives it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum MixerResampling {
    /// No OS mixer sits behind this sink (for example a null sink or an exclusive hardware
    /// backend).
    #[default]
    None,
    /// The OS mixer's sample rate is known (for example WASAPI shared mode's mix format):
    /// when `rate` differs from [`StreamInfo::rate`], the OS resamples to `rate`; when they
    /// match, the mixer passes frames at that rate without resampling.
    Known {
        /// The OS mixer's sample rate, in frames per second.
        rate: u32,
    },
    /// The stream passes through an OS mixer whose actual output rate cannot be read reliably
    /// through this backend (for example PipeWire or PulseAudio behind ALSA's `default`, or
    /// CoreAudio's shared `DefaultOutput` AudioUnit), so the OS may resample behind it.
    MayResample,
}

/// The format a sink really plays, and the device it plays on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    /// Interleaved channels.
    pub channels: u16,
    /// Frames per second.
    pub rate: u32,
    /// A name for the device, for display.
    pub device: String,
    /// What is known about resampling in the operating system's mixer behind this sink.
    pub mixer: MixerResampling,
}

/// Counters and flags shared by the producer side and the output side.
#[derive(Debug, Default)]
pub struct Shared {
    played: AtomicU64,
    underruns: AtomicU64,
    paused: AtomicBool,
    /// Interleaved samples the producer has committed. Only the producer writes this.
    produced: AtomicU64,
    /// Interleaved samples the callback has removed, played or discarded. Only the callback
    /// writes this.
    consumed: AtomicU64,
    /// Samples with a write index below this are discarded, not played. The producer stores
    /// it; the callback loads it.
    discard_before: AtomicU64,
    needs_rebuild: AtomicBool,
}

impl Shared {
    /// Frames the output has played (taken out of the ring) so far.
    pub fn played_frames(&self) -> u64 {
        self.played.load(Ordering::Acquire)
    }

    /// Output periods the ring could not fill while playing.
    pub fn underruns(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    /// Whether the output plays silence instead of taking frames.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Pauses (silence, nothing taken from the ring) or resumes.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Records that the producer committed `samples` interleaved samples to the ring.
    ///
    /// [`Self::request_flush`] drops samples recorded before the call and keeps samples
    /// recorded after it. Every commit has to be recorded, or a later flush leaves the
    /// unrecorded tail in the ring. The output callback does not call this.
    pub fn record_written(&self, samples: u64) {
        if samples != 0 {
            self.produced.fetch_add(samples, Ordering::Release);
        }
    }

    /// Asks the output callback to discard samples [recorded](Self::record_written) before
    /// this call. Samples recorded afterwards stay in the ring and are played, including when
    /// the callback does not run until after they were pushed.
    ///
    /// Call this on the producer thread (the thread that calls [`Self::record_written`]).
    /// The counters are `u64` sample indexes. The callback carries the discard out with
    /// atomics only: no allocation, no locks, no I/O. It drops the exact sample count, so a
    /// partial frame committed before the call is removed with the prefix and the next sample
    /// is the first one committed after it.
    pub fn request_flush(&self) {
        // Sequenced after this thread's `record_written` releases, so the callback's Acquire
        // load also sees those commits in the ring.
        let end = self.produced.load(Ordering::Relaxed);
        self.discard_before.store(end, Ordering::Release);
    }

    /// Whether a requested ring flush has not yet been carried out by the output callback.
    pub fn flush_pending(&self) -> bool {
        let discard_before = self.discard_before.load(Ordering::Acquire);
        self.consumed.load(Ordering::Acquire) < discard_before
    }

    /// Marks the stream as invalidated (for example after a device change or format switch) so
    /// the renderer rebuilds it at the new format. Real-time safe.
    pub fn mark_needs_rebuild(&self) {
        self.needs_rebuild.store(true, Ordering::Release);
    }

    /// Whether the output backend reported a stream error or device format change.
    pub fn needs_rebuild(&self) -> bool {
        self.needs_rebuild.load(Ordering::Acquire)
    }
}

/// Drops samples committed before the latest [`Shared::request_flush`].
///
/// The count is in samples, not whole frames, so a partial frame at the mark is dropped
/// with the prefix. Returns how many samples were dropped. Real-time safe: no allocation,
/// no locks, no I/O.
fn discard_prefix(ring: &mut Consumer<f32>, shared: &Shared) -> u64 {
    let discard_before = shared.discard_before.load(Ordering::Acquire);
    let consumed = shared.consumed.load(Ordering::Relaxed);
    if consumed >= discard_before {
        return 0;
    }
    let want = usize::try_from(discard_before - consumed).unwrap_or(usize::MAX);
    let n = want.min(ring.slots());
    if n == 0 {
        return 0;
    }
    let Ok(chunk) = ring.read_chunk(n) else {
        return 0;
    };
    chunk.commit_all();
    shared.consumed.fetch_add(n as u64, Ordering::Release);
    n as u64
}

/// Whether samples marked for discard are still in the ring, or not yet visible to it.
fn discard_outstanding(shared: &Shared) -> bool {
    let discard_before = shared.discard_before.load(Ordering::Acquire);
    shared.consumed.load(Ordering::Relaxed) < discard_before
}

/// Copies whole frames from `ring` into `out` (interleaved, `channels` per frame), filling
/// the rest with silence. Real-time safe: no allocation, no locks, no I/O. Returns the frames
/// copied.
///
/// Samples committed before the latest [`Shared::request_flush`] are dropped first and are
/// not counted as played or as an underrun. Samples committed after that mark are copied.
pub fn fill(ring: &mut Consumer<f32>, shared: &Shared, channels: usize, out: &mut [f32]) -> usize {
    let channels = channels.max(1);
    let discarded = discard_prefix(ring, shared);
    // Still-marked samples that could not be dropped yet must not be played, and neither
    // must anything past them: that would put the read cursor into the middle of the prefix.
    if discard_outstanding(shared) || shared.is_paused() {
        out.fill(0.0);
        return 0;
    }
    let wanted = out.len() / channels;
    let frames = (ring.slots() / channels).min(wanted);
    let samples = frames * channels;
    if samples > 0 {
        if let Ok(chunk) = ring.read_chunk(samples) {
            let (a, b) = chunk.as_slices();
            out[..a.len()].copy_from_slice(a);
            out[a.len()..a.len() + b.len()].copy_from_slice(b);
            chunk.commit_all();
            shared.consumed.fetch_add(samples as u64, Ordering::Release);
        }
    }
    out[samples..].fill(0.0);
    // Silence written in place of a discarded prefix is not an underrun. A short read that
    // also played some kept frames is.
    if frames < wanted && (frames > 0 || discarded == 0) {
        shared.underruns.fetch_add(1, Ordering::Relaxed);
    }
    shared.played.fetch_add(frames as u64, Ordering::Release);
    frames
}

/// A ring for `info`: half a second of audio, at least 4,096 frames.
pub fn ring_for(info: &StreamInfo) -> (Producer<f32>, Consumer<f32>) {
    let frames = (info.rate as usize / 2).max(4096);
    RingBuffer::new(frames * usize::from(info.channels.max(1)))
}

/// An open output stream. Dropping it stops the output.
pub struct PcmStream {
    /// What the output plays.
    pub info: StreamInfo,
    /// Where the engine pushes interleaved samples.
    pub producer: Producer<f32>,
    shared: Arc<Shared>,
    _guard: Box<dyn Send>,
}

impl fmt::Debug for PcmStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcmStream")
            .field("info", &self.info)
            .field("shared", &self.shared)
            .finish_non_exhaustive()
    }
}

impl PcmStream {
    /// A stream whose output side holds `shared` and the ring's consumer. `guard` keeps the
    /// output running and stops it when dropped.
    pub fn new(
        info: StreamInfo,
        producer: Producer<f32>,
        shared: Arc<Shared>,
        guard: Box<dyn Send>,
    ) -> PcmStream {
        PcmStream { info, producer, shared, _guard: guard }
    }

    /// The counters and the pause flag.
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The producer, and the guard that keeps the output running until it is dropped.
    pub fn into_parts(self) -> (Producer<f32>, Box<dyn Send>) {
        (self.producer, self._guard)
    }
}

/// An output that the engine can open streams on.
pub trait PcmSink: Send + fmt::Debug {
    /// A name for the output, for display.
    fn name(&self) -> String;
    /// Opens a stream, as close to `spec` as the output allows.
    fn open(&mut self, spec: StreamSpec) -> Result<PcmStream>;
}

/// How fast a [`NullSink`] takes frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    /// At the stream's rate, like a real device.
    RealTime,
    /// As fast as the producer delivers: for tests.
    Unpaced,
}

/// Switches a [`NullSink`]'s sample rate while a stream is running, invalidating the active
/// stream so the renderer rebuilds it at the new rate (for testing mid-track format changes).
#[derive(Clone, Debug)]
pub struct RateSwitch {
    rate: Arc<AtomicU32>,
    active: Arc<Mutex<Option<Arc<Shared>>>>,
}

impl RateSwitch {
    fn new(initial: Option<u32>) -> RateSwitch {
        RateSwitch { rate: Arc::new(AtomicU32::new(initial.unwrap_or(0))), active: Arc::default() }
    }

    fn current_rate(&self) -> u32 {
        self.rate.load(Ordering::Acquire)
    }

    fn attach(&self, shared: Arc<Shared>) {
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) = Some(shared);
    }

    /// Changes the sink's rate to `rate` Hz and marks any currently open stream as needing a
    /// rebuild.
    pub fn set_rate(&self, rate: u32) {
        self.rate.store(rate.max(1), Ordering::Release);
        if let Some(shared) = self.active.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            shared.mark_needs_rebuild();
        }
    }
}

/// Plays into nothing on its own thread: for tests and machines without audio.
#[derive(Clone, Debug)]
pub struct NullSink {
    pace: Pace,
    rate: Option<u32>,
    mixer: MixerResampling,
    rate_switch: Option<RateSwitch>,
}

impl NullSink {
    /// A null sink taking frames at `pace`, at whatever rate the engine asks for.
    pub fn new(pace: Pace) -> NullSink {
        NullSink { pace, rate: None, mixer: MixerResampling::None, rate_switch: None }
    }

    /// The same sink, always playing at `rate` (to test conversion to a device rate).
    pub fn with_rate(self, rate: u32) -> NullSink {
        NullSink { rate: Some(rate), ..self }
    }

    /// The same sink, reporting `mixer` as its OS mixer resampling status (for tests).
    pub fn with_mixer(self, mixer: MixerResampling) -> NullSink {
        NullSink { mixer, ..self }
    }

    /// Attaches a [`RateSwitch`] that can change this sink's rate mid-stream and trigger a
    /// rebuild, simulating a Bluetooth profile switch or unplugged device.
    pub fn with_rate_switch(self) -> (NullSink, RateSwitch) {
        let switch = RateSwitch::new(self.rate);
        (NullSink { rate_switch: Some(switch.clone()), ..self }, switch)
    }
}

struct StopOnDrop {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            // A panicked drain thread has nothing left to clean up.
            let _ = t.join();
        }
    }
}

impl PcmSink for NullSink {
    fn name(&self) -> String {
        "null output".to_owned()
    }

    fn open(&mut self, spec: StreamSpec) -> Result<PcmStream> {
        let rate = self
            .rate_switch
            .as_ref()
            .map(RateSwitch::current_rate)
            .filter(|&r| r > 0)
            .or(self.rate)
            .unwrap_or(spec.rate)
            .max(1);
        let info =
            StreamInfo { channels: spec.channels.max(1), rate, device: self.name(), mixer: self.mixer };
        let (producer, mut consumer) = ring_for(&info);
        let shared = Arc::new(Shared::default());
        if let Some(rs) = &self.rate_switch {
            rs.attach(Arc::clone(&shared));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let channels = usize::from(info.channels);
        let period_frames = 1024usize;
        let period = Duration::from_secs_f64(period_frames as f64 / f64::from(info.rate));
        let pace = self.pace;
        let thread = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("dsdamp-null-sink".to_owned())
                .spawn(move || {
                    let mut buf = vec![0.0f32; period_frames * channels];
                    while !stop.load(Ordering::Relaxed) {
                        if shared.needs_rebuild() {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        let got = fill(&mut consumer, &shared, channels, &mut buf);
                        if pace == Pace::RealTime || got == 0 {
                            std::thread::sleep(if pace == Pace::RealTime {
                                period
                            } else {
                                Duration::from_millis(1)
                            });
                        }
                    }
                })
                .map_err(|e| crate::Error::Device(format!("null output thread: {e}")))?
        };
        let guard = StopOnDrop { stop, thread: Some(thread) };
        Ok(PcmStream::new(info, producer, shared, Box::new(guard)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_copies_whole_frames_and_pads_with_silence() {
        let (mut p, mut c) = RingBuffer::<f32>::new(16);
        for v in [1.0, 2.0, 3.0, 4.0, 5.0] {
            p.push(v).unwrap();
        }
        let shared = Shared::default();
        let mut out = [9.0f32; 8];
        let frames = fill(&mut c, &shared, 2, &mut out);
        assert_eq!(frames, 2);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(shared.played_frames(), 2);
        assert_eq!(shared.underruns(), 1);
        // The odd sample stays for the next call.
        assert_eq!(c.slots(), 1);
    }

    #[test]
    fn paused_output_takes_nothing() {
        let (mut p, mut c) = RingBuffer::<f32>::new(4);
        p.push(1.0).unwrap();
        p.push(1.0).unwrap();
        let shared = Shared::default();
        shared.set_paused(true);
        let mut out = [9.0f32; 2];
        assert_eq!(fill(&mut c, &shared, 2, &mut out), 0);
        assert_eq!(out, [0.0, 0.0]);
        assert_eq!(c.slots(), 2);
        assert_eq!(shared.underruns(), 0);
    }

    #[test]
    fn null_sink_drains_the_ring() {
        let mut sink = NullSink::new(Pace::Unpaced).with_rate(48_000);
        let mut stream = sink.open(StreamSpec { channels: 2, rate: 88_200 }).unwrap();
        assert_eq!(stream.info.rate, 48_000);
        for _ in 0..2000 {
            stream.producer.push(0.5).unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while stream.shared().played_frames() < 1000 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(stream.shared().played_frames(), 1000);
    }

    #[test]
    fn flush_discards_buffered_frames_without_counting_played_or_underruns() {
        let (mut p, mut c) = RingBuffer::<f32>::new(8);
        for v in [1.0, 2.0, 3.0, 4.0] {
            p.push(v).unwrap();
        }
        let shared = Shared::default();
        shared.record_written(4);
        shared.request_flush();
        assert!(shared.flush_pending());
        let mut out = [9.0f32; 4];
        assert_eq!(fill(&mut c, &shared, 2, &mut out), 0);
        assert!(!shared.flush_pending());
        assert_eq!(out, [0.0; 4]);
        assert_eq!(c.slots(), 0);
        assert_eq!(shared.played_frames(), 0);
        assert_eq!(shared.underruns(), 0);
    }

    #[test]
    fn fill_keeps_samples_written_after_a_flush_the_callback_has_not_run() {
        // The seek race: the producer marks a flush, then pushes the post-seek audio, and
        // only then does the callback run. The prefix is dropped; the new samples play.
        let (mut p, mut c) = RingBuffer::<f32>::new(16);
        let shared = Shared::default();
        for v in [1.0, 1.0] {
            p.push(v).unwrap();
        }
        shared.record_written(2);
        let mut played = [9.0f32; 2];
        assert_eq!(fill(&mut c, &shared, 2, &mut played), 1);
        assert_eq!(played, [1.0, 1.0]);

        for v in [3.0, 3.0] {
            p.push(v).unwrap();
        }
        shared.record_written(2);
        shared.request_flush();
        assert!(shared.flush_pending());
        for v in [2.0, 2.0, 2.0, 2.0] {
            p.push(v).unwrap();
        }
        shared.record_written(4);

        let mut out = [9.0f32; 4];
        assert_eq!(fill(&mut c, &shared, 2, &mut out), 2);
        assert_eq!(out, [2.0, 2.0, 2.0, 2.0]);
        assert!(!shared.flush_pending());
        assert_eq!(shared.played_frames(), 3);
        assert_eq!(shared.underruns(), 0);
        assert_eq!(c.slots(), 0);
    }

    #[test]
    fn fill_drops_a_partial_frame_committed_before_the_flush() {
        let (mut p, mut c) = RingBuffer::<f32>::new(8);
        let shared = Shared::default();
        for v in [1.0, 1.0, 1.0] {
            p.push(v).unwrap();
        }
        shared.record_written(3);
        shared.request_flush();
        for v in [2.0, 2.0] {
            p.push(v).unwrap();
        }
        shared.record_written(2);
        let mut out = [9.0f32; 2];
        assert_eq!(fill(&mut c, &shared, 2, &mut out), 1);
        assert_eq!(out, [2.0, 2.0]);
        assert_eq!(c.slots(), 0);
        assert_eq!(shared.played_frames(), 1);
        assert!(!shared.flush_pending());
    }

    #[test]
    fn flush_before_any_commit_does_not_drop_samples_written_later() {
        let (mut p, mut c) = RingBuffer::<f32>::new(8);
        let shared = Shared::default();
        shared.request_flush();
        assert!(!shared.flush_pending());
        for v in [4.0, 5.0] {
            p.push(v).unwrap();
        }
        shared.record_written(2);
        let mut out = [9.0f32; 2];
        assert_eq!(fill(&mut c, &shared, 2, &mut out), 1);
        assert_eq!(out, [4.0, 5.0]);
        assert_eq!(shared.played_frames(), 1);
    }

    #[test]
    fn null_sink_rate_switch_invalidates_stream_and_opens_at_new_rate() {
        let (mut sink, switch) = NullSink::new(Pace::Unpaced).with_rate(48_000).with_rate_switch();
        let stream1 = sink.open(StreamSpec { channels: 2, rate: 44_100 }).unwrap();
        assert_eq!(stream1.info.rate, 48_000);
        assert!(!stream1.shared().needs_rebuild());
        switch.set_rate(16_000);
        assert!(stream1.shared().needs_rebuild());
        drop(stream1);
        let stream2 = sink.open(StreamSpec { channels: 2, rate: 44_100 }).unwrap();
        assert_eq!(stream2.info.rate, 16_000);
        assert!(!stream2.shared().needs_rebuild());
    }
}
