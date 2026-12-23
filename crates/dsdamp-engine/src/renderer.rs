//! Renderers: where a track plays. A local renderer pushes PCM into a [`PcmSink`]; network
//! renderers hand a stream to a device that pulls it.

use crate::decode::{self, DecoderCmd, SpawnParams, TrackBoundary};
use crate::error::{Error, Result};
use crate::source::{self, Source, Tail, khz};
pub use dsdamp_sink::pcm::MixerResampling;
use dsdamp_sink::pcm::{EqSettings, PcmSink, Shared, StreamInfo, StreamSpec};
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// Delay before retrying once when reopening the sink after a device or format change.
const REBUILD_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Silence played at the start of a stream whose rate or channel count differs from the
/// stream before it, so a DAC that relocks or switches relays does not click or lose the
/// first notes.
pub const FORMAT_SWITCH_SILENCE: Duration = Duration::from_millis(200);

/// How samples reach the device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Delivery {
    /// PCM, including PCM converted from DSD. Engine volume applies.
    #[default]
    Pcm,
    /// Native DSD pass-through. Engine volume, balance and the equalizer do not apply.
    Dsd,
}

/// What a renderer reports about the output of the current track.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OutputInfo {
    /// The device.
    pub device: String,
    /// What the device receives, for example `PCM 48 kHz, 2 ch`.
    pub format: String,
    /// The stream's sample rate in frames per second, when known.
    pub rate: Option<u32>,
    /// The track's PCM rate when the engine resampled it to reach `rate`.
    pub resampled_from: Option<u32>,
    /// What is known about resampling in the operating system's mixer behind this output.
    pub mixer: MixerResampling,
    /// PCM or native DSD. Volume applies on PCM only.
    pub delivery: Delivery,
}

impl OutputInfo {
    /// The output `device` receiving `format`; for renderers outside this crate.
    pub fn new(device: impl Into<String>, format: impl Into<String>) -> OutputInfo {
        OutputInfo {
            device: device.into(),
            format: format.into(),
            rate: None,
            resampled_from: None,
            mixer: MixerResampling::None,
            delivery: Delivery::Pcm,
        }
    }

    /// One line for display, including whether the engine resampled and what is known about
    /// resampling in the operating system's mixer.
    pub fn describe(&self) -> String {
        let mut s = self.format.clone();
        if let Some(from) = self.resampled_from {
            s.push_str(&format!(", resampled from {}", khz(from)));
        }
        match self.mixer {
            MixerResampling::None => {}
            MixerResampling::Known { rate } if self.rate == Some(rate) => {
                s.push_str(&format!(", OS mixer at {}", khz(rate)));
            }
            MixerResampling::Known { rate } => {
                s.push_str(&format!(", OS mixer resamples to {}", khz(rate)));
            }
            MixerResampling::MayResample => {
                s.push_str(", OS mixer may resample");
            }
            _ => {}
        }
        s
    }
}

/// How far the current track has got.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Progress {
    /// Time played of the current track.
    pub position: Duration,
    /// The current track (or last gaplessly queued track) has played to its end.
    pub finished: bool,
    /// Playback crossed gaplessly into the queued next track.
    pub advanced: bool,
    /// Updated output info after a gapless transition or mid-track device format change.
    pub output: Option<OutputInfo>,
}

impl Progress {
    /// `position` played; `finished` when the track has played to its end.
    pub fn new(position: Duration, finished: bool) -> Progress {
        Progress { position, finished, advanced: false, output: None }
    }
}

/// What [`Renderer::start_from`] started.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Started {
    /// The output of the track.
    pub output: OutputInfo,
    /// The next source was accepted for gapless playback.
    pub queued: bool,
    /// Where in the track playback starts.
    pub position: Duration,
    /// What to add to the positions this renderer reports and takes until the next start:
    /// it counts from `position` when it was handed only the rest of the track.
    pub origin: Duration,
}

