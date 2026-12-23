//! Simulated DAC for the matrix in `docs/dac-matrix.md`.
//!
//! This is a stand-in for hardware. It writes raw test vectors and reads them back. It is not
//! the product frame packer and not the headless player: those are other issues. A real DAC
//! still has to show bit order, channel mapping, USB quirks and an ASIO DSD-mode switch.
//! Nothing here is a bit-perfect claim for a backend.
//!
//! The in-memory capture keeps only the audio bytes. A pad (the `0x69` silence a device would
//! play) is not stored. On Linux, the same vectors are played through snd-aloop when that
//! device is open. The clip is one period of about 20 ms, written before the device starts,
//! and playback and capture are started together. The driver copies that period; silence
//! inserted by the timer fails the comparison. The device half runs only when
//! `DSDAMP_ALOOP=1`, so a missing device fails that run and ordinary tests stay quiet.
//! `DSDAMP_ALOOP_PLAY` and `DSDAMP_ALOOP_CAP` override `hw:Loopback,0,0` and `hw:Loopback,1,0`.

use dsdamp_net::Packing;

/// PCM rates the matrix plays, in hertz. 768 kHz is the loopback driver's ceiling.
pub const PCM_RATES: [u32; 10] =
    [44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000];

/// Highest rate snd-aloop accepts (kernel change that raised the old 192 kHz cap).
pub const LOOPBACK_MAX_RATE: u32 = 768_000;

const DSD64: u32 = 2_822_400;
const DSD128: u32 = 5_644_800;
const DSD256: u32 = 11_289_600;
const DSD2048: u32 = 90_316_800;
const CHANNELS: usize = 2;
const SILENCE: u8 = 0x69;

/// How a clip is laid out. Stereo throughout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Width {
    /// Little-endian 16-bit PCM.
    S16,
    /// Little-endian 32-bit PCM, also the DoP container.
    S32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Pcm { rate: u32, width: Width },
    Dop { dsd_rate: u32 },
    Native { packing: Packing, dsd_rate: u32 },
}

#[derive(Debug, thiserror::Error)]
enum SimError {
    #[error("length {len} is not a multiple of {stride} bytes")]
    Length { stride: usize, len: usize },
    #[error("DoP marker broke at frame {frame}")]
    Marker { frame: u32 },
    #[error("{0}")]
    Device(String),
    #[error("ALSA loopback timed out")]
    Timeout,
}

impl Layout {
    fn alsa_rate(self) -> u32 {
        match self {
            Layout::Pcm { rate, .. } => rate,
            Layout::Dop { dsd_rate } => dsd_rate / 16,
            Layout::Native { packing, dsd_rate } => dsd_rate / packing.samples(),
        }
    }

    fn stride(self) -> usize {
        let sample = match self {
            Layout::Pcm { width: Width::S16, .. } => 2,
            Layout::Pcm { width: Width::S32, .. } | Layout::Dop { .. } => 4,
            Layout::Native { packing, .. } => packing.container(),
        };
        sample * CHANNELS
    }

    fn label(self) -> String {
        match self {
            Layout::Pcm { rate, width: Width::S16 } => format!("PCM S16_LE {rate} Hz"),
            Layout::Pcm { rate, width: Width::S32 } => format!("PCM S32_LE {rate} Hz"),
            Layout::Dop { dsd_rate } => format!("DoP DSD{} at {} Hz", dsd_rate / 44_100, self.alsa_rate()),
            Layout::Native { packing, dsd_rate } => {
                format!("native {} DSD{} at {} Hz", packing.name(), dsd_rate / 44_100, self.alsa_rate())
            }
        }
    }

    /// The loopback driver stops at [`LOOPBACK_MAX_RATE`]. A faster cell stays on the capture.
    fn device_required(self) -> bool {
        self.alsa_rate() <= LOOPBACK_MAX_RATE
    }
}

fn cells() -> Vec<Layout> {
    let mut out = Vec::new();
    for rate in PCM_RATES {
        out.push(Layout::Pcm { rate, width: Width::S32 });
    }
    out.push(Layout::Pcm { rate: 48_000, width: Width::S16 });
    for dsd_rate in [DSD64, DSD128, DSD256] {
        out.push(Layout::Dop { dsd_rate });
        for packing in Packing::ALL {
            out.push(Layout::Native { packing, dsd_rate });
        }
    }
    out
}

