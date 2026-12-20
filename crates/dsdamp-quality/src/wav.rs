//! 32-bit float WAV, the format dsd-measure's reader accepts from a class A device.

use crate::Error;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

/// Writes interleaved `samples` as a 32-bit float WAV at `rate`.
pub fn write(path: &Path, samples: &[f32], channels: usize, rate: u32) -> Result<(), Error> {
    if channels == 0 || samples.len() % channels != 0 {
        return Err(Error::Message("WAV: channel count does not match the sample buffer".to_owned()));
    }
    let frames = u32::try_from(samples.len() / channels)
        .map_err(|_| Error::Message("WAV: too many frames".to_owned()))?;
    let channels_u16 =
        u16::try_from(channels).map_err(|_| Error::Message("WAV: too many channels".to_owned()))?;
    let block =
        channels_u16.checked_mul(4).ok_or_else(|| Error::Message("WAV: too many channels".to_owned()))?;
    let data_len = samples.len() * 4;
    let data_len_u32 =
        u32::try_from(data_len).map_err(|_| Error::Message("WAV: too much audio".to_owned()))?;
    // fmt (18) + fact (4) + their headers, then the data header. See `read` for the layout.
    let fmt_body: u16 = 18;
    let mut header = Vec::with_capacity(68);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&0u32.to_le_bytes()); // filled in once the length is known
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&u32::from(fmt_body).to_le_bytes());
    header.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    header.extend_from_slice(&channels_u16.to_le_bytes());
    header.extend_from_slice(&rate.to_le_bytes());
    header.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    header.extend_from_slice(&block.to_le_bytes());
    header.extend_from_slice(&32u16.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes()); // cbSize
    header.extend_from_slice(b"fact");
    header.extend_from_slice(&4u32.to_le_bytes());
    header.extend_from_slice(&frames.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_len_u32.to_le_bytes());
    let riff_size = u32::try_from(header.len() - 8 + data_len)
        .map_err(|_| Error::Message("WAV: file too large".to_owned()))?;
    header[4..8].copy_from_slice(&riff_size.to_le_bytes());

    let mut file = File::create(path)?;
    file.write_all(&header)?;
    for s in samples {
        file.write_all(&s.to_le_bytes())?;
    }
    Ok(())
}

/// Reads a 32-bit float WAV written by [`write`].
pub fn read(path: &Path) -> Result<(Vec<f32>, usize, u32), Error> {
    let mut buf = Vec::new();
    File::open(path)?.read_to_end(&mut buf)?;
    if buf.len() < 12 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return Err(Error::Message(format!("{}: not a WAV file", path.display())));
    }
    let mut pos = 12usize;
    let mut format: Option<(u16, u16, u32, u16)> = None;
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= buf.len() {
        let id = &buf[pos..pos + 4];
        let size = u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap_or([0; 4])) as usize;
        let start = pos + 8;
        let end =
            start.checked_add(size).ok_or_else(|| Error::Message("WAV: chunk size overflow".to_owned()))?;
        if end > buf.len() {
            return Err(Error::Message(format!("{}: truncated WAV chunk", path.display())));
        }
        if id == b"fmt " && size >= 16 {
            let tag = u16::from_le_bytes(buf[start..start + 2].try_into().unwrap_or([0; 2]));
            let ch = u16::from_le_bytes(buf[start + 2..start + 4].try_into().unwrap_or([0; 2]));
            let rate = u32::from_le_bytes(buf[start + 4..start + 8].try_into().unwrap_or([0; 4]));
            let bits = u16::from_le_bytes(buf[start + 14..start + 16].try_into().unwrap_or([0; 2]));
            format = Some((tag, ch, rate, bits));
        } else if id == b"data" {
            data = Some(&buf[start..end]);
        }
        pos = end + (size & 1);
    }
    let (tag, channels, rate, bits) =
        format.ok_or_else(|| Error::Message(format!("{}: missing fmt chunk", path.display())))?;
    let data = data.ok_or_else(|| Error::Message(format!("{}: missing data chunk", path.display())))?;
    if tag != 3 || bits != 32 || channels == 0 {
        return Err(Error::Message(format!("{}: expected 32-bit float WAV", path.display())));
    }
    if data.len() % 4 != 0 {
        return Err(Error::Message(format!("{}: truncated sample data", path.display())));
    }
    let mut samples = Vec::with_capacity(data.len() / 4);
    for chunk in data.chunks_exact(4) {
        samples.push(f32::from_le_bytes(chunk.try_into().unwrap_or([0; 4])));
    }
    if samples.len() % usize::from(channels) != 0 {
        return Err(Error::Message(format!(
            "{}: sample count is not a whole number of frames",
            path.display()
        )));
    }
    Ok((samples, usize::from(channels), rate))
}
