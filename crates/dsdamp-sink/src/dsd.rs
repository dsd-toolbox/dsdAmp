//! DSD frame packers.
//!
//! ALSA's software API puts the oldest sample in the most significant bit of a byte. A driver
//! bit-reverses only when the hardware wants the other order, so these packers do not.
//! `DSD_U16` and `DSD_U32` put the oldest byte in the most significant byte of the word, then
//! store that word little- or big-endian. DSF bytes are the other bit order (oldest sample in
//! bit 0) and are reversed onto the wire. Channel data in a DSF file sits in 4,096-byte blocks;
//! [`split_dsf_blocks`] turns those into one slice per channel before packing.
//!
//! DoP is that same 24-bit word in the high 24 bits of a little-endian `u32` (an `S32_LE`
//! sample): the marker (`0x05`, then `0xFA`, alternating per frame) is the top byte, the earlier
//! DSD byte is next, then the later byte, and the low byte is `0x00`. Every channel of one frame
//! carries the same marker. The low-24 container and a packed 3-byte word are not this packer.
//!
//! ASIO `Int8` MSB1 matches `DSD_U8`. LSB1 is that byte reversed, so bit 0 is the oldest sample.
//!
//! The bytes do not depend on the DSD rate. DSD64 and DSD2048 are the same packer.

use crate::error::{Error, Result};

/// Channels one packer call accepts.
pub const MAX_CHANNELS: usize = 8;

/// DSF stores this many bytes of one channel before the next channel.
pub const DSF_BLOCK: usize = 4096;

/// Which bit of a source byte is the oldest sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitOrder {
    /// Bit 7 is the oldest sample. DFF bytes, and the wire byte of `DSD_U8`.
    MsbFirst,
    /// Bit 0 is the oldest sample. DSF bytes.
    LsbFirst,
}

/// Driver frame layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsdFormat {
    /// `DSD_U8`. One byte, oldest sample in bit 7.
    U8,
    /// `DSD_U16_LE`. Oldest byte in the high byte of the word.
    U16Le,
    /// `DSD_U16_BE`. Oldest byte first in memory.
    U16Be,
    /// `DSD_U32_LE`. Oldest byte in the high byte of the word.
    U32Le,
    /// `DSD_U32_BE`. Oldest byte first in memory.
    U32Be,
    /// ASIO `Int8` LSB1. Oldest sample in bit 0.
    AsioLsb1,
    /// ASIO `Int8` MSB1. Oldest sample in bit 7.
    AsioMsb1,
    /// DoP, the 24-bit word in the high 24 bits of a little-endian `u32`.
    Dop,
}

impl DsdFormat {
    /// Source bytes consumed per channel for one container.
    pub fn sample_bytes(self) -> usize {
        match self {
            DsdFormat::U8 | DsdFormat::AsioLsb1 | DsdFormat::AsioMsb1 => 1,
            DsdFormat::U16Le | DsdFormat::U16Be | DsdFormat::Dop => 2,
            DsdFormat::U32Le | DsdFormat::U32Be => 4,
        }
    }

    /// Wire bytes of one container.
    pub fn wire_bytes(self) -> usize {
        match self {
            DsdFormat::U8 | DsdFormat::AsioLsb1 | DsdFormat::AsioMsb1 => 1,
            DsdFormat::U16Le | DsdFormat::U16Be => 2,
            DsdFormat::U32Le | DsdFormat::U32Be | DsdFormat::Dop => 4,
        }
    }
}

/// DoP marker phase. The first frame is `0x05`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DopPhase {
    next_is_fa: bool,
}

impl Default for DopPhase {
    fn default() -> Self {
        Self::start()
    }
}

impl DopPhase {
    /// A stream whose next frame is marked `0x05`.
    pub fn start() -> Self {
        Self { next_is_fa: false }
    }

    fn take(&mut self) -> u8 {
        let marker = if self.next_is_fa { 0xFA } else { 0x05 };
        self.next_is_fa = !self.next_is_fa;
        marker
    }

    fn expect(&mut self, marker: u8) -> Result<()> {
        let want = self.take();
        if marker == want {
            Ok(())
        } else {
            Err(Error::Unsupported(format!("DoP marker {marker:#04x}, expected {want:#04x}")))
        }
    }
}

/// Split a DSF channel-block image into one buffer per channel.
pub fn split_dsf_blocks(input: &[u8], channels: usize) -> Result<Vec<Vec<u8>>> {
    check_channels(channels)?;
    if input.len() % channels != 0 {
        return Err(Error::Unsupported("DSF blocks: length is not a whole number of channels".to_owned()));
    }
    let per = input.len() / channels;
    let mut planar = vec![Vec::with_capacity(per); channels];
    let mut at = 0;
    let mut left = per;
    while left > 0 {
        let n = left.min(DSF_BLOCK);
        for channel in &mut planar {
            channel.extend_from_slice(&input[at..at + n]);
            at += n;
        }
        left -= n;
    }
    Ok(planar)
}

