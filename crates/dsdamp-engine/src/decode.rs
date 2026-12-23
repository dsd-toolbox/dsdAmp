//! The decoder thread of a local renderer: source(s) to ring.
//!
//! Keeps one [`Resampler32`] alive across consecutive same-rate tracks for gapless playback,
//! handles seek (the callback drops only samples committed before the seek, then the resampler
//! is reset and pre-rolled to the target frame), and handles mid-track output rebuilds when
//! the sink reports a device or format
//! change. All resampling and seeking work stays on this thread.

use crate::error::{Error, Result};
use crate::renderer::OutputInfo;
use crate::resample::Resampler32;
use crate::room::RoomFilter;
use crate::room::stage::RoomStage;
use crate::source::{Source, khz};
use dsdamp_sink::pcm::{Shared, StreamInfo};
use dsdamp_sink::rtrb::Producer;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long the decoder waits for room in a full ring or for commands while idle.
const WAIT: Duration = Duration::from_millis(5);
/// How long a seek waits for a prompt callback to apply the ring discard before sampling
/// the played-frame counter. The discard is a watermark, so this wait is not what keeps
/// post-seek audio in the ring: if it expires, the callback still drops only samples
/// committed before the seek.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

/// Where a gapless transition to a queued track occurs in the current output stream.
#[derive(Clone, Debug)]
pub(crate) struct TrackBoundary {
    /// Output frame count on the current stream at which the next track begins.
    pub(crate) at_out_frame: u64,
    /// Output info for the next track.
    pub(crate) output: OutputInfo,
    /// Source sample rate of the next track.
    pub(crate) source_rate: u32,
    /// Source channel count of the next track.
    pub(crate) source_channels: u16,
}

/// Reply sent back to [`crate::renderer::LocalRenderer`] once a seek completes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SeekAck {
    pub(crate) base_played: u64,
    pub(crate) base_offset: u64,
    pub(crate) position: Duration,
}

/// Reply sent back to [`crate::renderer::LocalRenderer`] once a stream rebuild completes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RebuildAck {
    pub(crate) base_offset: u64,
}

/// Commands from [`crate::renderer::LocalRenderer`] to its decoder thread.
pub(crate) enum DecoderCmd {
    /// Queue a same-rate track to play gaplessly after the currently queued track(s).
    QueueNext { source: Box<dyn Source>, output: OutputInfo },
    /// Seek within the currently audible track to `frame` (in source frames).
    Seek { frame: u64, ack: Sender<Result<SeekAck>> },
    /// Switch to a freshly opened sink stream described by `stream_info` and carry on from
    /// `resume_in_frame` of the currently audible track.
    Rebuild {
        ring: Producer<f32>,
        shared: Arc<Shared>,
        stream_info: StreamInfo,
        resume_in_frame: u64,
        ack: Sender<Result<RebuildAck>>,
    },
    /// Drop the track opened for gapless playback and not yet started. The current push continues.
    DropPending,
    /// Change the room correction. What is already in the ring keeps the old one, so a
    /// [`DecoderCmd::Seek`] to the current position follows.
    SetRoom { room: Option<RoomFilter>, ack: Sender<Result<()>> },
}

/// Parameters to start a decoder thread.
pub(crate) struct SpawnParams {
    pub(crate) source: Box<dyn Source>,
    pub(crate) output: OutputInfo,
    pub(crate) next: Option<(Box<dyn Source>, OutputInfo)>,
    pub(crate) ring: Producer<f32>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) channels: u16,
    pub(crate) rate: u32,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) pushed: Arc<AtomicU64>,
    pub(crate) boundaries: Arc<Mutex<VecDeque<TrackBoundary>>>,
    pub(crate) cmds: Receiver<DecoderCmd>,
    /// Frames of silence to push before the first track.
    pub(crate) silence: u64,
    /// Room correction, applied at the stream's rate.
    pub(crate) room: Option<RoomFilter>,
}

