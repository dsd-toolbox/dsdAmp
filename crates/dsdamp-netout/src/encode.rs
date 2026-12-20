//! A track to 24-bit FLAC at a rate the target takes.

use crate::error::{Error, Result};
use crate::flac::{FlacWriter, to_i24};
use dsdamp_engine::resample::Resampler32;
use dsdamp_engine::source::{Source, TrackInfo};
use std::io::{Seek, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The rate a target that takes at most `max` Hz gets for a `rate` Hz track: the track's
/// rate when it fits, otherwise the track's rate halved until it fits (88.2 kHz to 44.1 kHz,
/// 192 kHz to 48 kHz), so the conversion stays in the track's rate family.
pub fn target_rate(rate: u32, max: u32) -> u32 {
    let mut r = rate.max(1);
    while r > max {
        r /= 2;
    }
    r
}

/// What [`encode`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoded {
    /// Frames per second.
    pub rate: u32,
    /// Channels.
    pub channels: u16,
    /// Frames in all.
    pub frames: u64,
}

/// The format [`encode`] writes for a track: known before encoding starts, so a speaker can be
/// told the format and duration while the file is still being written.
pub fn plan(info: &TrackInfo, max_rate: u32) -> Encoded {
    let channels = info.channels.clamp(1, 2);
    let rate = target_rate(info.rate, max_rate);
    let frames = if rate == info.rate {
        info.frames
    } else {
        (info.frames as f64 * f64::from(rate) / f64::from(info.rate)).round() as u64
    };
    Encoded { rate, channels, frames }
}

/// Reads `source` to its end and writes it to `out` as 24-bit FLAC at
/// [`target_rate`]`(rate, max_rate)`, with at most two channels (more are cut to the front
/// pair). Checks `cancel` between blocks.
pub fn encode<W: Write + Seek>(
    source: &mut dyn Source,
    max_rate: u32,
    out: W,
    cancel: &AtomicBool,
) -> Result<(Encoded, W)> {
    encode_counted(source, max_rate, out, cancel, &AtomicU64::new(0))
}

/// [`encode`], adding each block's frames to `done` as it is handed to the encoder.
pub fn encode_counted<W: Write + Seek>(
    source: &mut dyn Source,
    max_rate: u32,
    out: W,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> Result<(Encoded, W)> {
    let info = source.info().clone();
    let from = usize::from(info.channels.max(1));
    let Encoded { rate, channels, frames } = plan(&info, max_rate);
    let to = usize::from(channels);
    let mut flac = FlacWriter::new(out, channels, rate, Some(frames))?;
    let mut resampler = if rate == info.rate { None } else { Some(Resampler32::new(info.rate, rate, to)?) };
    let (mut buf, mut mapped, mut resampled, mut ints) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut written = 0u64;
    let mut emit = |pcm: &[f32], ints: &mut Vec<i32>, flac: &mut FlacWriter<W>| -> Result<()> {
        ints.clear();
        to_i24(pcm, ints);
        let n = (pcm.len() / to) as u64;
        written += n;
        flac.write(ints)?;
        done.fetch_add(n, Ordering::Relaxed);
        Ok(())
    };
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        buf.clear();
        if source.read(&mut buf)? == 0 {
            break;
        }
        mapped.clear();
        if from == to {
            mapped.extend_from_slice(&buf);
        } else {
            for f in buf.chunks_exact(from) {
                mapped.extend_from_slice(&f[..to]);
            }
        }
        match &mut resampler {
            Some(r) => {
                resampled.clear();
                r.push(&mapped, &mut resampled)?;
                emit(&resampled, &mut ints, &mut flac)?;
            }
            None => emit(&mapped, &mut ints, &mut flac)?,
        }
    }
    if let Some(r) = &mut resampler {
        resampled.clear();
        r.finish(&mut resampled)?;
        emit(&resampled, &mut ints, &mut flac)?;
    }
    let out = flac.finish()?;
    Ok((Encoded { rate, channels, frames: written }, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_stay_in_their_family() {
        assert_eq!(target_rate(88_200, 48_000), 44_100);
        assert_eq!(target_rate(176_400, 48_000), 44_100);
        assert_eq!(target_rate(192_000, 48_000), 48_000);
        assert_eq!(target_rate(44_100, 48_000), 44_100);
        assert_eq!(target_rate(88_200, 96_000), 88_200);
        assert_eq!(target_rate(352_800, 96_000), 88_200);
        assert_eq!(target_rate(32_000, 48_000), 32_000);
    }
}
