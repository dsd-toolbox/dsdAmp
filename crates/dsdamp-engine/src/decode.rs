//! The decoder thread of a local renderer: source to ring.

use crate::error::{Error, Result};
use crate::source::Source;
use dsdamp_sink::rtrb::Producer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long the decoder waits for room in a full ring.
const WAIT: Duration = Duration::from_millis(5);

/// Starts a thread that reads `source`, maps it to the ring's channel count and pushes it into
/// `ring` at `rate`, until the source ends or `cancel` is set. When it has pushed everything,
/// it stores the frame count in `pushed`.
pub(crate) fn spawn(
    mut source: Box<dyn Source>,
    mut ring: Producer<f32>,
    rate: u32,
    cancel: Arc<AtomicBool>,
    pushed: Arc<AtomicU64>,
) -> Result<JoinHandle<Result<()>>> {
    let info = source.info().clone();
    if rate != info.rate {
        return Err(Error::Unsupported(format!(
            "the output plays {rate} Hz and the track is {} Hz; resampling is not built yet",
            info.rate
        )));
    }
    let from = usize::from(info.channels.max(1));
    let to = usize::from(crate::renderer::device_channels(info.channels));
    std::thread::Builder::new()
        .name("dsdamp-decoder".to_owned())
        .spawn(move || {
            let mut buf = Vec::new();
            let mut mapped = Vec::new();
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
                push_all(&mut ring, &mapped, &cancel)?;
                total += n as u64;
            }
            pushed.store(total, Ordering::Release);
            Ok(())
        })
        .map_err(Error::Io)
}

/// Keeps the first `to` of every `from` interleaved channels.
fn map_channels(src: &[f32], from: usize, to: usize, out: &mut Vec<f32>) {
    if from == to {
        out.extend_from_slice(src);
    } else {
        for frame in src.chunks_exact(from) {
            out.extend_from_slice(&frame[..to.min(from)]);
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
}
