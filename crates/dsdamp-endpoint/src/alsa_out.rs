//! ALSA playback. Linux only. Silence for a short period is `0x69` and stays on the device.

use std::io::ErrorKind;

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};
use dsdamp_net::{AudioOut, Caps, Error, OpenOut, Packing, RATES, Result, StreamFormat};

/// Opens `device` once the player hello is accepted.
#[derive(Debug)]
pub struct AlsaOpen {
    /// ALSA PCM name, for example `hw:0,0`.
    pub device: String,
}

impl OpenOut for AlsaOpen {
    fn caps(&mut self) -> Result<Caps> {
        probe(&self.device)
    }

    fn device_clock(&self) -> bool {
        true
    }

    fn open(&mut self, format: &StreamFormat, period: usize) -> Result<Box<dyn AudioOut>> {
        Ok(Box::new(AlsaOut::open(&self.device, format, period)?))
    }
}

struct AlsaOut {
    pcm: PCM,
    stride: usize,
    buf: Vec<u8>,
}

impl AlsaOut {
    fn open(device: &str, format: &StreamFormat, period: usize) -> Result<Self> {
        let pcm = open_pcm(device)?;
        let params = HwParams::any(&pcm).map_err(dev)?;
        params.set_rate_resample(false).map_err(dev)?;
        params.set_access(Access::RWInterleaved).map_err(dev)?;
        params.set_format(alsa_format(format.packing())).map_err(dev)?;
        params.set_channels(u32::from(format.channels())).map_err(dev)?;
        let rate = format.alsa_rate();
        params.set_rate(rate, ValueOr::Nearest).map_err(dev)?;
        if params.get_rate().map_err(dev)? != rate {
            return Err(Error::Device(format!("ALSA cannot use rate {rate}")));
        }
        let stride = format.stride();
        if stride == 0 || period % stride != 0 {
            return Err(Error::Device("period is not a whole number of frames".to_owned()));
        }
        let frames = alsa::pcm::Frames::try_from(period / stride)
            .map_err(|_| Error::Device("period does not fit an ALSA frame count".to_owned()))?;
        params.set_period_size_near(frames, ValueOr::Nearest).map_err(dev)?;
        params.set_buffer_size_near(frames.saturating_mul(4)).map_err(dev)?;
        pcm.hw_params(&params).map_err(dev)?;
        drop(params);
        pcm.prepare().map_err(dev)?;
        Ok(Self { pcm, stride, buf: vec![0x69; period] })
    }
}

impl AudioOut for AlsaOut {
    fn emit(&mut self, audio: &[u8], pad_to: usize) -> Result<bool> {
        if pad_to != self.buf.len() || audio.len() > self.buf.len() {
            return Err(Error::Device("ALSA period does not match the stream".to_owned()));
        }
        self.buf[..audio.len()].copy_from_slice(audio);
        self.buf[audio.len()..].fill(0x69);
        write_period(&self.pcm, &self.buf, self.stride)
    }

    fn abort(&mut self) -> Result<()> {
        let _ = self.pcm.drop();
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if self.pcm.drain().is_err() {
            let _ = self.pcm.drop();
        }
        Ok(())
    }
}

fn probe(device: &str) -> Result<Caps> {
    let pcm = open_pcm(device)?;
    let params = HwParams::any(&pcm).map_err(dev)?;
    let _ = params.set_access(Access::RWInterleaved);
    let mut packing_mask = 0u8;
    let mut chosen = None;
    for packing in Packing::ALL {
        let format = alsa_format(packing);
        if params.test_format(format).is_ok() {
            packing_mask |= packing.bit();
            if chosen.is_none() {
                chosen = Some(format);
            }
        }
    }
    if let Some(format) = chosen {
        let _ = params.set_format(format);
    }
    let mut rate_mask = 0u16;
    for (index, rate) in RATES.iter().enumerate() {
        let candidates = [rate / 8, rate / 16, rate / 32];
        if candidates.iter().any(|candidate| params.test_rate(*candidate).is_ok()) {
            rate_mask |= 1u16 << index;
        }
    }
    if packing_mask == 0 || rate_mask == 0 {
        return Ok(Caps::ALL);
    }
    let channels_max =
        params.get_channels_max().ok().and_then(|n| u8::try_from(n).ok()).unwrap_or(8).clamp(1, 8);
    Ok(Caps { packing_mask, rate_mask, channels_max })
}

fn open_pcm(device: &str) -> Result<PCM> {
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

fn alsa_format(packing: Packing) -> Format {
    match packing {
        Packing::U8 => Format::DSDU8,
        Packing::U16Le => Format::DSDU16LE,
        Packing::U16Be => Format::DSDU16BE,
        Packing::U32Le => Format::DSDU32LE,
        Packing::U32Be => Format::DSDU32BE,
    }
}

fn dev(err: alsa::Error) -> Error {
    Error::Device(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_device_is_an_error() {
        let mut open = AlsaOpen { device: "dsdamp-no-such".to_owned() };
        assert!(open.caps().is_err());
        let mut empty = AlsaOpen { device: String::new() };
        assert!(empty.caps().is_err());
        let mut nul = AlsaOpen { device: "a\0b".to_owned() };
        assert!(nul.caps().is_err());
    }
}
