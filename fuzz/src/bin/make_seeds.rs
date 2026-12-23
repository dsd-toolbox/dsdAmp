//! Writes small valid DSF, DFF, WAV and FLAC files into `corpus/source_read/` as seed inputs,
//! made with dsd2pcm's writers and the network outputs' FLAC writer, and `.wsz` skins into
//! `corpus/wsz_skin/`, made from the built-in skin, so nothing binary is committed. Run from the `fuzz` directory: `cargo run --release --bin make_seeds`
//! (.github/scripts/fuzz-smoke.sh does).
#![expect(clippy::unwrap_used, reason = "a seed generator fails by panicking")]

use dsd2pcm::dff::DffWriter;
use dsd2pcm::dsf::DsfWriter;
use dsd2pcm::io::DsdWrite as _;
use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_netout::flac::FlacWriter;
use dsdamp_skin::Skin;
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

/// A `.wsz` of the built-in skin: its sheets as BMP (or PNG) under `folder`, plus `texts`.
fn wsz(folder: &str, png: bool, sheets: &[&str], texts: &[(&str, &str)]) -> Vec<u8> {
    let base = Skin::default_skin();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (sheet, file) in dsdamp_skin::skin::SHEETS {
        if !sheets.is_empty() && !sheets.contains(sheet) {
            continue;
        }
        let img = image::DynamicImage::ImageRgba8(base.sheet(sheet).unwrap().clone()).to_rgb8();
        let mut out = Cursor::new(Vec::new());
        let (format, ext) = if png { (image::ImageFormat::Png, "png") } else { (image::ImageFormat::Bmp, "bmp") };
        img.write_to(&mut out, format).unwrap();
        files.push((format!("{folder}{}.{ext}", file.to_uppercase()), out.into_inner()));
    }
    for (name, text) in texts {
        files.push((format!("{folder}{name}"), text.as_bytes().to_vec()));
    }
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
    dsdamp_skin::archive::write_stored(&refs)
}

fn skin_seeds() {
    let dir = Path::new("corpus/wsz_skin");
    fs::create_dir_all(dir).unwrap();
    let texts = [
        ("PLEDIT.TXT", "[Text]\r\nNormal=#00FF00\r\nCurrent=#FFFFFF\r\nNormalBG=#000000\r\nSelectedBG=#0000C6\r\nFont=Arial\r\n"),
        ("VISCOLOR.TXT", "0,0,0, // background\r\n24,33,41, // dots\r\n239,49,16,\r\n"),
        ("REGION.TXT", "[Normal]\r\nNumPoints=4\r\nPointList=0,0,275,0,275,116,0,116\r\n[WindowShade]\r\nNumPoints=3\r\nPointList=0,0,275,0,0,14\r\n"),
    ];
    let seeds: Vec<(&str, Vec<u8>)> = vec![
        ("full.wsz", wsz("", false, &[], &texts)),
        ("nested-png.wsz", wsz("My Skin/", true, &[], &[])),
        ("main-only.wsz", wsz("", false, &["MAIN", "TEXT"], &texts[2..])),
        ("texts-only.wsz", wsz("skin\\", false, &["GEN"], &texts)),
    ];
    for (name, bytes) in seeds {
        fs::write(dir.join(name), bytes).unwrap();
    }
}

fn main() {
    skin_seeds();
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
        ("dsf-dsd256-trim.dsf", dsf(2, 4704 * 4 + 1, DSD64 * 4, 3)),
        ("dff-dsd1024-mono.dff", dff(1, 4704 * 9 + 5, DSD64 * 16)),
        ("dsf-dsd128-48k.dsf", dsf(2, 4704 * 2, 6_144_000, 0)),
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
    control_remote_seeds();
    dsd_pack_seeds();
    playlist_seeds();
    settings_seeds();
    folder_order_seeds();
}

/// Settings files for `saved_settings`: the defaults, everything set, and a newer version.
fn settings_seeds() {
    use dsdamp_control::settings::{Settings, encode};
    let dir = Path::new("corpus/saved_settings");
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("defaults.json"), encode(&Settings::default()).unwrap().0).unwrap();
    let full = br#"{"version":1,"sound":{"volume_db":-12.5,"balance":0.5,"muted":true,"equalizer":true,
"preamp_db":-3,"bands_db":[1,2,3,4,5,-1,-2,-3,-4,-5.5],"bit_perfect":true,"headroom_db":-6,"fixed_volume":true},
"shuffle":true,"repeat":"one","sacd_area":"multichannel","queue":{"index":1,"position_ms":61000,"entries":[
{"path":"/m/Caf%E9 100%25.flac","escaped":true},
{"path":"/m/d.iso#sacd:stereo:1","meta":{"title":"T","artist":"A","duration_ms":9000}}]},"output":{"name":"DAC"}}"#;
    fs::write(dir.join("full.json"), full).unwrap();
    fs::write(dir.join("newer.json"), br#"{"version":2,"sound":7}"#).unwrap();
}