struct InFlightTrack {
    source: Box<dyn Source>,
    end_out: u64,
    output: OutputInfo,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts the decoder thread for a stream.
pub(crate) fn spawn(params: SpawnParams) -> Result<JoinHandle<Result<()>>> {
    let info = params.source.info().clone();
    let out_channels = usize::from(params.channels.max(1));
    let resampler = if params.rate == info.rate {
        None
    } else {
        Some(Resampler32::new(info.rate, params.rate, out_channels)?)
    };
    let stage = room_stage(params.room.as_ref(), params.rate, out_channels)?;
    let mut next_queue = VecDeque::new();
    if let Some(n) = params.next {
        next_queue.push_back(n);
    }
    let mut decoder = Decoder {
        source: params.source,
        current_output: params.output,
        next_queue,
        in_flight: VecDeque::new(),
        ring: params.ring,
        shared: params.shared,
        out_channels,
        out_rate: params.rate,
        resampler,
        room: params.room,
        stage,
        stream_base_out: 0,
        direct_frames: 0,
        total_pushed: 0,
        eof: false,
        cancel: params.cancel,
        pushed: params.pushed,
        boundaries: params.boundaries,
        cmds: params.cmds,
        buf: Vec::new(),
        mapped: Vec::new(),
        converted: Vec::new(),
        corrected: Vec::new(),
    };
    let silence = params.silence;
    std::thread::Builder::new()
        .name("dsdamp-decoder".to_owned())
        .spawn(move || {
            decoder.lead_in(silence)?;
            decoder.run()
        })
        .map_err(Error::Io)
}

/// The convolution for a stream, when there is room correction.
fn room_stage(room: Option<&RoomFilter>, rate: u32, channels: usize) -> Result<Option<RoomStage>> {
    room.map(|r| RoomStage::new(&r.for_stream(rate, channels)?)).transpose()
}

struct Decoder {
    source: Box<dyn Source>,
    current_output: OutputInfo,
    next_queue: VecDeque<(Box<dyn Source>, OutputInfo)>,
    in_flight: VecDeque<InFlightTrack>,
    ring: Producer<f32>,
    shared: Arc<Shared>,
    out_channels: usize,
    out_rate: u32,
    resampler: Option<Resampler32>,
    room: Option<RoomFilter>,
    /// `room` at this stream's rate. It neither adds nor loses frames, but holds some back
    /// until the end of the stream, so `total_pushed` can trail the frames resampled.
    stage: Option<RoomStage>,
    stream_base_out: u64,
    direct_frames: u64,
    total_pushed: u64,
    eof: bool,
    cancel: Arc<AtomicBool>,
    pushed: Arc<AtomicU64>,
    boundaries: Arc<Mutex<VecDeque<TrackBoundary>>>,
    cmds: Receiver<DecoderCmd>,
    buf: Vec<f32>,
    mapped: Vec<f32>,
    converted: Vec<f32>,
    corrected: Vec<f32>,
}

impl Decoder {
    /// Pushes `frames` of silence ahead of the first track. Track boundaries and the frame
    /// counts start after it, so the player's position excludes it.
    fn lead_in(&mut self, frames: u64) -> Result<()> {
        if frames == 0 {
            return Ok(());
        }
        let samples = usize::try_from(frames).unwrap_or(0) * self.out_channels;
        let zeros = vec![0.0f32; samples];
        if self.push_or_interrupt(&zeros)? {
            self.stream_base_out = frames;
            self.total_pushed = frames;
        }
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            while let Ok(cmd) = self.cmds.try_recv() {
                self.handle_cmd(cmd)?;
            }
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if self.shared.needs_rebuild() || self.eof {
                match self.cmds.recv_timeout(WAIT) {
                    Ok(cmd) => self.handle_cmd(cmd)?,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return Ok(()),
                }
                continue;
            }
            self.prune_in_flight();
            self.buf.clear();
            let n = self.source.read(&mut self.buf)?;
            if n == 0 {
                self.on_eof()?;
                continue;
            }
            let from_ch = usize::from(self.source.info().channels.max(1));
            self.mapped.clear();
            map_channels(&self.buf, from_ch, self.out_channels, &mut self.mapped);
            if self.resampler.is_some() {
                let mut conv = std::mem::take(&mut self.converted);
                conv.clear();
                if let Some(r) = &mut self.resampler {
                    r.push(&self.mapped, &mut conv)?;
                }
                self.emit(&conv)?;
                self.converted = conv;
            } else {
                let mapped = std::mem::take(&mut self.mapped);
                let ok = self.emit(&mapped)?;
                self.mapped = mapped;
                if ok {
                    self.direct_frames += n as u64;
                }
            }
        }
    }