/// Where tracks play. The player calls these from its own thread, one track at a time.
pub trait Renderer: Send + fmt::Debug {
    /// A name for display.
    fn name(&self) -> String;
    /// Starts playing `source` from its beginning, replacing what played before.
    fn start(&mut self, source: Box<dyn Source>) -> Result<OutputInfo>;
    /// Starts playing `source`, with an optional `next` source pre-queued for gapless
    /// hand-off if compatible. Returns `(output_info, next_was_queued)`.
    fn start_gapless(
        &mut self,
        source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
    ) -> Result<(OutputInfo, bool)> {
        let _ = next;
        Ok((self.start(source)?, false))
    }
    /// [`Renderer::start_gapless`], with `source` playing from `position` on instead of from its
    /// beginning; nothing before `position` is heard. A renderer that does not override this
    /// is handed the rest of the track as if it were a whole one ([`Tail`]).
    fn start_from(
        &mut self,
        source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
        position: Duration,
    ) -> Result<Started> {
        if position.is_zero() {
            let (output, queued) = self.start_gapless(source, next)?;
            return Ok(Started { output, queued, position, origin: position });
        }
        let tail = Tail::new(source, position)?;
        let origin = tail.skipped();
        let (output, queued) = self.start_gapless(Box::new(tail), next)?;
        Ok(Started { output, queued, position: origin, origin })
    }
    /// Queues `source` to play gaplessly after the currently playing or queued track(s).
    /// Returns `Ok(true)` if accepted for gapless playback, `Ok(false)` if it needs a fresh
    /// [`Renderer::start`] (for example a rate change or a non-gapless renderer).
    fn queue_next(&mut self, source: Box<dyn Source>) -> Result<bool> {
        let _ = source;
        Ok(false)
    }
    /// Seeks within the current track to `position` and returns the position landed on.
    fn seek(&mut self, position: Duration) -> Result<Duration> {
        let _ = position;
        Err(Error::Unsupported("renderer does not support seeking".to_owned()))
    }
    /// Pauses or resumes the current track.
    fn set_paused(&mut self, paused: bool) -> Result<()>;
    /// Stops the current track and releases the output.
    fn stop(&mut self);
    /// How far the current track has got; an error if playing failed.
    fn poll(&mut self) -> Result<Progress>;
    /// Whether this renderer applies engine volume. A network speaker owns its own volume.
    fn engine_gain(&self) -> bool {
        true
    }
    /// Sets the engine volume. `snap` jumps there; otherwise the stream ramps. A no-op when
    /// this renderer does not apply engine volume.
    fn set_gain(&mut self, gain: dsdamp_sink::pcm::Gain, snap: bool) {
        let _ = (gain, snap);
    }
    /// Drops a gapless track that has been opened and not yet started.
    fn drop_pending(&mut self) {}
    /// Sets the equalizer. `snap` jumps there; otherwise the stream ramps. A no-op when this
    /// renderer does not apply engine volume. Zero gains are a bypass.
    fn set_eq(&mut self, eq: EqSettings, snap: bool) {
        let _ = (eq, snap);
    }
    /// The PCM stream the callback is filling, when this renderer has one.
    fn pcm_shared(&self) -> Option<Arc<Shared>> {
        None
    }
    /// Bit-perfect mode: from the next stream opened, refuse a track the output cannot take
    /// at its own rate instead of resampling it. The player bypasses volume and the
    /// equalizer itself. A no-op on renderers that do not resample.
    fn set_bit_perfect(&mut self, on: bool) {
        let _ = on;
    }
}

/// Plays through a local [`PcmSink`]: a decoder thread reads the source(s), runs the resampler
/// across gapless same-rate tracks, and fills the sink's ring.
#[derive(Debug)]
pub struct LocalRenderer<S: PcmSink> {
    sink: S,
    current: Option<Playing>,
    gain: dsdamp_sink::pcm::Gain,
    eq: EqSettings,
    bit_perfect: bool,
    /// Rate and channels of the last stream opened, for the format-switch silence.
    last_format: Option<(u32, u16)>,
}

