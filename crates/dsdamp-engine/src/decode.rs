//! The decoder thread of a local renderer: source to ring.

use crate::error::{Error, Result};
use crate::resample::Resampler32;
use crate::source::Source;
use dsdamp_sink::rtrb::Producer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long the decoder waits for room in a full ring.
const WAIT: Duration = Duration::from_millis(5);

/// Starts a thread that reads `source`, maps it to `channels` (the ring's channel count),
/// converts it to `rate` if the track has another, and pushes it into `ring`, until the source
/// ends or `cancel` is set. When it has pushed everything, it stores the frame count in
/// `pushed`.
pub(crate) fn spawn(
    mut source: Box<dyn Source>,
    mut ring: Producer<f32>,
    channels: u16,
    rate: u32,
    cancel: Arc<AtomicBool>,
    pushed: Arc<AtomicU64>,
) -> Result<JoinHandle<Result<()>>> {
    let info = source.info().clone();
    let from = usize::from(info.channels.max(1));
    let to = usize::from(channels.max(1));
    let mut resampler = if rate == info.rate { None } else { Some(Resampler32::new(info.rate, rate, to)?) };
    std::thread::Builder::new()
        .name("dsdamp-decoder".to_owned())
        .spawn(move || {
            let mut buf = Vec::new();
            let mut mapped = Vec::new();
            let mut converted = Vec::new();
            let mut total = 0u64;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                buf.clear();
                let n = source.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                mapped.clear();
                map_channels(&buf, from, to, &mut mapped);
                if let Some(r) = &mut resampler {
                    converted.clear();
                    r.push(&mapped, &mut converted)?;
                    push_all(&mut ring, &converted, &cancel)?;
                    total += (converted.len() / to) as u64;
                } else {
                    push_all(&mut ring, &mapped, &cancel)?;
                    total += n as u64;
                }
            }
            if let Some(r) = &mut resampler {
                converted.clear();
                r.finish(&mut converted)?;
                push_all(&mut ring, &converted, &cancel)?;
                total += (converted.len() / to) as u64;
            }
            pushed.store(total, Ordering::Release);
            Ok(())
        })
        .map_err(Error::Io)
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

/// Pushes every sample of `data`, waiting while the ring is full.
fn push_all(ring: &mut Producer<f32>, mut data: &[f32], cancel: &AtomicBool) -> Result<()> {
    while !data.is_empty() {
        let n = ring.slots().min(data.len());
        if n == 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            std::thread::sleep(WAIT);
            continue;
        }
        if let Ok(mut chunk) = ring.write_chunk(n) {
            let (a, b) = chunk.as_mut_slices();
            let split = a.len();
            a.copy_from_slice(&data[..split]);
            b.copy_from_slice(&data[split..n]);
            chunk.commit_all();
        }
        data = &data[n..];
    }
    Ok(())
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