    /// Applies room correction, if any, to `data` and pushes the result. Returns `false` when
    /// interrupted, as [`Self::push_or_interrupt`] does.
    fn emit(&mut self, data: &[f32]) -> Result<bool> {
        let Some(stage) = &mut self.stage else { return self.push_counted(data) };
        let mut corrected = std::mem::take(&mut self.corrected);
        corrected.clear();
        stage.push(data, &mut corrected)?;
        let ok = self.push_counted(&corrected);
        self.corrected = corrected;
        ok
    }

    /// Pushes what room correction held back, at the end of the last track.
    fn finish_room(&mut self) -> Result<bool> {
        let Some(stage) = &mut self.stage else { return Ok(true) };
        let mut rest = Vec::new();
        stage.finish(&mut rest)?;
        self.push_counted(&rest)
    }

    fn push_counted(&mut self, data: &[f32]) -> Result<bool> {
        let ok = self.push_or_interrupt(data)?;
        if ok {
            self.total_pushed += (data.len() / self.out_channels) as u64;
        }
        Ok(ok)
    }

    fn on_eof(&mut self) -> Result<()> {
        while let Ok(cmd) = self.cmds.try_recv() {
            let interrupts = !matches!(cmd, DecoderCmd::QueueNext { .. } | DecoderCmd::DropPending);
            self.handle_cmd(cmd)?;
            if interrupts || self.shared.needs_rebuild() {
                return Ok(());
            }
        }
        if let Some((next_src, next_out)) = self.next_queue.pop_front() {
            self.advance_gapless(next_src, next_out);
            return Ok(());
        }
        if self.resampler.is_some() {
            let mut conv = std::mem::take(&mut self.converted);
            conv.clear();
            if let Some(r) = &mut self.resampler {
                r.finish(&mut conv)?;
            }
            let ok = self.emit(&conv)?;
            self.converted = conv;
            if !ok {
                return Ok(());
            }
        }
        if !self.finish_room()? {
            return Ok(());
        }
        self.pushed.store(self.total_pushed, Ordering::Release);
        self.eof = true;
        Ok(())
    }

    fn advance_gapless(&mut self, next_source: Box<dyn Source>, next_output: OutputInfo) {
        let end_out = self.stream_base_out
            + self.resampler.as_ref().map_or(self.direct_frames, Resampler32::expected_output_frames);
        let next_info = next_source.info().clone();
        let old_source = std::mem::replace(&mut self.source, next_source);
        let old_output = std::mem::replace(&mut self.current_output, next_output.clone());
        self.in_flight.push_back(InFlightTrack { source: old_source, end_out, output: old_output });
        self.prune_in_flight();
        lock(&self.boundaries).push_back(TrackBoundary {
            at_out_frame: end_out,
            output: next_output,
            source_rate: next_info.rate,
            source_channels: next_info.channels,
        });
    }

    fn prune_in_flight(&mut self) {
        let played = self.shared.played_frames();
        while self.in_flight.front().is_some_and(|t| played >= t.end_out) {
            self.in_flight.pop_front();
        }
    }

    /// If the decoder already moved ahead into a gapless next track while `played` is still in
    /// an earlier track, restores that earlier track as `self.source` and re-queues the
    /// ahead-decoded track(s) at frame 0.
    fn restore_audible_track(&mut self, played: u64) {
        while self.in_flight.front().is_some_and(|t| played >= t.end_out) {
            self.in_flight.pop_front();
        }
        if self.in_flight.is_empty() {
            return;
        }
        let _ = self.source.seek(0);
        let mut to_requeue = Vec::new();
        while self.in_flight.len() > 1 {
            if let Some(mut t) = self.in_flight.pop_back() {
                let _ = t.source.seek(0);
                to_requeue.push((t.source, t.output));
            }
        }
        if let Some(audible) = self.in_flight.pop_front() {
            let displaced_src = std::mem::replace(&mut self.source, audible.source);
            let displaced_out = std::mem::replace(&mut self.current_output, audible.output);
            self.next_queue.push_front((displaced_src, displaced_out));
            for item in to_requeue {
                self.next_queue.push_front(item);
            }
        }
        lock(&self.boundaries).retain(|b| b.at_out_frame <= played);
    }