/// About 20 ms, at least 128 frames, and an even count so a DoP join lands on a marker.
fn clip_frames(rate: u32) -> u32 {
    let frames = (u64::from(rate) * 20 / 1000).max(128) as u32;
    frames + frames % 2
}

/// Bytes of `frames` stereo frames starting at `start`. DoP markers follow the absolute frame.
fn pattern(layout: Layout, start: u32, frames: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(layout.stride() * frames as usize);
    for n in 0..frames {
        let frame = start + n;
        match layout {
            Layout::Pcm { width: Width::S16, .. } => {
                push_le(&mut out, frame, 2);
                push_le(&mut out, frame.wrapping_mul(3), 2);
            }
            Layout::Pcm { width: Width::S32, .. } => {
                push_le(&mut out, frame, 4);
                push_le(&mut out, frame.wrapping_mul(3), 4);
            }
            Layout::Dop { .. } => {
                out.extend_from_slice(&dop_word(frame, 0));
                out.extend_from_slice(&dop_word(frame, 1));
            }
            Layout::Native { packing, .. } => {
                for channel in 0..CHANNELS {
                    for byte in 0..packing.container() {
                        let value = (frame as u8)
                            .wrapping_mul(17)
                            .wrapping_add((channel as u8).wrapping_mul(9))
                            .wrapping_add(byte as u8);
                        out.push(value);
                    }
                }
            }
        }
    }
    out
}

fn push_le(out: &mut Vec<u8>, value: u32, width: usize) {
    for byte in 0..width {
        out.push((value >> (8 * byte)) as u8);
    }
}

fn dop_word(frame: u32, channel: u8) -> [u8; 4] {
    let marker = if frame % 2 == 0 { 0x05 } else { 0xFA };
    let hi = (frame as u8).wrapping_add(channel);
    let lo = (frame as u8).wrapping_mul(3).wrapping_add(channel);
    [0x00, lo, hi, marker]
}

fn markers_hold(bytes: &[u8], start: u32) -> Result<(), SimError> {
    let stride = 8;
    if bytes.len() % stride != 0 {
        return Err(SimError::Length { stride, len: bytes.len() });
    }
    for (index, frame) in bytes.chunks(stride).enumerate() {
        let n = start + index as u32;
        let word = dop_word(n, 0);
        let other = dop_word(n, 1);
        if frame[3] != word[3] || frame[7] != other[3] {
            return Err(SimError::Marker { frame: n });
        }
    }
    Ok(())
}

/// Audio bytes handed to a driver. The pad a device would play as silence is not kept.
#[derive(Debug, Default)]
struct Capture {
    audio: Vec<u8>,
}

impl Capture {
    fn emit(&mut self, audio: &[u8]) {
        self.audio.extend_from_slice(audio);
    }
}

