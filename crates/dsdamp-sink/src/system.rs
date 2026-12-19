//! The system's default output through cpal (feature `cpal`): whatever the operating system
//! routes it to, Bluetooth earbuds and speakers included. The OS mixer may resample and
//! applies the system volume, so this path is never bit-perfect.
//!
//! The stream lives on its own thread (cpal streams are not `Send` on every platform); the
//! callback only copies frames out of the ring with [`crate::pcm::fill`] and converts them to
//! the device's sample format through a buffer allocated before the stream starts.

use crate::error::{Error, Result};
use crate::pcm::{PcmSink, PcmStream, Shared, StreamInfo, StreamSpec, fill, ring_for};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Samples converted per step in the callback; the buffer is allocated once.
const SCRATCH: usize = 1 << 14;

/// The system's default output device.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSink;

impl SystemSink {
    /// The system's default output.
    pub fn new() -> SystemSink {
        SystemSink
    }
}

/// Picks a configuration: the track's rate and channel count if the device takes them
/// (`f32` preferred), otherwise the device's default configuration.
fn choose(device: &cpal::Device, spec: StreamSpec) -> Result<SupportedStreamConfig> {
    let rank = |f: SampleFormat| match f {
        SampleFormat::F32 => 0,
        SampleFormat::I32 => 1,
        SampleFormat::I16 => 2,
        _ => 9,
    };
    let mut exact: Vec<SupportedStreamConfig> = device
        .supported_output_configs()
        .map_err(|e| Error::Device(e.to_string()))?
        .filter(|r| r.channels() == spec.channels && rank(r.sample_format()) < 9)
        .filter_map(|r| r.try_with_sample_rate(spec.rate))
        .collect();
    exact.sort_by_key(|c| rank(c.sample_format()));
    if let Some(c) = exact.into_iter().next() {
        return Ok(c);
    }
    device
        .default_output_config()
        .map_err(|e| Error::Device(e.to_string()))
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut ring: crate::rtrb::Consumer<f32>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let mut scratch = vec![0.0f32; SCRATCH - SCRATCH % channels.max(1)];
    device
        .build_output_stream(
            config,
            move |out: &mut [T], _| {
                for part in out.chunks_mut(scratch.len()) {
                    let buf = &mut scratch[..part.len()];
                    fill(&mut ring, &shared, channels, buf);
                    for (o, &s) in part.iter_mut().zip(buf.iter()) {
                        *o = T::from_sample(s);
                    }
                }
            },
            // The player notices a stalled stream through its counters.
            |_| {},
            None,
        )
        .map_err(|e| Error::Device(e.to_string()))
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            // Nothing to recover from a panicked stream thread.
            let _ = t.join();
        }
    }
}

impl PcmSink for SystemSink {
    fn name(&self) -> String {
        "system output".to_owned()
    }

    fn open(&mut self, spec: StreamSpec) -> Result<PcmStream> {
        let (tx, rx) = mpsc::channel::<Result<(StreamInfo, crate::rtrb::Producer<f32>)>>();
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("dsdamp-system-output".to_owned())
                .spawn(move || {
                    let stream = match start(spec, shared) {
                        Ok((stream, info, producer)) => {
                            let _ = tx.send(Ok((info, producer)));
                            stream
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    };
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::park_timeout(Duration::from_millis(200));
                    }
                    drop(stream);
                })
                .map_err(|e| Error::Device(format!("output thread: {e}")))?
        };
        let running = Running {
            stop,
            thread: Some(thread),
        };
        let (info, producer) = rx
            .recv()
            .map_err(|_| Error::Device("the output thread stopped".to_owned()))??;
        Ok(PcmStream::new(info, producer, shared, Box::new(running)))
    }
}

fn start(
    spec: StreamSpec,
    shared: Arc<Shared>,
) -> Result<(cpal::Stream, StreamInfo, crate::rtrb::Producer<f32>)> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| Error::Device("no default output device".to_owned()))?;
    let name = device
        .description()
        .map_or_else(|_| "default output".to_owned(), |d| d.to_string());
    let supported = choose(&device, spec)?;
    let config = supported.config();
    let info = StreamInfo {
        channels: config.channels,
        rate: config.sample_rate,
        device: name,
    };
    let (producer, consumer) = ring_for(&info);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, config, consumer, shared),
        SampleFormat::I32 => build::<i32>(&device, config, consumer, shared),
        SampleFormat::I16 => build::<i16>(&device, config, consumer, shared),
        SampleFormat::U16 => build::<u16>(&device, config, consumer, shared),
        f => Err(Error::Unsupported(format!("device sample format {f}"))),
    }?;
    stream.play().map_err(|e| Error::Device(e.to_string()))?;
    Ok((stream, info, producer))
}