/// Inputs for `control_remote`: one frame of each kind, every command value kind, and two frames
/// that must be refused.
fn control_remote_seeds() {
    use dsdamp_control::remote::{Decoder, Frame, Notice, Snapshot, WireCmd, encode};
    use dsdamp_control::{OutputInfo, QueueMeta, State};
    let dir = Path::new("corpus/control_remote");
    fs::create_dir_all(dir).unwrap();
    let mut state = State::default();
    state.queue = vec!["disc.iso#1".into(), "b.flac".into()];
    let meta = QueueMeta::new("One", Some("Someone".to_owned()), std::time::Duration::from_secs(61));
    state.queue_meta.insert("disc.iso#1".into(), meta);
    state.output = Some(OutputInfo::new("DAC", "PCM 48 kHz, 2 ch"));
    let detailed = Snapshot::detailed(&state, 7, &dsdamp_control::PeakGuardReport::default());
    let mut frames = vec![
        Frame::Hello { api: 3, token: Some("ab".repeat(32)) },
        Frame::Challenge,
        Frame::Pair { code: "135790".to_owned() },
        Frame::Paired { token: "ab".repeat(32) },
        Frame::Reject { why: "version".to_owned() },
        Frame::Details,
        Frame::State { state: Snapshot::from_state(&state) },
        Frame::State { state: detailed.clone() },
        Frame::Event { event: Notice::State { state: detailed } },
        Frame::Event { event: Notice::Position { ms: 1 } },
        Frame::Bye,
    ];
    frames.extend(
        [
            WireCmd::Open { paths: vec!["a.flac".to_owned()] },
            WireCmd::Remove { indexes: vec![0, 2] },
            WireCmd::SetRepeat { mode: "one".to_owned() },
            WireCmd::SetEqBand { band: 9, db: 4.5 },
            WireCmd::SetBitPerfect { on: true },
            WireCmd::SetHeadroom { db: -3.0 },
            WireCmd::SetFixedVolume { on: true },
            WireCmd::SetSacdArea { area: "multichannel".to_owned() },
        ]
        .map(|cmd| Frame::Cmd { cmd }),
    );
    for (index, frame) in frames.into_iter().enumerate() {
        let mut buf = Vec::new();
        encode(&frame, &mut buf).unwrap();
        assert_eq!(Decoder::new().push(&buf).unwrap(), vec![frame]);
        fs::write(dir.join(format!("frame-{index}.bin")), buf).unwrap();
    }
    let body = br#"{"op":"cmd","cmd":{"do":"set_headroom","db":-1e300}}"#;
    let mut huge = u32::try_from(body.len()).unwrap().to_le_bytes().to_vec();
    huge.extend_from_slice(body);
    fs::write(dir.join("not-an-f32.bin"), huge).unwrap();
    fs::write(dir.join("oversize.bin"), u32::MAX.to_le_bytes()).unwrap();
}

/// Inputs for `folder_order`: three file names, one a line.
fn folder_order_seeds() {
    let dir = Path::new("corpus/folder_order");
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("numbers.txt"), "2 - Two.flac\n010 - Ten.flac\n10 - Ten.flac").unwrap();
    fs::write(dir.join("letters.txt"), "cd1\ncd\né1a").unwrap();
}

/// Inputs for `playlist_file`: a kind byte (0 M3U, 1 M3U8, 2 PLS), then the file.
fn playlist_seeds() {
    let dir = Path::new("corpus/playlist_file");
    fs::create_dir_all(dir).unwrap();
    let seeds: [(&str, u8, &[u8]); 4] = [
        ("m3u-extended.bin", 0, b"#EXTM3U\n#EXTINF:12,A\n01.flac\n../b.dsf\nhttp://x/y\n"),
        ("m3u-1252.bin", 0, b"Caf\xE9 \x96.flac\r\nAlbum\\02.wav\r\n"),
        ("m3u8-urls.bin", 1, b"\xEF\xBB\xBFfile:///m/Caf%C3%A9.flac\nfile://localhost/x.dsf\n"),
        ("pls.bin", 2, b"[playlist]\nFile2=b.flac\nfile1=a.flac\nNumberOfEntries=2\n"),
    ];
    for (name, kind, body) in seeds {
        let mut bytes = vec![kind];
        bytes.extend_from_slice(body);
        fs::write(dir.join(name), bytes).unwrap();
    }
}

/// Raw inputs for `dsd_pack`: channel count, format, bit order, then payload bytes.
fn dsd_pack_seeds() {
    let dir = Path::new("corpus/dsd_pack");
    fs::create_dir_all(dir).unwrap();
    let seeds: &[(&str, &[u8])] = &[
        ("mono-u8", &[0, 0, 0, 0x80, 0x01, 0x11, 0x22]),
        ("stereo-u32-le", &[1, 3, 0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]),
        ("stereo-dop", &[1, 7, 0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]),
        ("lsb-u16-be", &[1, 2, 1, 0x01, 0x80, 0x00, 0xFF]),
        ("six-asio-lsb", &[5, 5, 0, 0x80, 0x01, 0x02, 0x03, 0x04, 0x05]),
    ];
    for (name, bytes) in seeds {
        fs::write(dir.join(name), bytes).unwrap();
    }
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
