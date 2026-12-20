//! DSD64 as DoP (DSD over PCM) in 24-bit FLAC at 176.4 kHz.
//!
//! Sixteen DSD bits go into each 24-bit sample under an alternating 0x05 / 0xFA marker, so a
//! renderer that is DoP-aware hands the original bits to its DAC. FLAC is lossless, so the
//! markers and bits arrive unchanged. A renderer that is not DoP-aware plays noise, and any
//! digital volume below 100 % does the same, so this is used only on request.

use crate::encode::Encoded;
use crate::error::{Error, Result};
use crate::flac::FlacWriter;
use dsd2pcm::Input;
use dsd2pcm::open_input;
use dsdamp_sink::dsd::{BitOrder, DopPhase, DsdFormat, pack};
use std::io::{Seek, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The DSD rate that fits a 176.4 kHz DoP stream (DSD64).
pub const DSD64: u32 = 2_822_400;
/// Bytes per channel read at a time.
const CHUNK: usize = 16 * 1024;
/// Idle pattern that pads an odd last byte.
const IDLE: u8 = 0x69;

/// Whether `path` is DSD64 with one or two channels, which DoP can carry in FLAC.
pub fn eligible(path: &Path) -> bool {
    match open_input(path) {
        Ok(Input::Dsd(r)) => {
            let i = r.info();
            i.sample_rate == DSD64 && (1..=2).contains(&i.channels)
        }
        _ => false,
    }
}

/// Writes the DSD64 file at `path` to `out` as DoP in 24-bit FLAC.
pub fn encode_dop<W: Write + Seek>(path: &Path, out: W, cancel: &AtomicBool) -> Result<(Encoded, W)> {
    let mut reader = match open_input(path).map_err(|e| Error::Encode(e.to_string()))? {
        Input::Dsd(r) => r,
        Input::Pcm(_) => return Err(Error::Encode("DoP needs a DSD file".to_owned())),
    };
    let info = reader.info();
    if info.sample_rate != DSD64 || !(1..=2).contains(&info.channels) {
        return Err(Error::Encode("DoP in FLAC carries stereo or mono DSD64 only".to_owned()));
    }
    let channels = usize::from(info.channels);
    let bytes = info.samples.div_ceil(8);
    let frames = bytes.div_ceil(2);
    let mut flac = FlacWriter::new(out, info.channels, DSD64 / 16, Some(frames))?;
    let mut phase = DopPhase::start();
    let mut pending = vec![Vec::new(); channels];
    let mut fresh = vec![Vec::new(); channels];
    let mut packed = Vec::new();
    let mut samples: Vec<i32> = Vec::new();
    let mut written = 0u64;
    let mut eof = false;
    while !eof {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        for c in &mut fresh {
            c.clear();
        }
        let got = reader.read_bytes(CHUNK, &mut fresh).map_err(|e| Error::Encode(e.to_string()))?;
        eof = got == 0;
        for (p, f) in pending.iter_mut().zip(&fresh) {
            p.extend_from_slice(f);
        }
        let mut take = pending[0].len() & !1;
        if eof && pending[0].len() % 2 == 1 {
            for p in &mut pending {
                p.push(IDLE);
            }
            take = pending[0].len();
        }
        if take == 0 {
            continue;
        }
        let planar: Vec<&[u8]> = pending.iter().map(|p| &p[..take]).collect();
        packed.clear();
        pack(DsdFormat::Dop, BitOrder::MsbFirst, &planar, &mut phase, &mut packed)
            .map_err(|e| Error::Encode(e.to_string()))?;
        samples.clear();
        // Little-endian words [0, later, earlier, marker]: the sample is the high 24 bits.
        samples.extend(packed.chunks_exact(4).map(|w| i32::from_le_bytes([w[0], w[1], w[2], w[3]]) >> 8));
        written += (take / 2) as u64;
        flac.write(&samples)?;
        for p in &mut pending {
            p.drain(..take);
        }
    }
    if written != frames {
        return Err(Error::Encode(format!("DoP wrote {written} frames, expected {frames}")));
    }
    let out = flac.finish()?;
    Ok((Encoded { rate: DSD64 / 16, channels: info.channels, frames }, out))
}
