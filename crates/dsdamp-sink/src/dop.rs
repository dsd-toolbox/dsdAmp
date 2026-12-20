//! DoP framing: 16 DSD bits carried in a 24-bit sample, stored in a 32-bit word.
//!
//! This is the byte layout a capture records. It is not a recording from a DAC. A real DAC
//! ([issue #7](https://github.com/dsd-toolbox/dsdamp/issues/7)) is what confirms that a device
//! accepts the framing, the bit order and the channel map.
//!
//! One frame, per channel, little-endian:
//!
//! ```text
//! byte 0  padding (the low 8 bits of the 32-bit word)
//! byte 1  older DSD byte
//! byte 2  newer DSD byte
//! byte 3  marker, 0x05 then 0xFA, and the same marker on every channel
//! ```
//!
//! The 24-bit sample sits in the high 24 bits. Inside each DSD byte, bit 7 is the oldest bit.
//! Channels are interleaved. The marker phase is the caller's, so a later period can continue it.

use crate::error::{Error, Result};

/// DoP markers, alternating every frame. Index 0 is the first frame of a stream.
pub const MARKERS: [u8; 2] = [0x05, 0xFA];

/// Bytes of one channel in one DoP frame (a 24-bit sample in a 32-bit word).
pub const BYTES_PER_CHANNEL: usize = 4;

/// Packs DSD channel bytes into an interleaved DoP capture.
///
/// Each channel is a whole number of 16-bit groups (2 bytes). Every channel has the same
/// length. `phase` is the index of the first frame's marker in [`MARKERS`].
pub fn capture(channels: &[&[u8]], phase: usize) -> Result<Vec<u8>> {
    if channels.is_empty() {
        return Err(Error::Unsupported("DoP needs at least one channel".into()));
    }
    let groups = dsd_groups(channels)?;
    let mut out = vec![0u8; groups * channels.len() * BYTES_PER_CHANNEL];
    for (frame, dest) in out.chunks_exact_mut(channels.len() * BYTES_PER_CHANNEL).enumerate() {
        let marker = MARKERS[(phase + frame) % MARKERS.len()];
        for (channel, slot) in channels.iter().zip(dest.chunks_exact_mut(BYTES_PER_CHANNEL)) {
            let pair = &channel[frame * 2..frame * 2 + 2];
            slot.copy_from_slice(&[0x00, pair[0], pair[1], marker]);
        }
    }
    Ok(out)
}

fn dsd_groups(channels: &[&[u8]]) -> Result<usize> {
    let len = channels[0].len();
    if len == 0 || len % 2 != 0 {
        return Err(Error::Unsupported("each DoP channel needs a positive even number of DSD bytes".into()));
    }
    if channels.iter().any(|c| c.len() != len) {
        return Err(Error::Unsupported("DoP channels must be the same length".into()));
    }
    Ok(len / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_stereo_capture() {
        // Two frames. Marker 0x05, then 0xFA, on both channels. The older DSD byte is the low
        // byte of the 16-bit field.
        let left = [0x69, 0x96, 0xAA, 0x55];
        let right = [0xA5, 0x5A, 0x0F, 0xF0];
        let got = capture(&[&left, &right], 0).expect("even stereo groups");
        let expect =
            [0x00, 0x69, 0x96, 0x05, 0x00, 0xA5, 0x5A, 0x05, 0x00, 0xAA, 0x55, 0xFA, 0x00, 0x0F, 0xF0, 0xFA];
        assert_eq!(got, expect);
    }

    #[test]
    fn phase_continues_on_the_next_period() {
        let bytes = [0x11, 0x22];
        let got = capture(&[&bytes], 1).expect("one group");
        assert_eq!(got, [0x00, 0x11, 0x22, 0xFA]);
    }

    #[test]
    fn odd_length_is_refused() {
        let bytes = [0x11];
        assert!(capture(&[&bytes], 0).is_err());
    }
}
