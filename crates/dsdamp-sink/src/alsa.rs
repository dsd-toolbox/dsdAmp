//! One ALSA playback opener. Linux only.
//!
//! The network endpoint writes packed DSD through [`Writer`]. The player does not open a
//! device here yet: format negotiation for native DSD and DoP, and the D-Bus call that asks
//! PipeWire to release `hw:`, are still open. Software rate conversion is off. The caller
//! chooses the sample format, so this is not a PCM-only path.

use std::io::ErrorKind;

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};

use crate::error::{Error, Result};

/// The hardware parameters of one playback stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamHw {
    /// ALSA sample format. The caller picks DSD or PCM.
    pub format: Format,
    /// Interleaved channels.
    pub channels: u32,
    /// Frames per second. The device must take this rate exactly.
    pub rate: u32,
    /// Bytes in one period, a whole number of frames.
    pub period_bytes: usize,
    /// Bytes in one interleaved frame.
    pub stride: usize,
}

/// An open playback PCM. Dropping it does not drain.
#[derive(Debug)]
pub struct Writer {
    pcm: PCM,
    stride: usize,
}

impl Writer {
    /// Opens `device` and commits `hw`. An empty name, or a name containing a NUL, is refused
    /// before ALSA sees it: `PCM::new` builds a `CString` and panics on a NUL.
    pub fn open(device: &str, hw: StreamHw) -> Result<Writer> {
        let pcm = open_device(device)?;
        let params = HwParams::any(&pcm).map_err(dev)?;
        params.set_rate_resample(false).map_err(dev)?;
        params.set_access(Access::RWInterleaved).map_err(dev)?;
        params.set_format(hw.format).map_err(dev)?;
        params.set_channels(hw.channels).map_err(dev)?;
        params.set_rate(hw.rate, ValueOr::Nearest).map_err(dev)?;
        if params.get_rate().map_err(dev)? != hw.rate {
            return Err(Error::Device(format!("ALSA cannot use rate {}", hw.rate)));
        }
        if hw.stride == 0 || hw.period_bytes % hw.stride != 0 {
            return Err(Error::Device("period is not a whole number of frames".to_owned()));
        }
        let frames = alsa::pcm::Frames::try_from(hw.period_bytes / hw.stride)
            .map_err(|_| Error::Device("period does not fit an ALSA frame count".to_owned()))?;
        params.set_period_size_near(frames, ValueOr::Nearest).map_err(dev)?;
        params.set_buffer_size_near(frames.saturating_mul(4)).map_err(dev)?;
        pcm.hw_params(&params).map_err(dev)?;
        drop(params);
        pcm.prepare().map_err(dev)?;
        Ok(Writer { pcm, stride: hw.stride })
    }

    /// Writes `bytes`. One underrun is prepared and retried. The `bool` is that retry.
    pub fn write(&mut self, bytes: &[u8]) -> Result<bool> {
        write_period(&self.pcm, bytes, self.stride)
    }

    /// Drops the buffered tail.
    pub fn abort(&mut self) -> Result<()> {
        let _ = self.pcm.drop();
        Ok(())
    }

    /// Drains, and drops if the drain fails.
    pub fn finish(&mut self) -> Result<()> {
        if self.pcm.drain().is_err() {
            let _ = self.pcm.drop();
        }
        Ok(())
    }
}

/// Opens a playback device without setting a format. Used to probe what the device accepts.
pub fn open_device(device: &str) -> Result<PCM> {
    if device.is_empty() || device.as_bytes().contains(&0) {
        return Err(Error::Device("invalid ALSA device name".to_owned()));
    }
    PCM::new(device, Direction::Playback, false).map_err(dev)
}

fn write_period(pcm: &PCM, buf: &[u8], stride: usize) -> Result<bool> {
    let mut off = 0;
    let mut fault = false;
    let mut recovered = false;
    while off < buf.len() {
        let wrote = {
            let io = pcm.io_bytes();
            io.writei(&buf[off..])
        };
        match wrote {
            Ok(0) => return Err(Error::Device("ALSA write returned no frames".to_owned())),
            Ok(frames) => {
                let bytes = frames
                    .checked_mul(stride)
                    .ok_or_else(|| Error::Device("ALSA frame count overflowed".to_owned()))?;
                if bytes == 0 || bytes > buf.len() - off {
                    return Err(Error::Device("ALSA wrote an unexpected frame count".to_owned()));
                }
                off += bytes;
            }
            Err(err) if is_xrun(&err) && !recovered => {
                pcm.prepare().map_err(dev)?;
                recovered = true;
                fault = true;
                off = 0;
            }
            Err(err) => return Err(dev(err)),
        }
    }
    Ok(fault)
}

fn is_xrun(err: &alsa::Error) -> bool {
    std::io::Error::from_raw_os_error(err.errno()).kind() == ErrorKind::BrokenPipe
}

fn dev(err: alsa::Error) -> Error {
    Error::Device(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_or_nul_name_is_refused() {
        assert!(open_device("").is_err());
        assert!(open_device("a\0b").is_err());
    }

    #[test]
    // Miri cannot call the ALSA C library (snd_pcm_open); the native test jobs run this.
    #[cfg_attr(miri, ignore)]
    fn the_null_plugin_takes_one_dsd_period() {
        let hw =
            StreamHw { format: Format::DSDU32BE, channels: 2, rate: 352_800, period_bytes: 4096, stride: 8 };
        let mut writer = Writer::open("null", hw).expect("ALSA null plugin");
        let period = vec![0x69u8; hw.period_bytes];
        writer.write(&period).expect("write");
        writer.finish().expect("drain");
    }
}
