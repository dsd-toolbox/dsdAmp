//! ALSA playback. Linux only. Silence for a short period is `0x69` and stays on the device.
//!
//! Opening and writing the PCM goes through `dsdamp-sink`. This file maps the endpoint's
//! packing onto that opener and pads a short period with `0x69`.

use alsa::pcm::{Access, Format, HwParams};
use dsdamp_net::{AudioOut, Caps, Error, OpenOut, Packing, RATES, Result, StreamFormat};
use dsdamp_sink::alsa::{StreamHw, Writer, open_device};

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
    writer: Writer,
    buf: Vec<u8>,
}

impl AlsaOut {
    fn open(device: &str, format: &StreamFormat, period: usize) -> Result<Self> {
        let stride = format.stride();
        let writer = Writer::open(
            device,
            StreamHw {
                format: alsa_format(format.packing()),
                channels: u32::from(format.channels()),
                rate: format.alsa_rate(),
                period_bytes: period,
                stride,
            },
        )
        .map_err(sink_err)?;
        Ok(Self { writer, buf: vec![0x69; period] })
    }
}

impl AudioOut for AlsaOut {
    fn emit(&mut self, audio: &[u8], pad_to: usize) -> Result<bool> {
        if pad_to != self.buf.len() || audio.len() > self.buf.len() {
            return Err(Error::Device("ALSA period does not match the stream".to_owned()));
        }
        self.buf[..audio.len()].copy_from_slice(audio);
        self.buf[audio.len()..].fill(0x69);
        self.writer.write(&self.buf).map_err(sink_err)
    }

    fn abort(&mut self) -> Result<()> {
        self.writer.abort().map_err(sink_err)
    }

    fn finish(&mut self) -> Result<()> {
        self.writer.finish().map_err(sink_err)
    }
}

fn probe(device: &str) -> Result<Caps> {
    let pcm = open_device(device).map_err(sink_err)?;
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

fn sink_err(err: dsdamp_sink::Error) -> Error {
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
