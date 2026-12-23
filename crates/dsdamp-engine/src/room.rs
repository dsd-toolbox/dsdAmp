//! Room correction: a listener's impulse response (WAV or FLAC, as measurement programs export
//! it) convolved with the audio.
//!
//! [`RoomFilter`] reads and checks the file. A response is made for one sample rate; where the
//! audio runs at another, the response is resampled and scaled so that its gain stays, so one
//! file serves every track.
//!
//! - The PCM path applies it on the decoder thread, at the output stream's rate, after the
//!   resampler.
//! - A conversion to DSD hands it to dsd-upsample ([`RoomFilter::for_conversion`]), which
//!   applies it before the modulator.
//!
//! Both remove the filter's delay: the position of the largest absolute value, and for several
//! channels the smallest of these, so the time between the channels stays as measured.

pub(crate) mod stage;

use crate::error::{Error, Result};
use crate::resample::{Resampler32, gcd};
use dsd_upsample::Room;
use dsd_upsample::room::{MAX_TAPS, ROOM_RATES};
use dsd2pcm::Input;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Frames of silence put before and after a response before it is resampled, so that the
/// resampler's own ringing around a response that starts or ends abruptly is kept.
const PAD: usize = 640;
/// Frames read from the file at once.
const READ: usize = 65_536;
/// The most channels a response may have.
const MAX_CHANNELS: usize = 6;
/// The longest response used on a PCM stream after resampling, in taps.
const MAX_STREAM_TAPS: usize = 1 << 21;
/// The rate dsd-upsample's [`Room`] is told when it can't name the real one. Only its checks,
/// its delay and its peak gain are used then, and none of them depends on the rate.
const NOMINAL_RATE: u32 = ROOM_RATES[0];

/// A room-correction filter read from a file. Cloning it shares the response.
#[derive(Clone, Debug)]
pub struct RoomFilter {
    path: PathBuf,
    rate: u32,
    /// The response. Its own rate is [`NOMINAL_RATE`] when dsd-upsample has no such rate.
    room: Arc<Room>,
    peak_gain_db: f64,
}

/// A response at a stream's rate, one per stream channel.
#[derive(Clone, Debug)]
pub(crate) struct StreamTaps {
    /// Equal lengths. `None` leaves that channel as it is.
    pub(crate) taps: Vec<Option<Vec<f64>>>,
    /// Taps before the instant the response is centred on; removed from the output.
    pub(crate) delay: usize,
    /// The stream's rate.
    pub(crate) rate: u32,
}

fn refuse(path: &Path, why: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("room filter {}: {why}", path.display()))
}

/// The PCM rate a conversion works at first: 48 kHz-family input is resampled by 147/160.
fn conversion_base(rate: u32) -> Option<u32> {
    match rate {
        48_000 | 96_000 | 192_000 | 384_000 => Some(rate / 160 * 147),
        44_100 | 88_200 | 176_400 | 352_800 => Some(rate),
        // DSD has its first PCM at 352.8 kHz.
        2_822_400 | 5_644_800 | 11_289_600 => Some(352_800),
        _ => None,
    }
}

/// `taps` made for `from` Hz as they are at `to` Hz, scaled so that the gain stays, and the
/// position there of tap `delay`.
fn resample_taps(taps: &[Vec<f64>], delay: usize, from: u32, to: u32) -> Result<(Vec<Vec<f64>>, usize)> {
    let ratio = f64::from(to) / f64::from(from.max(1));
    // As much silence in front as puts tap `delay` on a whole sample at `to`, so the music is
    // not shifted by a fraction of one. Rates without a short common step get the nearest.
    let step = (from / gcd(from, to).max(1)) as usize;
    let front = if step <= PAD { (PAD + delay).next_multiple_of(step) - delay } else { PAD };
    let mut out = Vec::with_capacity(taps.len());
    for channel in taps {
        let mut input = vec![0.0f32; front + channel.len() + PAD];
        for (slot, v) in input[front..].iter_mut().zip(channel) {
            *slot = *v as f32;
        }
        let mut resampler = Resampler32::new(from, to, 1)?;
        let mut resampled = Vec::new();
        resampler.push(&input, &mut resampled)?;
        resampler.finish(&mut resampled)?;
        out.push(resampled.iter().map(|v| f64::from(*v) / ratio).collect());
    }
    Ok((out, ((front + delay) as f64 * ratio).round() as usize))
}