/// Pack planar source bytes into `out`, appending.
///
/// Every channel has the same length, a multiple of [`DsdFormat::sample_bytes`]. `phase` advances
/// only for [`DsdFormat::Dop`].
pub fn pack(
    format: DsdFormat,
    order: BitOrder,
    channels: &[&[u8]],
    phase: &mut DopPhase,
    out: &mut Vec<u8>,
) -> Result<()> {
    let count = channels.len();
    check_channels(count)?;
    let group = format.sample_bytes();
    let samples = channels[0].len();
    if samples % group != 0 || channels.iter().any(|channel| channel.len() != samples) {
        return Err(Error::Unsupported(
            "DSD pack: channels differ in length or are short of a whole container".to_owned(),
        ));
    }
    let frames = samples / group;
    out.reserve(frames * count * format.wire_bytes());
    for frame in 0..frames {
        push_frame(format, order, channels, frame, phase, out);
    }
    Ok(())
}

/// Inverse of [`pack`]. `bytes` must be a whole number of interleaved containers.
pub fn unpack(
    format: DsdFormat,
    order: BitOrder,
    channels: usize,
    bytes: &[u8],
    phase: &mut DopPhase,
) -> Result<Vec<Vec<u8>>> {
    check_channels(channels)?;
    let stride = format.wire_bytes() * channels;
    if stride == 0 || bytes.len() % stride != 0 {
        return Err(Error::Unsupported("DSD unpack: length is not a whole number of frames".to_owned()));
    }
    let frames = bytes.len() / stride;
    let mut planar = vec![Vec::with_capacity(frames * format.sample_bytes()); channels];
    for frame in 0..frames {
        let at = frame * stride;
        pull_frame(format, order, &mut planar, &bytes[at..at + stride], phase)?;
    }
    Ok(planar)
}

fn check_channels(channels: usize) -> Result<()> {
    if (1..=MAX_CHANNELS).contains(&channels) {
        Ok(())
    } else {
        Err(Error::Unsupported(format!("DSD pack: channel count {channels} is outside 1..={MAX_CHANNELS}")))
    }
}

fn to_wire(source: u8, order: BitOrder) -> u8 {
    match order {
        BitOrder::MsbFirst => source,
        BitOrder::LsbFirst => source.reverse_bits(),
    }
}

fn from_wire(wire: u8, order: BitOrder) -> u8 {
    to_wire(wire, order)
}

fn push_frame(
    format: DsdFormat,
    order: BitOrder,
    channels: &[&[u8]],
    frame: usize,
    phase: &mut DopPhase,
    out: &mut Vec<u8>,
) {
    let group = format.sample_bytes();
    let base = frame * group;
    match format {
        DsdFormat::U8 | DsdFormat::AsioMsb1 => {
            for channel in channels {
                out.push(to_wire(channel[base], order));
            }
        }
        DsdFormat::AsioLsb1 => {
            for channel in channels {
                out.push(to_wire(channel[base], order).reverse_bits());
            }
        }
        DsdFormat::U16Le | DsdFormat::U16Be => {
            let be = format == DsdFormat::U16Be;
            for channel in channels {
                push_word(order, channel, base, 2, be, out);
            }
        }
        DsdFormat::U32Le | DsdFormat::U32Be => {
            let be = format == DsdFormat::U32Be;
            for channel in channels {
                push_word(order, channel, base, 4, be, out);
            }
        }
        DsdFormat::Dop => {
            let marker = phase.take();
            for channel in channels {
                let older = to_wire(channel[base], order);
                let newer = to_wire(channel[base + 1], order);
                // High 24 bits, little-endian: [0, later, earlier, marker].
                out.extend_from_slice(&[0, newer, older, marker]);
            }
        }
    }
}

/// Oldest source byte first. Big-endian memory keeps that order; little-endian reverses it,
/// because the oldest byte is the most significant byte of the word.
fn push_word(
    order: BitOrder,
    channel: &[u8],
    base: usize,
    width: usize,
    big_endian: bool,
    out: &mut Vec<u8>,
) {
    if big_endian {
        for step in 0..width {
            out.push(to_wire(channel[base + step], order));
        }
    } else {
        for step in (0..width).rev() {
            out.push(to_wire(channel[base + step], order));
        }
    }
}

