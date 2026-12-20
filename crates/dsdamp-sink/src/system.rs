//! The system's default output through cpal (feature `cpal`): whatever the operating system
//! routes it to, Bluetooth earbuds and speakers included. The OS mixer may resample and
//! applies the system volume, so this path is never bit-perfect.
//!
//! The stream lives on its own thread (cpal streams are not `Send` on every platform); the
//! callback only copies frames out of the ring with [`crate::pcm::fill`] and converts them to
//! the device's sample format through a buffer allocated before the stream starts.

use crate::error::{Error, Result};
use crate::pcm::{MixerResampling, PcmSink, PcmStream, Shared, StreamInfo, StreamSpec, fill, ring_for};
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

fn sample_rank(f: SampleFormat) -> u8 {
    match f {
        SampleFormat::F32 => 0,
        SampleFormat::I32 => 1,
        SampleFormat::I16 => 2,
        SampleFormat::U16 => 3,
        _ => 9,
    }
}

/// Picks a supported configuration matching `channels` and `rate` (`f32` preferred).
fn find_exact(device: &cpal::Device, channels: u16, rate: u32) -> Result<Option<SupportedStreamConfig>> {
    let mut exact: Vec<SupportedStreamConfig> = device
        .supported_output_configs()
        .map_err(|e| Error::Device(e.to_string()))?
        .filter(|r| r.channels() == channels && sample_rank(r.sample_format()) < 9)
        .filter_map(|r| r.try_with_sample_rate(rate))
        .collect();
    exact.sort_by_key(|c| sample_rank(c.sample_format()));
    Ok(exact.into_iter().next())
}

/// Picks a configuration for the host backend and reports what is known about OS-mixer
/// resampling.
///
/// - On WASAPI shared mode, cpal enables `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`, so
///   `supported_output_configs` accepts common rates while Windows silently resamples
///   everything to the mix format returned by `default_output_config` (`GetMixFormat`).
///   Opening at the mix rate avoids silent double resampling and exposes the exact mixer rate.
/// - On CoreAudio, cpal asks the device to switch to the chosen nominal rate, but the shared
///   `DefaultOutput` AudioUnit still resamples if the hardware stays at another rate or
///   reroutes; we re-check the device's nominal rate after opening.
/// - On Linux ALSA `default` (typically PipeWire, PulseAudio or `dmix`), and on PipeWire or
///   PulseAudio hosts, the backend cannot guarantee that the sound server passes the stream
///   without resampling, so we report [`MixerResampling::MayResample`].
fn choose(
    host_name: &str,
    device: &cpal::Device,
    spec: StreamSpec,
) -> Result<(SupportedStreamConfig, MixerResampling)> {
    if host_name.eq_ignore_ascii_case("wasapi") {
        let default = device.default_output_config().map_err(|e| Error::Device(e.to_string()))?;
        let mix_rate = default.sample_rate();
        let chosen = if sample_rank(default.sample_format()) < 9 {
            default
        } else {
            find_exact(device, default.channels(), mix_rate)?.unwrap_or(default)
        };
        return Ok((chosen, MixerResampling::Known { rate: mix_rate }));
    }
    if let Some(c) = find_exact(device, spec.channels, spec.rate)? {
        return Ok((c, MixerResampling::MayResample));
    }
    let default = device.default_output_config().map_err(|e| Error::Device(e.to_string()))?;
    Ok((default, MixerResampling::MayResample))
}

/// Checks whether the backend can tell us after stream creation that the device is running at
/// another rate than `stream_rate`.
fn refine_mixer(
    host_name: &str,
    device: &cpal::Device,
    stream_rate: u32,
    initial: MixerResampling,
) -> MixerResampling {
    if host_name.eq_ignore_ascii_case("coreaudio") {
        if let Ok(actual) = device.default_output_config() {
            if actual.sample_rate() != stream_rate {
                return MixerResampling::Known { rate: actual.sample_rate() };
            }
        }
    }
    initial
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
    let err_shared = Arc::clone(&shared);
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
            move |err| {
                // Signal a rebuild on device changes or stream invalidation (Bluetooth profile
                // switches, unplugged headsets). Transient underruns and RT promotion denials
                // keep the stream running.
                if !matches!(err.kind(), cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied) {
                    err_shared.mark_needs_rebuild();
                }
            },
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
        let running = Running { stop, thread: Some(thread) };
        let (info, producer) =
            rx.recv().map_err(|_| Error::Device("the output thread stopped".to_owned()))??;
        Ok(PcmStream::new(info, producer, shared, Box::new(running)))
    }
}

fn start(
    spec: StreamSpec,
    shared: Arc<Shared>,
) -> Result<(cpal::Stream, StreamInfo, crate::rtrb::Producer<f32>)> {
    let host = cpal::default_host();
    let host_name = host.id().name();
    let device =
        host.default_output_device().ok_or_else(|| Error::Device("no default output device".to_owned()))?;
    let name = device.description().map_or_else(|_| "default output".to_owned(), |d| d.to_string());
    let (supported, mixer) = choose(host_name, &device, spec)?;
    let config = supported.config();
    let mut info = StreamInfo { channels: config.channels, rate: config.sample_rate, device: name, mixer };
    shared.configure_ramp(info.rate);
    let (producer, consumer) = ring_for(&info);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, config, consumer, shared),
        SampleFormat::I32 => build::<i32>(&device, config, consumer, shared),
        SampleFormat::I16 => build::<i16>(&device, config, consumer, shared),
        SampleFormat::U16 => build::<u16>(&device, config, consumer, shared),
        f => Err(Error::Unsupported(format!("device sample format {f}"))),
    }?;
    info.mixer = refine_mixer(host_name, &device, info.rate, info.mixer);
    stream.play().map_err(|e| Error::Device(e.to_string()))?;
    Ok((stream, info, producer))
}

#[cfg(test)]
mod device_test {
    use super::*;
    use cpal::traits::HostTrait;
    use std::time::{Duration, Instant};

    /// Opens the default output and pushes about 100 ms of silence.
    ///
    /// Ignored in ordinary runs. The macOS nightly runs it. A hosted runner may have no
    /// default device; that is reported and is not a failure. This is not a DAC. A real DAC
    /// adds a DoP listen and, later, native DSD (#7). DoP frames are not in this crate yet.
    #[test]
    #[ignore = "opens the default output; the macOS nightly runs it"]
    fn default_device_accepts_a_short_pcm_buffer() {
        let host = cpal::default_host();
        let host_name = host.id().name();
        if host.default_output_device().is_none() {
            println!("no default output device; this is not a DAC pass");
            return;
        }
        if cfg!(target_os = "macos") {
            assert!(host_name.eq_ignore_ascii_case("coreaudio"), "macOS host was {host_name}");
        }
        let mut sink = SystemSink::new();
        let mut stream = sink.open(StreamSpec { channels: 2, rate: 48_000 }).expect("default output opened");
        assert!(!stream.info.device.is_empty());
        let frames = (stream.info.rate / 10).max(1) as usize;
        let samples = frames * usize::from(stream.info.channels.max(1));
        let deadline = Instant::now() + Duration::from_secs(5);
        for _ in 0..samples {
            while stream.producer.push(0.0).is_err() {
                assert!(Instant::now() < deadline, "output did not take the buffer");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        std::thread::sleep(Duration::from_millis(200));
        println!("played {samples} samples on {} via {host_name}", stream.info.device);
    }
}