    fn handle_cmd(&mut self, cmd: DecoderCmd) -> Result<()> {
        match cmd {
            DecoderCmd::QueueNext { source, output } => {
                self.next_queue.push_back((source, output));
                Ok(())
            }
            DecoderCmd::Seek { frame, ack } => {
                let res = self.handle_seek(frame);
                let _ = ack.send(res);
                Ok(())
            }
            DecoderCmd::Rebuild { ring, shared, stream_info, resume_in_frame, ack } => {
                let res = self.handle_rebuild(ring, shared, stream_info, resume_in_frame);
                let _ = ack.send(res);
                Ok(())
            }
            DecoderCmd::DropPending => {
                self.next_queue.clear();
                Ok(())
            }
            DecoderCmd::SetRoom { room, ack } => {
                let res = room_stage(room.as_ref(), self.out_rate, self.out_channels).map(|stage| {
                    self.room = room;
                    self.stage = stage;
                });
                let _ = ack.send(res);
                Ok(())
            }
        }
    }

    fn wait_flush(&self) {
        self.shared.request_flush();
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        while self.shared.flush_pending()
            && !self.cancel.load(Ordering::Relaxed)
            && !self.shared.needs_rebuild()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn handle_seek(&mut self, target_frame: u64) -> Result<SeekAck> {
        let played_before = self.shared.played_frames();
        self.restore_audible_track(played_before);
        self.wait_flush();
        let played_after = self.shared.played_frames();
        let info = self.source.info().clone();
        let target = target_frame.min(info.frames);
        let preroll = self.resampler.as_ref().map_or(0, |r| target.min(r.preroll_frames() as u64));
        let landed_start = self.source.seek(target.saturating_sub(preroll))?;
        let actual_preroll = target.saturating_sub(landed_start);
        if let Some(r) = &mut self.resampler {
            r.reset_with_preroll(actual_preroll);
        }
        if let Some(stage) = &mut self.stage {
            stage.reset();
        }
        // The ack does not wait for room in the ring. If the ring is still full of pre-seek
        // samples, the next push waits for the callback to drop that prefix; commands are
        // still polled while it waits, and the callback keeps the samples pushed after the mark.
        self.stream_base_out = played_after;
        self.direct_frames = 0;
        self.total_pushed = played_after;
        self.pushed.store(u64::MAX, Ordering::Release);
        self.eof = false;
        let landed_out =
            (target as f64 * f64::from(self.out_rate) / f64::from(info.rate.max(1))).round() as u64;
        let position = Duration::from_secs_f64(target as f64 / f64::from(info.rate.max(1)));
        Ok(SeekAck { base_played: played_after, base_offset: landed_out, position })
    }

    fn handle_rebuild(
        &mut self,
        ring: Producer<f32>,
        shared: Arc<Shared>,
        stream_info: StreamInfo,
        resume_in_frame: u64,
    ) -> Result<RebuildAck> {
        let played_before = self.shared.played_frames();
        self.restore_audible_track(played_before);
        let rate = stream_info.rate;
        let out_channels = usize::from(stream_info.channels.max(1));
        let info = self.source.info().clone();
        let target = resume_in_frame.min(info.frames);
        let mut new_resampler =
            if rate == info.rate { None } else { Some(Resampler32::new(info.rate, rate, out_channels)?) };
        let preroll = new_resampler.as_ref().map_or(0, |r| target.min(r.preroll_frames() as u64));
        let landed_start = self.source.seek(target.saturating_sub(preroll))?;
        let actual_preroll = target.saturating_sub(landed_start);
        if let Some(r) = &mut new_resampler {
            r.reset_with_preroll(actual_preroll);
        }
        let stage = room_stage(self.room.as_ref(), rate, out_channels)?;
        self.current_output = output_info_for(&stream_info, info.rate);
        for (src, out) in &mut self.next_queue {
            *out = output_info_for(&stream_info, src.info().rate);
        }
        self.ring = ring;
        self.shared = shared;
        self.out_channels = out_channels;
        self.out_rate = rate;
        self.resampler = new_resampler;
        self.stage = stage;
        self.stream_base_out = 0;
        self.direct_frames = 0;
        self.total_pushed = 0;
        self.pushed.store(u64::MAX, Ordering::Release);
        self.eof = false;
        lock(&self.boundaries).clear();
        let base_offset = (target as f64 * f64::from(rate) / f64::from(info.rate.max(1))).round() as u64;
        Ok(RebuildAck { base_offset })
    }

    /// Pushes `data` into the ring, returning `Ok(true)` if all samples were pushed or
    /// `Ok(false)` if interrupted by a seek, rebuild or stream invalidation.
    fn push_or_interrupt(&mut self, mut data: &[f32]) -> Result<bool> {
        while !data.is_empty() {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if self.shared.needs_rebuild() {
                return Ok(false);
            }
            while let Ok(cmd) = self.cmds.try_recv() {
                let interrupts = !matches!(cmd, DecoderCmd::QueueNext { .. } | DecoderCmd::DropPending);
                self.handle_cmd(cmd)?;
                if interrupts {
                    return Ok(false);
                }
            }
            let n = self.ring.slots().min(data.len());
            if n == 0 {
                std::thread::sleep(WAIT);
                continue;
            }
            if let Ok(mut chunk) = self.ring.write_chunk(n) {
                let (a, b) = chunk.as_mut_slices();
                let split = a.len();
                a.copy_from_slice(&data[..split]);
                b.copy_from_slice(&data[split..n]);
                chunk.commit_all();
                // Counted before the next command is read, so a seek's watermark includes
                // this commit and nothing the seek itself pushes afterwards.
                self.shared.record_written(n as u64);
            }
            data = &data[n..];
        }
        Ok(true)
    }
}

/// Builds the [`OutputInfo`] for a track at `source_rate` playing into `stream_info`.
pub(crate) fn output_info_for(stream_info: &StreamInfo, source_rate: u32) -> OutputInfo {
    OutputInfo {
        device: stream_info.device.clone(),
        format: format!("PCM {}, {} ch", khz(stream_info.rate), stream_info.channels),
        rate: Some(stream_info.rate),
        resampled_from: (stream_info.rate != source_rate).then_some(source_rate),
        mixer: stream_info.mixer,
        delivery: crate::renderer::Delivery::Pcm,
    }
}

/// Maps interleaved frames of `from` channels to `to`: the common channels are kept, a mono
/// source plays on both of a stereo pair, and channels the source lacks are silent.
fn map_channels(src: &[f32], from: usize, to: usize, out: &mut Vec<f32>) {
    if from == to {
        out.extend_from_slice(src);
        return;
    }
    for frame in src.chunks_exact(from) {
        for c in 0..to {
            out.push(match (c, from) {
                (_, _) if c < from => frame[c],
                (1, 1) => frame[0],
                _ => 0.0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_channels_keeps_the_front_pair() {
        let mut out = Vec::new();
        map_channels(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3, 2, &mut out);
        assert_eq!(out, [1.0, 2.0, 4.0, 5.0]);
    }

    #[test]
    fn map_channels_doubles_mono_and_pads_with_silence() {
        let mut out = Vec::new();
        map_channels(&[1.0, 2.0], 1, 2, &mut out);
        assert_eq!(out, [1.0, 1.0, 2.0, 2.0]);
        out.clear();
        map_channels(&[1.0, 2.0, 3.0, 4.0], 2, 4, &mut out);
        assert_eq!(out, [1.0, 2.0, 0.0, 0.0, 3.0, 4.0, 0.0, 0.0]);
        out.clear();
        map_channels(&[1.0, 2.0], 1, 4, &mut out);
        assert_eq!(out, [1.0, 1.0, 0.0, 0.0, 2.0, 2.0, 0.0, 0.0]);
    }
}