fn pull_frame(
    format: DsdFormat,
    order: BitOrder,
    planar: &mut [Vec<u8>],
    frame: &[u8],
    phase: &mut DopPhase,
) -> Result<()> {
    let wire = format.wire_bytes();
    match format {
        DsdFormat::U8 | DsdFormat::AsioMsb1 => {
            for (channel, byte) in planar.iter_mut().zip(frame) {
                channel.push(from_wire(*byte, order));
            }
        }
        DsdFormat::AsioLsb1 => {
            for (channel, byte) in planar.iter_mut().zip(frame) {
                channel.push(from_wire(byte.reverse_bits(), order));
            }
        }
        DsdFormat::U16Le | DsdFormat::U16Be | DsdFormat::U32Le | DsdFormat::U32Be => {
            let big_endian = matches!(format, DsdFormat::U16Be | DsdFormat::U32Be);
            for (index, channel) in planar.iter_mut().enumerate() {
                pull_word(order, channel, &frame[index * wire..(index + 1) * wire], big_endian);
            }
        }
        DsdFormat::Dop => {
            let marker = frame[3];
            for word in frame.chunks_exact(wire) {
                if word[3] != marker || word[0] != 0 {
                    return Err(Error::Unsupported(
                        "DoP frame mixes markers or sets the pad byte".to_owned(),
                    ));
                }
            }
            phase.expect(marker)?;
            for (channel, word) in planar.iter_mut().zip(frame.chunks_exact(wire)) {
                // Memory is [0, newer, older, marker]. Oldest sample byte is `older`.
                channel.push(from_wire(word[2], order));
                channel.push(from_wire(word[1], order));
            }
        }
    }
    Ok(())
}

