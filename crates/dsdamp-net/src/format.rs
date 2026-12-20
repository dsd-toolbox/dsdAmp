//! Stream layouts the endpoint protocol carries.
//!
//! Rates and packing names are the ones in `docs/net-protocol.md`.

use crate::error::{Error, Result};

/// Largest message payload, including a `Data` sequence word.
pub const MAX_PAYLOAD: usize = 65_536;

/// Bytes of the `Data` sequence field in front of the audio.
pub const DATA_HEADER: usize = 8;

/// Ring cap, in bytes.
pub const RING_CAP: usize = 8 * 1024 * 1024;

/// DSD bit rates, in mask-bit order (44.1 kHz family, then 48 kHz family).
pub const RATES: [u32; 10] = [
    2_822_400, 5_644_800, 11_289_600, 22_579_200, 45_158_400, 3_072_000, 6_144_000, 12_288_000, 24_576_000,
    49_152_000,
];

/// How one channel's samples sit in a container. The numeric value is the wire byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Packing {
    /// Eight samples in one byte.
    U8 = 1,
    /// Sixteen samples, little-endian.
    U16Le = 2,
    /// Sixteen samples, big-endian.
    U16Be = 3,
    /// Thirty-two samples, little-endian.
    U32Le = 4,
    /// Thirty-two samples, big-endian.
    U32Be = 5,
}

impl Packing {
    /// Every packing, in wire order.
    pub const ALL: [Packing; 5] =
        [Packing::U8, Packing::U16Le, Packing::U16Be, Packing::U32Le, Packing::U32Be];

    /// Wire byte, or `None` when `value` is not a packing.
    pub fn from_u8(value: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|p| *p as u8 == value)
    }

    /// Name used by the program and the protocol document.
    pub fn name(self) -> &'static str {
        match self {
            Packing::U8 => "DSD_U8",
            Packing::U16Le => "DSD_U16_LE",
            Packing::U16Be => "DSD_U16_BE",
            Packing::U32Le => "DSD_U32_LE",
            Packing::U32Be => "DSD_U32_BE",
        }
    }

    /// Parse a [`Packing::name`].
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }

    /// Container size, in bytes.
    pub fn container(self) -> usize {
        match self {
            Packing::U8 => 1,
            Packing::U16Le | Packing::U16Be => 2,
            Packing::U32Le | Packing::U32Be => 4,
        }
    }

    /// Samples in one container.
    pub fn samples(self) -> u32 {
        (self.container() * 8) as u32
    }

    /// Bit in the packing mask.
    pub fn bit(self) -> u8 {
        1 << (self as u8 - 1)
    }
}

/// What an output can accept. Masks use the bits documented in `docs/net-protocol.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Packing bits.
    pub packing_mask: u8,
    /// Rate bits.
    pub rate_mask: u16,
    /// Maximum channel count, 1 to 8.
    pub channels_max: u8,
}

impl Caps {
    /// Every rate, every packing, eight channels. A capture endpoint reports this.
    pub const ALL: Caps = Caps { packing_mask: 0b1_1111, rate_mask: (1 << 10) - 1, channels_max: 8 };
}

/// Bit in the rate mask, or `None` when `rate` is not a protocol rate.
pub fn rate_bit(rate: u32) -> Option<u16> {
    RATES.iter().position(|r| *r == rate).map(|i| 1u16 << i)
}

/// One accepted stream: rate, channels and packing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamFormat {
    bit_rate: u32,
    channels: u8,
    packing: Packing,
}

impl StreamFormat {
    /// Rejects rates, channel counts and packings the protocol does not carry.
    pub fn try_new(bit_rate: u32, channels: u8, packing: Packing) -> Result<Self> {
        if rate_bit(bit_rate).is_none() || !(1..=8).contains(&channels) {
            return Err(Error::Format);
        }
        if bit_rate % packing.samples() != 0 {
            return Err(Error::Format);
        }
        Ok(Self { bit_rate, channels, packing })
    }

    /// DSD bit rate of one channel.
    pub fn bit_rate(self) -> u32 {
        self.bit_rate
    }

    /// Channel count.
    pub fn channels(self) -> u8 {
        self.channels
    }

    /// Container layout.
    pub fn packing(self) -> Packing {
        self.packing
    }

    /// Bytes of one interleaved container across every channel.
    pub fn stride(self) -> usize {
        self.packing.container() * usize::from(self.channels)
    }

    /// Audio bytes per second.
    pub fn byte_rate(self) -> u64 {
        u64::from(self.bit_rate) * u64::from(self.channels) / 8
    }

    /// ALSA rate for this packing: the bit rate divided by the samples in one container.
    pub fn alsa_rate(self) -> u32 {
        self.bit_rate / self.packing.samples()
    }
}

/// Largest audio payload of one `Data` message for this stride.
pub fn max_audio(stride: usize) -> usize {
    let raw = MAX_PAYLOAD - DATA_HEADER;
    if stride == 0 {
        return 0;
    }
    raw - (raw % stride)
}

/// Ring size and period, both multiples of the stride. The ring is 500 ms capped at
/// [`RING_CAP`]; the period is 50 ms and never larger than the ring.
pub fn buffer_and_period(format: StreamFormat) -> (usize, usize) {
    let stride = format.stride();
    let rate = format.byte_rate() as usize;
    let mut period = (rate / 20).max(stride);
    period -= period % stride;
    let mut buffer = (rate / 2).max(period);
    buffer -= buffer % stride;
    if buffer > RING_CAP {
        buffer = RING_CAP - (RING_CAP % stride);
    }
    if period > buffer {
        period = buffer;
    }
    (buffer, period)
}

/// Bytes queued before the sleep and ALSA clocks start, unless the stream ends first.
pub fn start_fill(buffer: usize, stride: usize) -> usize {
    if stride == 0 || buffer == 0 {
        return 0;
    }
    let mut n = buffer / 2;
    n -= n % stride;
    if n == 0 { stride.min(buffer) } else { n }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_audio_is_stride_aligned() {
        for stride in [1usize, 2, 4, 8, 16, 32] {
            let max = max_audio(stride);
            assert_eq!(max % stride, 0);
            assert!(max + DATA_HEADER <= MAX_PAYLOAD);
            assert!(max + stride + DATA_HEADER > MAX_PAYLOAD);
        }
    }

    #[test]
    fn dsd256_stereo_sizes() {
        let format = StreamFormat::try_new(11_289_600, 2, Packing::U8).unwrap();
        assert_eq!(format.byte_rate(), 2_822_400);
        let (buffer, period) = buffer_and_period(format);
        assert_eq!(period, 2_822_400 / 20);
        assert_eq!(buffer, 2_822_400 / 2);
        assert_eq!(buffer % format.stride(), 0);
    }

    #[test]
    fn unknown_rate_is_rejected() {
        assert!(StreamFormat::try_new(44_100, 2, Packing::U8).is_err());
    }
}