impl RoomFilter {
    /// Reads an impulse response: WAV or FLAC at 44.1 to 384 kHz (either rate family), one
    /// channel for all channels of the music or one for each (up to 6), at most 131,072 taps.
    pub fn open(path: &Path) -> Result<RoomFilter> {
        let Input::Pcm(mut reader) = dsd2pcm::open_input(path)? else {
            return Err(refuse(path, "an impulse response is PCM (WAV or FLAC), not DSD"));
        };
        let info = reader.info();
        let rate = info.sample_rate;
        if rate > 384_000 || conversion_base(rate).is_none() {
            return Err(refuse(path, format!("{rate} Hz is not a supported rate (44.1 to 384 kHz)")));
        }
        let channels = usize::from(info.channels);
        if !(1..=MAX_CHANNELS).contains(&channels) {
            return Err(refuse(path, format!("{channels} channels (1 to {MAX_CHANNELS} are supported)")));
        }
        let too_long = |frames: &dyn std::fmt::Display| {
            refuse(path, format!("{frames} taps (1 to {MAX_TAPS} are supported)"))
        };
        if info.frames == 0 || info.frames > MAX_TAPS as u64 {
            return Err(too_long(&info.frames));
        }
        let mut taps = vec![Vec::<f64>::new(); channels];
        while reader.read_frames(READ, &mut taps)? > 0 {
            // The header's length is a claim; the data decides.
            if taps[0].len() > MAX_TAPS {
                return Err(too_long(&format_args!("more than {MAX_TAPS}")));
            }
        }
        let nominal = if ROOM_RATES.contains(&rate) { rate } else { NOMINAL_RATE };
        // Room checks the rest: equal lengths, finite values, not all zeros.
        let room = Room::new(nominal, taps).map_err(|e| refuse(path, e))?;
        let peak_gain_db = room.peak_gain_db();
        if !peak_gain_db.is_finite() {
            return Err(refuse(path, "its gain is not finite"));
        }
        Ok(RoomFilter { path: path.to_owned(), rate, room: Arc::new(room), peak_gain_db })
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The rate the response was made for, in Hz.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Responses in the file: one for every channel of the music, or one each.
    pub fn channels(&self) -> usize {
        self.room.channels()
    }

    /// Taps per response.
    #[expect(clippy::len_without_is_empty, reason = "a filter has at least one tap")]
    pub fn len(&self) -> usize {
        self.room.len()
    }

    /// The filter's largest gain at any frequency, in decibels. Above 0 it can push loud music
    /// past full scale; that much headroom prevents it.
    pub fn peak_gain_db(&self) -> f64 {
        self.peak_gain_db
    }

    fn responses(&self) -> Vec<Vec<f64>> {
        (0..self.room.channels()).map(|c| self.room.taps(c).to_vec()).collect()
    }

    /// The filter for a conversion of input at `input_rate` (PCM frames or DSD bits per second)
    /// by dsd-upsample, which applies a filter only at a rate the conversion passes through:
    /// the input's 44.1 kHz-family rate, or a doubling of it up to 352.8 kHz. For DSD input
    /// that is 352.8 kHz only. A response at another rate is resampled to the nearest of these.
    pub fn for_conversion(&self, input_rate: u32) -> Result<Arc<Room>> {
        let base = conversion_base(input_rate).ok_or_else(|| {
            Error::Unsupported(format!("room correction for input at {input_rate} Hz is not supported"))
        })?;
        let own = conversion_base(self.rate).unwrap_or(NOMINAL_RATE);
        let rate = own.max(base);
        if rate == self.rate {
            return Ok(Arc::clone(&self.room));
        }
        let (taps, _) = resample_taps(&self.responses(), self.room.delay(), self.rate, rate)?;
        let len = taps.first().map_or(0, Vec::len);
        if len > MAX_TAPS {
            return Err(refuse(
                &self.path,
                format!("{len} taps once resampled to {rate} Hz for this conversion (at most {MAX_TAPS})"),
            ));
        }
        Ok(Arc::new(Room::new(rate, taps).map_err(|e| refuse(&self.path, e))?))
    }

    /// The responses for a PCM stream at `rate` with `channels` channels.
    ///
    /// A single response serves every channel. A mono stream, which the output plays on both
    /// sides, gets the mean of the first two. Channels past the last response stay as they are.
    pub(crate) fn for_stream(&self, rate: u32, channels: usize) -> Result<StreamTaps> {
        let mut responses = self.responses();
        if channels == 1 && responses.len() > 1 {
            let mean = responses[0].iter().zip(&responses[1]).map(|(l, r)| (l + r) / 2.0).collect();
            responses = vec![mean];
        }
        let mut delay = self.room.delay();
        if rate != self.rate {
            (responses, delay) = resample_taps(&responses, delay, self.rate, rate)?;
        }
        let len = responses.first().map_or(0, Vec::len);
        if len > MAX_STREAM_TAPS {
            return Err(refuse(&self.path, format!("too long for an output at {rate} Hz")));
        }
        let taps = if responses.len() == 1 {
            responses.into_iter().cycle().take(channels).map(Some).collect()
        } else {
            responses.into_iter().map(Some).chain(std::iter::repeat(None)).take(channels).collect()
        };
        Ok(StreamTaps { taps, delay: delay.min(len.saturating_sub(1)), rate })
    }
}

#[cfg(test)]
mod tests;