fn pull_word(order: BitOrder, channel: &mut Vec<u8>, word: &[u8], big_endian: bool) {
    if big_endian {
        for byte in word {
            channel.push(from_wire(*byte, order));
        }
    } else {
        for byte in word.iter().rev() {
            channel.push(from_wire(*byte, order));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_one(format: DsdFormat, order: BitOrder, channels: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        pack(format, order, channels, &mut DopPhase::start(), &mut out).unwrap();
        out
    }

    #[test]
    fn wire_bytes_match_the_documented_examples() {
        let msb: &[&[u8]] = &[&[0x80, 0x01]];
        assert_eq!(pack_one(DsdFormat::U8, BitOrder::MsbFirst, msb), [0x80, 0x01]);
        assert_eq!(pack_one(DsdFormat::U16Le, BitOrder::MsbFirst, msb), [0x01, 0x80]);
        assert_eq!(pack_one(DsdFormat::U16Be, BitOrder::MsbFirst, msb), [0x80, 0x01]);
        assert_eq!(pack_one(DsdFormat::AsioMsb1, BitOrder::MsbFirst, msb), [0x80, 0x01]);
        assert_eq!(pack_one(DsdFormat::AsioLsb1, BitOrder::MsbFirst, &[&[0x80]]), [0x01]);
        assert_eq!(pack_one(DsdFormat::U8, BitOrder::LsbFirst, &[&[0x01]]), [0x80]);

        let four: &[&[u8]] = &[&[0x11, 0x22, 0x33, 0x44]];
        assert_eq!(pack_one(DsdFormat::U32Le, BitOrder::MsbFirst, four), [0x44, 0x33, 0x22, 0x11]);
        assert_eq!(pack_one(DsdFormat::U32Be, BitOrder::MsbFirst, four), [0x11, 0x22, 0x33, 0x44]);

        let stereo: &[&[u8]] = &[&[0x80], &[0x01]];
        assert_eq!(pack_one(DsdFormat::U8, BitOrder::MsbFirst, stereo), [0x80, 0x01]);
    }

    #[test]
    fn dop_markers_alternate_across_a_split() {
        let samples = [0x11u8, 0x22, 0x40, 0x02];
        let whole = pack_one(DsdFormat::Dop, BitOrder::MsbFirst, &[&samples]);
        assert_eq!(whole, [0x00, 0x22, 0x11, 0x05, 0x00, 0x02, 0x40, 0xFA]);

        let mut phase = DopPhase::start();
        let mut split = Vec::new();
        pack(DsdFormat::Dop, BitOrder::MsbFirst, &[&samples[..2]], &mut phase, &mut split).unwrap();
        pack(DsdFormat::Dop, BitOrder::MsbFirst, &[&samples[2..]], &mut phase, &mut split).unwrap();
        assert_eq!(split, whole);

        let back = unpack(DsdFormat::Dop, BitOrder::MsbFirst, 1, &whole, &mut DopPhase::start()).unwrap();
        assert_eq!(back, [samples.to_vec()]);
    }

    #[test]
    fn pack_then_unpack_returns_the_source() {
        let patterns = [vec![0x80, 0x01, 0x11, 0x22], vec![0xFF, 0x00, 0xA5, 0x5A]];
        let formats = [
            DsdFormat::U8,
            DsdFormat::U16Le,
            DsdFormat::U16Be,
            DsdFormat::U32Le,
            DsdFormat::U32Be,
            DsdFormat::AsioLsb1,
            DsdFormat::AsioMsb1,
            DsdFormat::Dop,
        ];
        for order in [BitOrder::MsbFirst, BitOrder::LsbFirst] {
            for format in formats {
                let mut out = Vec::new();
                let refs: Vec<&[u8]> = patterns.iter().map(Vec::as_slice).collect();
                pack(format, order, &refs, &mut DopPhase::start(), &mut out).unwrap();
                let back = unpack(format, order, 2, &out, &mut DopPhase::start()).unwrap();
                assert_eq!(back, patterns, "{format:?} {order:?}");
            }
        }
    }

    #[test]
    fn dsf_blocks_split_on_4096_and_a_short_tail() {
        let mut image = Vec::new();
        let mut left = Vec::new();
        let mut right = Vec::new();
        for i in 0..(DSF_BLOCK + 3) {
            left.push((i % 251) as u8);
            right.push((i.wrapping_mul(3) % 251) as u8);
        }
        image.extend_from_slice(&left[..DSF_BLOCK]);
        image.extend_from_slice(&right[..DSF_BLOCK]);
        image.extend_from_slice(&left[DSF_BLOCK..]);
        image.extend_from_slice(&right[DSF_BLOCK..]);
        let planar = split_dsf_blocks(&image, 2).unwrap();
        assert_eq!(planar, vec![left, right]);
    }

    #[test]
    fn capture_records_the_packed_bytes_and_the_null_counts_them() {
        let packed = pack_one(DsdFormat::U8, BitOrder::MsbFirst, &[&[0x80, 0x01], &[0x02, 0x03]]);
        let mut capture = crate::Capture::default();
        capture.write(&packed);
        assert_eq!(capture.as_bytes(), packed);
        let mut null = crate::NullBytes::default();
        null.write(&packed);
        assert_eq!(null.written(), packed.len() as u64);
    }

    #[test]
    fn a_4096_byte_block_has_a_stable_hash() {
        let mut left = Vec::with_capacity(DSF_BLOCK);
        let mut right = Vec::with_capacity(DSF_BLOCK);
        for i in 0..DSF_BLOCK {
            left.push((i * 3 + 1) as u8);
            right.push((i * 5 + 9) as u8);
        }
        let refs: [&[u8]; 2] = [&left, &right];
        // Pinned so a bit-order or container change fails here. Regenerated only with the layout.
        assert_eq!(fnv(&pack_one(DsdFormat::U8, BitOrder::LsbFirst, &refs)), 0x8744_154c_04e7_a865);
        assert_eq!(fnv(&pack_one(DsdFormat::U8, BitOrder::MsbFirst, &refs)), 0x2d95_2374_63f9_d325);
        assert_eq!(fnv(&pack_one(DsdFormat::U16Le, BitOrder::MsbFirst, &refs)), 0xf3db_4022_b195_a325);
        assert_eq!(fnv(&pack_one(DsdFormat::U16Be, BitOrder::MsbFirst, &refs)), 0xa063_fc42_79ba_6325);
        assert_eq!(fnv(&pack_one(DsdFormat::U32Le, BitOrder::MsbFirst, &refs)), 0xe485_482d_6b97_4325);
        assert_eq!(fnv(&pack_one(DsdFormat::U32Be, BitOrder::MsbFirst, &refs)), 0x5a34_5301_3ad4_0325);
        assert_eq!(fnv(&pack_one(DsdFormat::Dop, BitOrder::MsbFirst, &refs)), 0xfbd0_05d8_392f_6325);
        // ASIO MSB1 is DSD_U8. LSB1 is that wire byte reversed, which is DSD_U8 of an LSB-first source.
        assert_eq!(
            pack_one(DsdFormat::AsioMsb1, BitOrder::MsbFirst, &refs),
            pack_one(DsdFormat::U8, BitOrder::MsbFirst, &refs),
        );
        assert_eq!(
            pack_one(DsdFormat::AsioLsb1, BitOrder::MsbFirst, &refs),
            pack_one(DsdFormat::U8, BitOrder::LsbFirst, &refs),
        );
    }

    fn fnv(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash
    }

    #[test]
    fn rejects_a_short_channel_and_a_bad_count() {
        assert!(
            pack(DsdFormat::U16Le, BitOrder::MsbFirst, &[&[0x01]], &mut DopPhase::start(), &mut Vec::new())
                .is_err()
        );
        assert!(
            pack(DsdFormat::U8, BitOrder::MsbFirst, &[], &mut DopPhase::start(), &mut Vec::new()).is_err()
        );
        assert!(split_dsf_blocks(&[0, 1, 2], 2).is_err());
    }
}