struct Playing {
    stream: Arc<Shared>,
    stream_info: StreamInfo,
    /// Source rate and channel count of the currently audible track.
    source_rate: u32,
    source_channels: u16,
    /// Source rate and device channel count of the last track in the gapless chain.
    tail_rate: u32,
    tail_dev_channels: u16,
    /// Stream `played_frames()` value that corresponds to `base_offset` of the current track.
    base_played: u64,
    /// Output frame offset within the current track at `base_played` (non-zero after seek or
    /// mid-track rebuild).
    base_offset: u64,
    cancel: Arc<AtomicBool>,
    /// Frames the decoder pushed in all on the current stream; `u64::MAX` until finished.
    pushed: Arc<AtomicU64>,
    boundaries: Arc<Mutex<VecDeque<TrackBoundary>>>,
    cmds: Sender<DecoderCmd>,
    decoder: Option<JoinHandle<Result<()>>>,
    /// Keeps the output open; `Option` so it can be dropped before reopening on rebuild.
    guard: Option<PcmStreamGuard>,
}

impl fmt::Debug for Playing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Playing")
            .field("stream_info", &self.stream_info)
            .field("source_rate", &self.source_rate)
            .field("base_played", &self.base_played)
            .field("base_offset", &self.base_offset)
            .finish_non_exhaustive()
    }
}

/// The part of a [`PcmStream`] that keeps the output alive.
struct PcmStreamGuard(#[expect(dead_code, reason = "held for its Drop")] Box<dyn Send>);

impl fmt::Debug for PcmStreamGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PcmStreamGuard")
    }
}

impl<S: PcmSink> LocalRenderer<S> {
    /// A renderer playing through `sink`.
    pub fn new(sink: S) -> LocalRenderer<S> {
        LocalRenderer {
            sink,
            current: None,
            gain: dsdamp_sink::pcm::Gain::default(),
            eq: EqSettings::default(),
            bit_perfect: false,
            last_format: None,
        }
    }

    /// In bit-perfect mode, an error when the output runs at another rate than the track.
    fn check_bit_perfect(&self, stream_rate: u32, source_rate: u32) -> Result<()> {
        if self.bit_perfect && stream_rate != source_rate {
            return Err(Error::Unsupported(format!(
                "bit-perfect playback is on and the output runs at {}, not the track's {}",
                khz(stream_rate),
                khz(source_rate)
            )));
        }
        Ok(())
    }

    /// Frames of silence to play first on a stream of `rate` and `channels`.
    fn switch_silence(&mut self, rate: u32, channels: u16) -> u64 {
        let changed = self.last_format.is_some_and(|f| f != (rate, channels));
        self.last_format = Some((rate, channels));
        if changed { (FORMAT_SWITCH_SILENCE.as_secs_f64() * f64::from(rate)).round() as u64 } else { 0 }
    }

    fn apply_gain(shared: &Shared, gain: dsdamp_sink::pcm::Gain, snap: bool) {
        if snap {
            shared.install_gain(gain);
        } else {
            shared.retarget_gain(gain);
        }
    }

    fn apply_eq(shared: &Shared, eq: EqSettings, snap: bool) {
        if snap {
            shared.install_eq(eq);
        } else {
            shared.retarget_eq(eq);
        }
    }

    fn prepare_stream(shared: &Shared, rate: u32, gain: dsdamp_sink::pcm::Gain, eq: EqSettings) {
        shared.configure_ramp(rate);
        Self::apply_gain(shared, gain, true);
        Self::apply_eq(shared, eq, true);
    }

    fn open_with_retry(&mut self, spec: StreamSpec) -> Result<dsdamp_sink::pcm::PcmStream> {
        match self.sink.open(spec) {
            Ok(s) => Ok(s),
            Err(_) => {
                std::thread::sleep(REBUILD_RETRY_DELAY);
                Ok(self.sink.open(spec)?)
            }
        }
    }

