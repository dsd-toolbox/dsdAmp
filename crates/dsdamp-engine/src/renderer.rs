//! Renderers: where a track plays. A local renderer pushes PCM into a [`PcmSink`]; network
//! renderers (later) hand a stream to a device that pulls it.

use crate::error::Result;
use crate::source::{Source, khz};
pub use dsdamp_sink::pcm::MixerResampling;
use dsdamp_sink::pcm::{PcmSink, Shared, StreamSpec};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Progress {
    /// Time played.
    pub position: Duration,
    /// The track has played to its end.
    pub finished: bool,
}

impl Progress {
    /// `position` played; `finished` when the track has played to its end.
    pub fn new(position: Duration, finished: bool) -> Progress {
        Progress { position, finished }
    }
}

/// Where tracks play. The player calls these from its own thread, one track at a time.
pub trait Renderer: Send + fmt::Debug {
    /// A name for display.
    fn name(&self) -> String;
    /// Starts playing `source` from its beginning, replacing what played before.
    fn start(&mut self, source: Box<dyn Source>) -> Result<OutputInfo>;
    /// Pauses or resumes the current track.
    fn set_paused(&mut self, paused: bool) -> Result<()>;
    /// Stops the current track and releases the output.
    fn stop(&mut self);
    /// How far the current track has got; an error if playing failed.
    fn poll(&mut self) -> Result<Progress>;
}

/// Plays through a local [`PcmSink`]: a decoder thread reads the source and fills the
/// sink's ring.
#[derive(Debug)]
pub struct LocalRenderer<S: PcmSink> {
    sink: S,
    current: Option<Playing>,
}

#[derive(Debug)]
struct Playing {
    stream: Arc<Shared>,
    rate: u32,
    cancel: Arc<AtomicBool>,
    /// Frames the decoder pushed in all; `u64::MAX` until it has finished.
    pushed: Arc<AtomicU64>,
    decoder: Option<JoinHandle<Result<()>>>,
    /// Keeps the output open.
    _guard: PcmStreamGuard,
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
        LocalRenderer { sink, current: None }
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
        self.stop();
        let info = source.info().clone();
        let stream =
            self.sink.open(StreamSpec { channels: device_channels(info.channels), rate: info.rate })?;
        let out = OutputInfo {
            device: stream.info.device.clone(),
            format: format!("PCM {}, {} ch", khz(stream.info.rate), stream.info.channels),
            rate: Some(stream.info.rate),
            resampled_from: (stream.info.rate != info.rate).then_some(info.rate),
            mixer: stream.info.mixer,
        };
        let (shared, rate, stream_channels) =
            (Arc::clone(stream.shared()), stream.info.rate, stream.info.channels);
        let cancel = Arc::new(AtomicBool::new(false));
        let pushed = Arc::new(AtomicU64::new(u64::MAX));
        let (producer, guard) = stream.into_parts();
        let decoder = crate::decode::spawn(
            source,
            producer,
            stream_channels,
            rate,
            Arc::clone(&cancel),
            Arc::clone(&pushed),
        )?;
        self.current = Some(Playing {
            stream: shared,
            rate,
            cancel,
            pushed,
            decoder: Some(decoder),
            _guard: PcmStreamGuard(guard),
        });
        Ok(out)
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
                d.join().map_err(|_| crate::Error::Renderer("decoder thread panicked".to_owned()))??;
            }
        }
        let played = p.stream.played_frames();
        let pushed = p.pushed.load(Ordering::Acquire);
        Ok(Progress {
            position: Duration::from_secs_f64(played as f64 / f64::from(p.rate.max(1))),
            finished: pushed != u64::MAX && played >= pushed,
        })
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
        };
        assert_eq!(direct.describe(), "PCM 44.1 kHz, 2 ch");

        let engine_only = OutputInfo {
            device: "null".to_owned(),
            format: "PCM 48 kHz, 2 ch".to_owned(),
            rate: Some(48_000),
            resampled_from: Some(44_100),
            mixer: MixerResampling::None,
        };
        assert_eq!(engine_only.describe(), "PCM 48 kHz, 2 ch, resampled from 44.1 kHz");

        let mixer_same = OutputInfo {
            device: "speakers".to_owned(),
            format: "PCM 48 kHz, 2 ch".to_owned(),
            rate: Some(48_000),
            resampled_from: Some(44_100),
            mixer: MixerResampling::Known { rate: 48_000 },
        };
        assert_eq!(mixer_same.describe(), "PCM 48 kHz, 2 ch, resampled from 44.1 kHz, OS mixer at 48 kHz");

        let mixer_diff = OutputInfo {
            device: "speakers".to_owned(),
            format: "PCM 44.1 kHz, 2 ch".to_owned(),
            rate: Some(44_100),
            resampled_from: None,
            mixer: MixerResampling::Known { rate: 48_000 },
        };
        assert_eq!(mixer_diff.describe(), "PCM 44.1 kHz, 2 ch, OS mixer resamples to 48 kHz");

        let mixer_unknown = OutputInfo {
            device: "default".to_owned(),
            format: "PCM 44.1 kHz, 2 ch".to_owned(),
            rate: Some(44_100),
            resampled_from: None,
            mixer: MixerResampling::MayResample,
        };
        assert_eq!(mixer_unknown.describe(), "PCM 44.1 kHz, 2 ch, OS mixer may resample");
    }
}