fn aligned(layout: Layout, bytes: &[u8]) -> Result<(), SimError> {
    let stride = layout.stride();
    if stride == 0 || bytes.len() % stride != 0 {
        return Err(SimError::Length { stride, len: bytes.len() });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod alsa_play {
    use super::{LOOPBACK_MAX_RATE, Layout, SimError};
    use alsa::pcm::{Access, Format, HwParams, PCM};
    use alsa::{Direction, ValueOr};
    use std::thread;
    use std::time::{Duration, Instant};

    pub fn play(layout: Layout, parts: &[&[u8]]) -> Result<Vec<u8>, SimError> {
        let stride = layout.stride();
        let total: usize = parts.iter().map(|part| part.len()).sum();
        if stride == 0 || total == 0 || total % stride != 0 {
            return Err(SimError::Length { stride, len: total });
        }
        let period = (total / stride) as alsa::pcm::Frames;
        let (play_name, cap_name) = names()?;
        let play = open(&play_name, Direction::Playback)?;
        let cap = open(&cap_name, Direction::Capture)?;
        configure(&play, layout, period)?;
        configure(&cap, layout, period)?;
        hold(&play)?;
        hold(&cap)?;
        run_past_the_clip(&play)?;
        play.prepare().map_err(dev)?;
        cap.prepare().map_err(dev)?;
        prefill(&play, parts, stride)?;
        play.link(&cap).map_err(dev)?;
        play.start().map_err(dev)?;
        read_all(&cap, total, stride)
    }

    pub fn probe() -> Result<(), SimError> {
        let (play_name, cap_name) = names()?;
        let _play = open(&play_name, Direction::Playback)?;
        let _cap = open(&cap_name, Direction::Capture)?;
        Ok(())
    }

    fn names() -> Result<(String, String), SimError> {
        let play = std::env::var("DSDAMP_ALOOP_PLAY").unwrap_or_else(|_| "hw:Loopback,0,0".to_owned());
        let cap = std::env::var("DSDAMP_ALOOP_CAP").unwrap_or_else(|_| "hw:Loopback,1,0".to_owned());
        for name in [&play, &cap] {
            if name.is_empty() || name.as_bytes().contains(&0) {
                return Err(SimError::Device("invalid ALSA device name".to_owned()));
            }
        }
        Ok((play, cap))
    }

    fn open(device: &str, direction: Direction) -> Result<PCM, SimError> {
        PCM::new(device, direction, true).map_err(|err| SimError::Device(format!("{device}: {err}")))
    }

    fn configure(pcm: &PCM, layout: Layout, period: alsa::pcm::Frames) -> Result<(), SimError> {
        let params = HwParams::any(pcm).map_err(dev)?;
        params.set_rate_resample(false).map_err(dev)?;
        params.set_access(Access::RWInterleaved).map_err(dev)?;
        params.set_format(alsa_format(layout)).map_err(dev)?;
        params.set_channels(2).map_err(dev)?;
        let rate = layout.alsa_rate();
        params.set_rate(rate, ValueOr::Nearest).map_err(dev)?;
        if params.get_rate().map_err(dev)? != rate {
            return Err(SimError::Device(format!(
                "{} refused rate {rate} (loopback ceiling {LOOPBACK_MAX_RATE})",
                layout.label()
            )));
        }
        params.set_period_size(period, ValueOr::Nearest).map_err(dev)?;
        params.set_buffer_size(period.saturating_mul(4)).map_err(dev)?;
        pcm.hw_params(&params).map_err(dev)?;
        let (_, got) = pcm.get_params().map_err(dev)?;
        if got != period as u64 {
            return Err(SimError::Device(format!(
                "{} period is {got} frames, the clip is {period}",
                layout.label()
            )));
        }
        Ok(())
    }

    /// Keeps the stream from starting while the clip is written. The buffer is several periods.
    fn hold(pcm: &PCM) -> Result<(), SimError> {
        let (buffer, _) = pcm.get_params().map_err(dev)?;
        let sw = pcm.sw_params_current().map_err(dev)?;
        sw.set_start_threshold(buffer as alsa::pcm::Frames).map_err(dev)?;
        pcm.sw_params(&sw).map_err(dev)?;
        Ok(())
    }

    /// Keeps the playback side running when the clip has been played. Nothing follows the clip, so
    /// with the default threshold the driver reports an underrun in the same timer tick that
    /// completes the capture, and that stops the linked capture before it is read. The capture
    /// keeps its default: an overrun there still fails the check.
    fn run_past_the_clip(play: &PCM) -> Result<(), SimError> {
        let sw = play.sw_params_current().map_err(dev)?;
        let boundary = sw.get_boundary().map_err(dev)?;
        sw.set_stop_threshold(boundary).map_err(dev)?;
        play.sw_params(&sw).map_err(dev)?;
        Ok(())
    }

    fn prefill(play: &PCM, parts: &[&[u8]], stride: usize) -> Result<(), SimError> {
        let deadline = Instant::now() + Duration::from_secs(2);
        for part in parts {
            let mut off = 0;
            while off < part.len() {
                if Instant::now() > deadline {
                    return Err(SimError::Timeout);
                }
                match play.io_bytes().writei(&part[off..]) {
                    Ok(frames) => off += step(frames, stride, part.len() - off)?,
                    Err(err) if waiting(&err) => thread::sleep(Duration::from_millis(1)),
                    Err(err) => return Err(dev(err)),
                }
            }
        }
        Ok(())
    }

    fn read_all(cap: &PCM, total: usize, stride: usize) -> Result<Vec<u8>, SimError> {
        let mut got = vec![0u8; total];
        let mut read = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while read < total {
            if Instant::now() > deadline {
                return Err(SimError::Timeout);
            }
            match cap.io_bytes().readi(&mut got[read..]) {
                Ok(frames) => read += step(frames, stride, total - read)?,
                Err(err) if waiting(&err) => thread::sleep(Duration::from_millis(1)),
                Err(err) => return Err(dev(err)),
            }
        }
        Ok(got)
    }

    fn step(frames: usize, stride: usize, room: usize) -> Result<usize, SimError> {
        let n =
            frames.checked_mul(stride).ok_or_else(|| SimError::Device("frame count overflowed".into()))?;
        if n == 0 || n > room {
            return Err(SimError::Device("ALSA moved an unexpected frame count".into()));
        }
        Ok(n)
    }

    fn alsa_format(layout: Layout) -> Format {
        match layout {
            Layout::Pcm { width: super::Width::S16, .. } => Format::S16LE,
            Layout::Pcm { width: super::Width::S32, .. } | Layout::Dop { .. } => Format::S32LE,
            Layout::Native { packing, .. } => match packing {
                dsdamp_net::Packing::U8 => Format::DSDU8,
                dsdamp_net::Packing::U16Le => Format::DSDU16LE,
                dsdamp_net::Packing::U16Be => Format::DSDU16BE,
                dsdamp_net::Packing::U32Le => Format::DSDU32LE,
                dsdamp_net::Packing::U32Be => Format::DSDU32BE,
            },
        }
    }

    fn waiting(err: &alsa::Error) -> bool {
        matches!(
            std::io::Error::from_raw_os_error(err.errno()).kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        )
    }

    fn dev(err: alsa::Error) -> SimError {
        SimError::Device(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cell_is_a_whole_number_of_frames() {
        for layout in cells() {
            let bytes = pattern(layout, 0, 128);
            aligned(layout, &bytes).unwrap();
            assert_eq!(bytes.len(), layout.stride() * 128, "{}", layout.label());
        }
    }

    #[test]
    fn dop_markers_continue_across_the_join_and_a_seek_is_the_tail() {
        let layout = Layout::Dop { dsd_rate: DSD256 };
        let head = pattern(layout, 0, 64);
        let tail = pattern(layout, 64, 64);
        let whole = pattern(layout, 0, 128);
        assert_eq!([&head[..], &tail[..]].concat(), whole);
        markers_hold(&whole, 0).unwrap();
        let from = 40u32;
        let start = from as usize * layout.stride();
        markers_hold(&whole[start..], from).unwrap();
        assert_ne!(&whole[start..start + layout.stride()], &whole[..layout.stride()]);
    }

    #[test]
    fn capture_keeps_the_audio_and_drops_the_device_pad() {
        let layout = Layout::Pcm { rate: 48_000, width: Width::S32 };
        let audio = pattern(layout, 0, 16);
        let mut period = audio.clone();
        period.resize(period.len() + layout.stride() * 4, SILENCE);
        let mut cap = Capture::default();
        cap.emit(&period[..audio.len()]);
        assert_eq!(cap.audio, audio);
        assert_ne!(cap.audio.len(), period.len());
    }

    #[test]
    fn a_rate_change_gapless_join_and_seek_stay_on_the_capture() {
        let slow = Layout::Pcm { rate: 48_000, width: Width::S32 };
        let fast = Layout::Pcm { rate: 768_000, width: Width::S32 };
        let mut first = Capture::default();
        let mut second = Capture::default();
        let a = pattern(slow, 0, 32);
        let b = pattern(fast, 0, 32);
        first.emit(&a);
        second.emit(&b);
        assert_eq!(first.audio, a);
        assert_eq!(second.audio, b);
        assert_ne!(slow.alsa_rate(), fast.alsa_rate());

        let dop = Layout::Dop { dsd_rate: DSD64 };
        let head = pattern(dop, 0, 32);
        let tail = pattern(dop, 32, 32);
        let mut joined = Capture::default();
        joined.emit(&head);
        joined.emit(&tail);
        assert_eq!(joined.audio, pattern(dop, 0, 64));

        let native = Layout::Native { packing: Packing::U32Le, dsd_rate: DSD64 };
        let all = pattern(native, 0, 64);
        let at = 20 * native.stride();
        let mut sought = Capture::default();
        sought.emit(&all[at..]);
        assert_eq!(sought.audio, all[at..]);
    }

    #[test]
    fn dsd2048_capture_matches_the_bytes_and_drops_the_pad() {
        let layout = Layout::Native { packing: Packing::U32Le, dsd_rate: DSD2048 };
        assert_eq!(layout.alsa_rate(), 2_822_400);
        assert!(!layout.device_required());
        let head = pattern(layout, 0, 64);
        let tail = pattern(layout, 64, 64);
        let mut joined = Capture::default();
        joined.emit(&head);
        joined.emit(&tail);
        assert_eq!(joined.audio, pattern(layout, 0, 128));
        let all = pattern(layout, 0, 128);
        let at = 40 * layout.stride();
        let mut sought = Capture::default();
        sought.emit(&all[at..]);
        assert_eq!(sought.audio, all[at..]);
        let mut period = head.clone();
        period.resize(head.len() + layout.stride() * 4, SILENCE);
        let mut padded = Capture::default();
        padded.emit(&period[..head.len()]);
        assert_eq!(padded.audio, head);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn loopback_plays_the_matrix_including_a_rate_change_gapless_and_seek() {
        if !device_wanted() {
            return;
        }
        for layout in cells() {
            let bytes = pattern(layout, 0, clip_frames(layout.alsa_rate()));
            match alsa_play::play(layout, &[&bytes]) {
                Ok(got) => assert_eq!(got, bytes, "{}", layout.label()),
                Err(err) if !layout.device_required() => {
                    eprintln!("simulated DAC: {} is above the loopback ceiling: {err}", layout.label());
                }
                Err(err) => panic!("{}: {err}", layout.label()),
            }
        }
        let slow = Layout::Pcm { rate: 48_000, width: Width::S32 };
        let fast = Layout::Pcm { rate: 768_000, width: Width::S32 };
        let a = pattern(slow, 0, clip_frames(slow.alsa_rate()));
        let b = pattern(fast, 0, clip_frames(fast.alsa_rate()));
        assert_eq!(alsa_play::play(slow, &[&a]).unwrap(), a);
        assert_eq!(alsa_play::play(fast, &[&b]).unwrap(), b);

        let dop = Layout::Dop { dsd_rate: DSD256 };
        let frames = clip_frames(dop.alsa_rate());
        let half = frames / 2;
        let head = pattern(dop, 0, half);
        let tail = pattern(dop, half, frames - half);
        let got = alsa_play::play(dop, &[&head, &tail]).unwrap();
        assert_eq!(got, pattern(dop, 0, frames));

        let native = Layout::Native { packing: Packing::U8, dsd_rate: DSD64 };
        let native_frames = clip_frames(native.alsa_rate());
        let all = pattern(native, 0, native_frames);
        let from = (native_frames / 2) as usize * native.stride();
        assert_eq!(alsa_play::play(native, &[&all[from..]]).unwrap(), all[from..]);

        let dsd2048 = Layout::Native { packing: Packing::U32Le, dsd_rate: DSD2048 };
        let wide = pattern(dsd2048, 0, clip_frames(dsd2048.alsa_rate()));
        match alsa_play::play(dsd2048, &[&wide]) {
            Ok(got) => assert_eq!(got, wide),
            Err(err) => eprintln!("simulated DAC: DSD2048 is above the loopback ceiling: {err}"),
        }
    }

    #[cfg(target_os = "linux")]
    fn device_wanted() -> bool {
        if std::env::var("DSDAMP_ALOOP").ok().as_deref() != Some("1") {
            return false;
        }
        alsa_play::probe().unwrap_or_else(|err| panic!("ALSA loopback required but not open: {err}"));
        true
    }
}