    fn start_inner(
        &mut self,
        mut source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
        position: Duration,
    ) -> Result<(OutputInfo, bool, Duration)> {
        self.stop();
        let info = source.info().clone();
        let skipped = source::skip_to(source.as_mut(), position)?;
        let dev_ch = device_channels(info.channels);
        let stream = self.sink.open(StreamSpec { channels: dev_ch, rate: info.rate })?;
        let stream_info = stream.info.clone();
        self.check_bit_perfect(stream_info.rate, info.rate)?;
        let out_rate = stream_info.rate;
        let silence = self.switch_silence(stream_info.rate, stream_info.channels);
        let out = decode::output_info_for(&stream_info, info.rate);

        let mut next_pair = None;
        let mut tail_rate = info.rate;
        let mut tail_dev_channels = dev_ch;
        if let Some(n) = next {
            let n_info = n.info();
            if n_info.rate == info.rate && device_channels(n_info.channels) == dev_ch {
                let n_out = decode::output_info_for(&stream_info, n_info.rate);
                tail_rate = n_info.rate;
                tail_dev_channels = device_channels(n_info.channels);
                next_pair = Some((n, n_out));
            }
        }
        let queued = next_pair.is_some();

        let shared = Arc::clone(stream.shared());
        Self::prepare_stream(&shared, stream_info.rate, self.gain, self.eq);
        let cancel = Arc::new(AtomicBool::new(false));
        let pushed = Arc::new(AtomicU64::new(u64::MAX));
        let boundaries = Arc::new(Mutex::new(VecDeque::new()));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (producer, guard) = stream.into_parts();
        let decoder = decode::spawn(SpawnParams {
            source,
            output: out.clone(),
            next: next_pair,
            ring: producer,
            shared: Arc::clone(&shared),
            channels: stream_info.channels,
            rate: stream_info.rate,
            cancel: Arc::clone(&cancel),
            pushed: Arc::clone(&pushed),
            boundaries: Arc::clone(&boundaries),
            cmds: cmd_rx,
            silence,
        })?;
        self.current = Some(Playing {
            stream: shared,
            stream_info,
            source_rate: info.rate,
            source_channels: info.channels,
            tail_rate,
            tail_dev_channels,
            // The silence is not part of the track: the position starts after it.
            base_played: silence,
            base_offset: (skipped as f64 * f64::from(out_rate) / f64::from(info.rate.max(1))).round() as u64,
            cancel,
            pushed,
            boundaries,
            cmds: cmd_tx,
            decoder: Some(decoder),
            guard: Some(PcmStreamGuard(guard)),
        });
        Ok((out, queued, source::time_of(skipped, info.rate)))
    }

    fn rebuild(&mut self) -> Result<Progress> {
        let Some(p) = &mut self.current else {
            return Ok(Progress::default());
        };
        let played = p.stream.played_frames();
        let mut advanced = false;
        {
            let mut q = p.boundaries.lock().unwrap_or_else(PoisonError::into_inner);
            while q.front().is_some_and(|b| played >= b.at_out_frame) {
                if let Some(b) = q.pop_front() {
                    p.base_played = b.at_out_frame;
                    p.base_offset = 0;
                    p.source_rate = b.source_rate;
                    p.source_channels = b.source_channels;
                    advanced = true;
                }
            }
        }
        let cur_out = p.base_offset + played.saturating_sub(p.base_played);
        let old_rate = p.stream_info.rate.max(1);
        let cur_in = (cur_out as f64 * f64::from(p.source_rate) / f64::from(old_rate)).round() as u64;
        let was_paused = p.stream.is_paused();
        let spec = StreamSpec { channels: device_channels(p.source_channels), rate: p.source_rate };
        // Close the invalidated output stream before opening a new one on the same device.
        p.guard = None;
        let source_rate = p.source_rate;
        let new_stream = self.open_with_retry(spec)?;
        let new_info = new_stream.info.clone();
        self.check_bit_perfect(new_info.rate, source_rate)?;
        self.last_format = Some((new_info.rate, new_info.channels));
        let Some(p) = &mut self.current else {
            return Ok(Progress::default());
        };
        let new_shared = Arc::clone(new_stream.shared());
        new_shared.set_paused(was_paused);
        Self::prepare_stream(&new_shared, new_info.rate, self.gain, self.eq);
        let (producer, guard) = new_stream.into_parts();
        let (ack_tx, ack_rx) = mpsc::channel();
        p.cmds
            .send(DecoderCmd::Rebuild {
                ring: producer,
                shared: Arc::clone(&new_shared),
                stream_info: new_info.clone(),
                resume_in_frame: cur_in,
                ack: ack_tx,
            })
            .map_err(|_| Error::Renderer("decoder thread stopped".to_owned()))?;
        let ack = ack_rx
            .recv()
            .map_err(|_| Error::Renderer("decoder thread stopped during rebuild".to_owned()))??;
        let out_info = decode::output_info_for(&new_info, source_rate);
        p.stream = new_shared;
        p.stream_info = new_info;
        p.base_played = 0;
        p.base_offset = ack.base_offset;
        p.guard = Some(PcmStreamGuard(guard));
        let pos = Duration::from_secs_f64(ack.base_offset as f64 / f64::from(p.stream_info.rate.max(1)));
        Ok(Progress { position: pos, finished: false, advanced, output: Some(out_info) })
    }
}

