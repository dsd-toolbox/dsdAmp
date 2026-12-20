//! Writes small valid DSF, DFF, WAV and FLAC files into `corpus/source_read/` as seed inputs,
//! made with dsd2pcm's writers and the network outputs' FLAC writer, so nothing binary is
//! committed. Run from the `fuzz` directory: `cargo run --release --bin make_seeds`
//! (.github/scripts/fuzz-smoke.sh does).
#![expect(clippy::unwrap_used, reason = "a seed generator fails by panicking")]

use dsd2pcm::dff::DffWriter;
use dsd2pcm::dsf::DsfWriter;
use dsd2pcm::io::DsdWrite as _;
use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_netout::flac::FlacWriter;
use std::fs;
use std::io::Cursor;
use std::path::Path;

const DSD64: u32 = 2_822_400;

/// `n` bytes per channel of a fixed bit pattern.
fn pattern(ch: usize, n: usize) -> Vec<Vec<u8>> {
    (0..ch).map(|c| (0..n).map(|i| (i * 37 + c * 11) as u8).collect()).collect()
}

fn dsf(ch: usize, n: usize, rate: u32, trim: u64) -> Vec<u8> {
    let mut w = DsfWriter::new(Cursor::new(Vec::new()), ch as u16, rate, None).unwrap();
    w.write_bytes(&pattern(ch, n)).unwrap();
    w.finish(n as u64 * 8 - trim).unwrap();
    w.into_inner().into_inner()
}

fn dff(ch: usize, n: usize, rate: u32) -> Vec<u8> {
    let mut w = DffWriter::new(Cursor::new(Vec::new()), ch as u16, rate).unwrap();
    w.write_bytes(&pattern(ch, n)).unwrap();
    w.finish(n as u64 * 8).unwrap();
    w.into_inner().into_inner()
}

fn wav(format: WavFormat, ch: u16, rate: u32, frames: usize) -> Vec<u8> {
    let mut w = WavWriter::new(Cursor::new(Vec::new()), format, ch, rate).unwrap();
    let raw: Vec<u8> = (0..frames * usize::from(ch) * format.bytes()).map(|i| (i * 53) as u8).collect();
    w.write_raw(&raw).unwrap();
    w.finish().unwrap();
    w.into_inner().into_inner()
}

fn flac(ch: u16, rate: u32, frames: usize) -> Vec<u8> {
    let mut w = FlacWriter::new(Cursor::new(Vec::new()), ch, rate, Some(frames as u64)).unwrap();
    let samples: Vec<i32> =
        (0..frames * usize::from(ch)).map(|i| ((i as i32 * 7919) % 0x0080_0000) - 0x0040_0000).collect();
    w.write(&samples).unwrap();
    w.finish().unwrap().into_inner()
}

fn main() {
    let dir = Path::new("corpus/source_read");
    fs::create_dir_all(dir).unwrap();
    // DSD frames are 4704 bytes per channel: one partial frame, a few frames (a run plus its
    // right neighbour), and a trimmed last frame.
    let seeds: Vec<(&str, Vec<u8>)> = vec![
        ("dsf-stereo-short.dsf", dsf(2, 100, DSD64, 0)),
        ("dsf-stereo-runs.dsf", dsf(2, 4704 * 10, DSD64, 3)),
        ("dsf-mono.dsf", dsf(1, 4704 + 17, DSD64, 0)),
        ("dsf-6ch.dsf", dsf(6, 4704 * 2, DSD64, 0)),
        ("dsf-dsd128.dsf", dsf(2, 64, DSD64 * 2, 0)),
        ("dff-stereo.dff", dff(2, 4704 * 3 + 5, DSD64)),
        ("wav-i16.wav", wav(WavFormat::I16, 2, 44_100, 5000)),
        ("wav-i24-mono.wav", wav(WavFormat::I24, 1, 96_000, 300)),
        ("wav-f32.wav", wav(WavFormat::F32, 2, 48_000, 64)),
        ("flac-stereo.flac", flac(2, 44_100, 5000)),
        ("flac-mono.flac", flac(1, 88_200, 100)),
    ];
    for (name, bytes) in seeds {
        fs::write(dir.join(name), bytes).unwrap();
    }
    net_message_seeds();
}

fn net_message_seeds() {
    use dsdamp_net::{encode, Data, Decoder, Finished, Hello, Message, VERSION};
    let dir = Path::new("corpus/net_message");
    fs::create_dir_all(dir).unwrap();
    let samples = [
        Message::ClientHello(Hello { version: VERSION, bit_rate: DSD64, channels: 2, packing: 1 }),
        Message::Data(Data { sequence: 0, audio: vec![0x69, 0x96, 0xA5, 0x5A] }),
        Message::Finish,
        Message::Abort,
        Message::Caps,
        Message::Finished(Finished { bytes: 20_321_280_000, buffer_underruns: 0, clock_underruns: 0 }),
    ];
    for (index, msg) in samples.into_iter().enumerate() {
        let mut buf = Vec::new();
        encode(&msg, &mut buf).unwrap();
        let round = Decoder::new().push(&buf).unwrap();
        assert_eq!(round, vec![msg]);
        fs::write(dir.join(format!("msg-{index}.bin")), buf).unwrap();
    }
    let mut oversize = 70_000u32.to_le_bytes().to_vec();
    oversize.extend_from_slice(&4u16.to_le_bytes());
    fs::write(dir.join("oversize.bin"), oversize).unwrap();
}