/// How many channels the device gets for `source` channels: mono and stereo as they are,
/// more are cut to the front pair (no downmix yet).
pub(crate) fn device_channels(source: u16) -> u16 {
    source.clamp(1, 2)
}

impl<S: PcmSink> Renderer for LocalRenderer<S> {
    fn name(&self) -> String {
        self.sink.name()
    }

    fn start(&mut self, source: Box<dyn Source>) -> Result<OutputInfo> {
        Ok(self.start_inner(source, None, Duration::ZERO)?.0)
    }

    fn start_gapless(
        &mut self,
        source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
    ) -> Result<(OutputInfo, bool)> {
        let (output, queued, _) = self.start_inner(source, next, Duration::ZERO)?;
        Ok((output, queued))
    }

    fn start_from(
        &mut self,
        source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
        position: Duration,
    ) -> Result<Started> {
        let (output, queued, position) = self.start_inner(source, next, position)?;
        Ok(Started { output, queued, position, origin: Duration::ZERO })
    }

    fn queue_next(&mut self, source: Box<dyn Source>) -> Result<bool> {
        let Some(p) = &mut self.current else {
            return Ok(false);
        };
        if p.pushed.load(Ordering::Acquire) != u64::MAX {
            return Ok(false);
        }
        let info = source.info();
        let dev_ch = device_channels(info.channels);
        if info.rate != p.tail_rate || dev_ch != p.tail_dev_channels {
            return Ok(false);
        }
        let output = decode::output_info_for(&p.stream_info, info.rate);
        p.tail_rate = info.rate;
        p.tail_dev_channels = dev_ch;
        p.cmds
            .send(DecoderCmd::QueueNext { source, output })
            .map_err(|_| Error::Renderer("decoder thread stopped".to_owned()))?;
        Ok(true)
    }

    fn seek(&mut self, position: Duration) -> Result<Duration> {
        let Some(p) = &mut self.current else {
            return Err(Error::Unsupported("nothing is playing".to_owned()));
        };
        let target_in = (position.as_secs_f64() * f64::from(p.source_rate)).round() as u64;
        let (ack_tx, ack_rx) = mpsc::channel();
        p.cmds
            .send(DecoderCmd::Seek { frame: target_in, ack: ack_tx })
            .map_err(|_| Error::Renderer("decoder thread stopped".to_owned()))?;
        let ack =
            ack_rx.recv().map_err(|_| Error::Renderer("decoder thread stopped during seek".to_owned()))??;
        p.base_played = ack.base_played;
        p.base_offset = ack.base_offset;
        Ok(ack.position)
    }

    fn set_paused(&mut self, paused: bool) -> Result<()> {
        if let Some(p) = &self.current {
            p.stream.set_paused(paused);
        }
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(mut p) = self.current.take() {
            p.cancel.store(true, Ordering::Relaxed);
            drop(p.cmds);
            if let Some(d) = p.decoder.take() {
                // Its error, if any, belongs to a track nobody listens to any more.
                let _ = d.join();
            }
        }
    }

    fn poll(&mut self) -> Result<Progress> {
        let Some(p) = &mut self.current else {
            return Ok(Progress::default());
        };
        if p.decoder.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Some(d) = p.decoder.take() {
                d.join().map_err(|_| Error::Renderer("decoder thread panicked".to_owned()))??;
            }
        }
        if p.stream.needs_rebuild() {
            return self.rebuild();
        }
        let played = p.stream.played_frames();
        let (advanced, output, more_crossed) = {
            let mut q = p.boundaries.lock().unwrap_or_else(PoisonError::into_inner);
            if q.front().is_some_and(|b| played >= b.at_out_frame) {
                let b = q.pop_front();
                let more = q.front().is_some_and(|next| played >= next.at_out_frame);
                if let Some(b) = b {
                    p.base_played = b.at_out_frame;
                    p.base_offset = 0;
                    p.source_rate = b.source_rate;
                    p.source_channels = b.source_channels;
                    (true, Some(b.output), more)
                } else {
                    (false, None, false)
                }
            } else {
                (false, None, false)
            }
        };
        let pushed = p.pushed.load(Ordering::Acquire);
        let track_out = p.base_offset + played.saturating_sub(p.base_played);
        let rate = p.stream_info.rate.max(1);
        Ok(Progress {
            position: Duration::from_secs_f64(track_out as f64 / f64::from(rate)),
            finished: !more_crossed && pushed != u64::MAX && played >= pushed,
            advanced,
            output,
        })
    }

    fn engine_gain(&self) -> bool {
        true
    }

    fn set_gain(&mut self, gain: dsdamp_sink::pcm::Gain, snap: bool) {
        self.gain = gain;
        if let Some(playing) = &self.current {
            Self::apply_gain(&playing.stream, gain, snap);
        }
    }

    fn set_eq(&mut self, eq: EqSettings, snap: bool) {
        self.eq = eq;
        if let Some(playing) = &self.current {
            Self::apply_eq(&playing.stream, eq, snap);
        }
    }

    fn set_bit_perfect(&mut self, on: bool) {
        self.bit_perfect = on;
    }

    fn pcm_shared(&self) -> Option<Arc<Shared>> {
        self.current.as_ref().map(|playing| Arc::clone(&playing.stream))
    }

    fn drop_pending(&mut self) {
        if let Some(playing) = &self.current {
            let _ = playing.cmds.send(DecoderCmd::DropPending);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_info_describe_reports_engine_and_os_mixer_resampling() {
        let direct = OutputInfo {
            device: "null".to_owned(),
            format: "PCM 44.1 kHz, 2 ch".to_owned(),
            rate: Some(44_100),
            resampled_from: None,
            mixer: MixerResampling::None,
            delivery: Delivery::Pcm,
        };
        assert_eq!(direct.describe(), "PCM 44.1 kHz, 2 ch");

        let engine_only = OutputInfo {
            device: "null".to_owned(),
            format: "PCM 48 kHz, 2 ch".to_owned(),
            rate: Some(48_000),
            resampled_from: Some(44_100),
            mixer: MixerResampling::None,
            delivery: Delivery::Pcm,
        };
        assert_eq!(engine_only.describe(), "PCM 48 kHz, 2 ch, resampled from 44.1 kHz");

        let mixer_same = OutputInfo {
            device: "speakers".to_owned(),
            format: "PCM 48 kHz, 2 ch".to_owned(),
            rate: Some(48_000),
            resampled_from: Some(44_100),
            mixer: MixerResampling::Known { rate: 48_000 },
            delivery: Delivery::Pcm,
        };
        assert_eq!(mixer_same.describe(), "PCM 48 kHz, 2 ch, resampled from 44.1 kHz, OS mixer at 48 kHz");

        let mixer_diff = OutputInfo {
            device: "speakers".to_owned(),
            format: "PCM 44.1 kHz, 2 ch".to_owned(),
            rate: Some(44_100),
            resampled_from: None,
            mixer: MixerResampling::Known { rate: 48_000 },
            delivery: Delivery::Pcm,
        };
        assert_eq!(mixer_diff.describe(), "PCM 44.1 kHz, 2 ch, OS mixer resamples to 48 kHz");

        let mixer_unknown = OutputInfo {
            device: "default".to_owned(),
            format: "PCM 44.1 kHz, 2 ch".to_owned(),
            rate: Some(44_100),
            resampled_from: None,
            mixer: MixerResampling::MayResample,
            delivery: Delivery::Pcm,
        };
        assert_eq!(mixer_unknown.describe(), "PCM 44.1 kHz, 2 ch, OS mixer may resample");
    }
}
