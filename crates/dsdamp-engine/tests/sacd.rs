//! Integration tests for SACD ISO playback: TOC metadata, stereo/multichannel area selection,
//! gapless conversion across contiguous tracks, seeking, player queue expansion, and refusal of
//! non-SACD ISOs.
//!
//! Uses a small in-test synthetic image layout (plain DSD sectors only, never a parser or
//! production writer) so the tests run hermetically on every platform without binary fixtures.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test helpers fail the test by panicking")]

use dsd2pcm::frames::{Converter, FRAME_BYTES_PER_CHANNEL, PcmConfig, PcmOut, Run};
use dsd2pcm::io::DsdWrite as _;
use dsd2pcm::{Cutoff, PcmRate};
use dsdamp_engine::player::{Command, Event, Player};
use dsdamp_engine::renderer::LocalRenderer;
use dsdamp_engine::sacd::{self, SacdArea};
use dsdamp_engine::source::{self, Container, Encoding};
use dsdamp_sink::Capture;
use dsdamp_sink::dsd::{self, BitOrder, DopPhase, DsdFormat};
use dsdamp_sink::pcm::{NullSink, Pace};
use scarletbook::{Disc, Slot};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

const S: usize = 2048;
const STEREO_TOC_LSN: usize = 540;
const MC_TOC_LSN: usize = 546;
const AREA_TOC_SECTORS: usize = 6;
const STEREO_AUDIO_LSN: usize = 552;
const PCM_PER_SACD_FRAME: usize = 1176;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dsdamp-sacd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(img: &mut [u8], at: usize, bytes: &[u8]) {
    img[at..at + bytes.len()].copy_from_slice(bytes);
}

fn tc(n: u32) -> [u8; 3] {
    [(n / 4500) as u8, (n / 75 % 60) as u8, (n % 75) as u8]
}

struct TrackDef {
    start: u32,
    duration: u32,
    title: &'static str,
    performer: &'static str,
}

/// Packs plain DSD frames (each `channels * 4704` bytes) into 2048-byte SACD audio sectors.
fn pack_dsd_frames(frames: &[Vec<u8>]) -> Vec<[u8; S]> {
    #[derive(Default)]
    struct Sec {
        starts: Vec<usize>,
        packets: Vec<(bool, usize, usize, usize)>,
        used: usize,
    }
    let mut plan: Vec<Sec> = vec![Sec::default()];
    for (i, data) in frames.iter().enumerate() {
        let mut off = 0;
        while off < data.len() {
            let starting = off == 0;
            let cur = plan.last_mut().unwrap();
            let need_new = cur.packets.len() == 7 || (starting && cur.starts.len() == 7);
            let h = 1 + 2 * (cur.packets.len() + 1) + (cur.starts.len() + usize::from(starting)) * 3;
            if need_new || h + cur.used >= S {
                plan.push(Sec::default());
                continue;
            }
            let n = (data.len() - off).min(S - h - cur.used).min(2047);
            if starting {
                cur.starts.push(i);
            }
            cur.packets.push((starting, i, off, n));
            cur.used += n;
            off += n;
        }
    }
    plan.iter()
        .filter(|s| !s.packets.is_empty())
        .map(|s| {
            let mut out = [0u8; S];
            out[0] = ((s.starts.len() as u8) << 2) | ((s.packets.len() as u8) << 5);
            let mut at = 1;
            for &(start, _, _, len) in &s.packets {
                let w = (u16::from(start) << 15) | (2 << 11) | len as u16;
                put(&mut out, at, &w.to_be_bytes());
                at += 2;
            }
            for &i in &s.starts {
                put(&mut out, at, &tc(i as u32));
                at += 3;
            }
            for &(_, i, off, len) in &s.packets {
                put(&mut out, at, &frames[i][off..off + len]);
                at += len;
            }
            out
        })
        .collect()
}

fn write_area_toc(
    img: &mut [u8],
    toc_lsn: usize,
    sig: &[u8; 8],
    channels: u8,
    audio_lsn: usize,
    audio_sectors: usize,
    tracks: &[TrackDef],
) {
    let playtime: u32 = tracks.iter().map(|t| t.end_frame()).max().unwrap_or(0);
    let a = toc_lsn * S;
    put(img, a, sig);
    img[a + 8] = 1;
    img[a + 9] = 20;
    img[a + 20] = 4; // DSD64 sample frequency code
    img[a + 21] = 2; // plain DSD frame format (0 = DST)
    img[a + 32] = channels;
    put(img, a + 64, &tc(playtime));
    img[a + 69] = tracks.len() as u8;
    put(img, a + 72, &(audio_lsn as u32).to_be_bytes());
    put(img, a + 76, &((audio_lsn + audio_sectors - 1) as u32).to_be_bytes());
    img[a + 80] = 1;
    put(img, a + 88, b"en\x02");

    let ttxt = a + S;
    put(img, ttxt, b"SACDTTxt");
    let igl = a + 2 * S;
    put(img, igl, b"SACD_IGL");
    let trl1 = a + 4 * S;
    put(img, trl1, b"SACDTRL1");
    let trl2 = a + 5 * S;
    put(img, trl2, b"SACDTRL2");

    let mut text_at = 600usize;
    for (i, tr) in tracks.iter().enumerate() {
        put(img, trl1 + 8 + 4 * i, &(audio_lsn as u32).to_be_bytes());
        put(img, trl1 + 1028 + 4 * i, &(audio_sectors as u32).to_be_bytes());
        put(img, trl2 + 8 + 4 * i, &tc(tr.start));
        put(img, trl2 + 1028 + 4 * i, &tc(tr.duration));

        let mut items: Vec<(u8, &str)> = Vec::new();
        if !tr.title.is_empty() {
            items.push((0x01, tr.title));
        }
        if !tr.performer.is_empty() {
            items.push((0x02, tr.performer));
        }
        if !items.is_empty() {
            put(img, ttxt + 8 + 2 * i, &(text_at as u16).to_be_bytes());
            put(img, ttxt + text_at, &[items.len() as u8, 0, 0, 0]);
            let mut cur = text_at + 4;
            for (kind, text) in items {
                // Track text item: item type, reserved/padding byte (0x20), text bytes, NUL.
                put(img, ttxt + cur, &[kind, 0x20]);
                cur += 2;
                put(img, ttxt + cur, text.as_bytes());
                cur += text.len();
                img[ttxt + cur] = 0;
                cur += 1;
            }
            text_at = cur;
        }
    }
}

impl TrackDef {
    fn end_frame(&self) -> u32 {
        self.start + self.duration
    }
}

/// Deterministic pseudo-varying DSD64 frame bytes so filter continuity and seeks are visible.
fn make_frame(frame_idx: usize, channels: usize) -> Vec<u8> {
    let mut data = vec![0u8; FRAME_BYTES_PER_CHANNEL * channels];
    for (b, slot) in data.iter_mut().enumerate() {
        let ch = b % channels;
        let k = b / channels;
        let v =
            frame_idx.wrapping_mul(131).wrapping_add(k.wrapping_mul(17)).wrapping_add(ch.wrapping_mul(53));
        *slot = (v as u8) ^ 0x69;
    }
    data
}

fn build_synthetic_iso(
    album_artist: &str,
    stereo_tracks: &[TrackDef],
    stereo_frames: &[Vec<u8>],
    mc_tracks: Option<&[TrackDef]>,
    mc_frames: Option<&[Vec<u8>]>,
) -> Vec<u8> {
    let stereo_sectors = pack_dsd_frames(stereo_frames);
    let mc_sectors = mc_frames.map(pack_dsd_frames).unwrap_or_default();
    let mc_audio_lsn = STEREO_AUDIO_LSN + stereo_sectors.len().max(1);
    let total_sectors = mc_audio_lsn + if mc_tracks.is_some() { mc_sectors.len().max(1) } else { 0 };
    let mut img = vec![0u8; total_sectors * S];

    let m = 510 * S;
    put(&mut img, m, b"SACDMTOC");
    img[m + 8] = 1;
    img[m + 9] = 20;
    put(&mut img, m + 16, &1u16.to_be_bytes());
    put(&mut img, m + 18, &1u16.to_be_bytes());
    put(&mut img, m + 24, b"CAT-TEST");
    put(&mut img, m + 64, &(STEREO_TOC_LSN as u32).to_be_bytes());
    put(&mut img, m + 84, &(AREA_TOC_SECTORS as u16).to_be_bytes());
    if mc_tracks.is_some() {
        put(&mut img, m + 72, &(MC_TOC_LSN as u32).to_be_bytes());
        put(&mut img, m + 86, &(AREA_TOC_SECTORS as u16).to_be_bytes());
    }
    img[m + 128] = 1;
    put(&mut img, m + 136, b"en\x02");
    let t = m + S;
    put(&mut img, t, b"SACDText");
    put(&mut img, t + 16, &48u16.to_be_bytes());
    put(&mut img, t + 48, b"Synthetic Album\0");
    if !album_artist.is_empty() {
        put(&mut img, t + 18, &80u16.to_be_bytes());
        put(&mut img, t + 80, album_artist.as_bytes());
        img[t + 80 + album_artist.len()] = 0;
    }
    put(&mut img, m + 9 * S, b"SACD_Man");
    let master = img[m..m + 10 * S].to_vec();
    for copy in [520, 530] {
        put(&mut img, copy * S, &master);
    }

    write_area_toc(
        &mut img,
        STEREO_TOC_LSN,
        b"TWOCHTOC",
        2,
        STEREO_AUDIO_LSN,
        stereo_sectors.len().max(1),
        stereo_tracks,
    );
    for (i, sec) in stereo_sectors.iter().enumerate() {
        put(&mut img, (STEREO_AUDIO_LSN + i) * S, sec);
    }

    if let Some(mct) = mc_tracks {
        write_area_toc(&mut img, MC_TOC_LSN, b"MULCHTOC", 6, mc_audio_lsn, mc_sectors.len().max(1), mct);
        for (i, sec) in mc_sectors.iter().enumerate() {
            put(&mut img, (mc_audio_lsn + i) * S, sec);
        }
    }

    img
}

fn wait_for(events: &Receiver<Event>, mut want: impl FnMut(&Event) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        if let Ok(e) = events.recv_timeout(Duration::from_millis(50)) {
            let done = want(&e);
            seen.push(e);
            if done {
                return seen;
            }
        }
    }
    panic!("timed out; saw {seen:?}");
}

/// Extracts a track's raw interleaved DSD frames directly via `scarletbook` as the reference.
fn reference_scarletbook_dsd(iso: &Path, slot: Slot, track: u32) -> Vec<Vec<u8>> {
    let mut disc = Disc::open(BufReader::new(File::open(iso).unwrap())).unwrap();
    let mut iter = disc.track_audio(slot, track).unwrap();
    let mut frames = Vec::new();
    for item in &mut iter {
        frames.push(item.unwrap().data);
    }
    frames
}

/// Deinterleaves `frames` (`channels * 4704` bytes each) into MSB-first planar buffers.
fn deinterleave(frames: &[Vec<u8>], channels: usize) -> Vec<Vec<u8>> {
    let mut planar = vec![Vec::with_capacity(frames.len() * FRAME_BYTES_PER_CHANNEL); channels];
    for frame in frames {
        for chunk in frame.chunks_exact(channels) {
            for (c, &b) in chunk.iter().enumerate() {
                planar[c].push(b);
            }
        }
    }
    planar
}

fn write_dsf(path: &Path, planar: &[Vec<u8>]) {
    let file = File::create(path).unwrap();
    let mut w = dsd2pcm::dsf::DsfWriter::new(file, planar.len() as u16, 2_822_400, None).unwrap();
    w.write_bytes(planar).unwrap();
    let samples = (planar[0].len() as u64) * 8;
    w.finish(samples).unwrap();
}

#[test]
fn sacd_toc_metadata_and_raw_dsd_match_source() {
    let dir = scratch("meta");
    let iso = dir.join("disc.iso");
    let stereo_frames: Vec<Vec<u8>> = (0..10).map(|i| make_frame(i, 2)).collect();
    let tracks = [
        TrackDef { start: 0, duration: 4, title: "Opening", performer: "Soloist" },
        TrackDef { start: 4, duration: 6, title: "Finale", performer: "" },
    ];
    std::fs::write(&iso, build_synthetic_iso("Album Artist", &tracks, &stereo_frames, None, None)).unwrap();

    let listed = sacd::list_tracks(&iso, SacdArea::Stereo).unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].number, 1);
    assert_eq!(listed[0].title, "Opening");
    assert_eq!(listed[0].artist.as_deref(), Some("Soloist"));
    assert_eq!(listed[0].channels, 2);
    assert!(!listed[0].dst);
    assert!((listed[0].duration.as_secs_f64() - 4.0 / 75.0).abs() < 1e-6);

    assert_eq!(listed[1].number, 2);
    assert_eq!(listed[1].title, "Finale");
    assert_eq!(listed[1].artist.as_deref(), Some("Album Artist"));

    // Requesting multichannel on a stereo-only disc gives a clear error.
    let mc_err = sacd::list_tracks(&iso, SacdArea::Multichannel).unwrap_err().to_string();
    assert!(mc_err.contains("multichannel"), "{mc_err}");

    // On-the-fly DSD stream matches direct scarletbook extraction bit for bit.
    for (idx, range) in [(1u32, 0..4), (2u32, 4..10)] {
        let ref_frames = reference_scarletbook_dsd(&iso, Slot::TwoChannel, idx);
        assert_eq!(ref_frames, stereo_frames[range.clone()]);
        let (info, mut stream) = source::open_dsd(&listed[(idx - 1) as usize].path).unwrap();
        assert!(!info.converted);
        assert_eq!(info.rate, 2_822_400);
        assert_eq!(info.frames, (range.len() as u64) * (FRAME_BYTES_PER_CHANNEL as u64) * 8);
        let mut got = vec![Vec::new(); 2];
        while stream.read_bytes(1500, &mut got).unwrap() > 0 {}
        assert_eq!(got, deinterleave(&ref_frames, 2));
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sacd_native_dsd_and_dop_capture_match_scarletbook_and_dsf_bit_for_bit() {
    let dir = scratch("capture");
    let iso = dir.join("disc.iso");
    let dsf = dir.join("track1.dsf");
    let stereo_frames: Vec<Vec<u8>> = (0..10).map(|i| make_frame(i, 2)).collect();
    let mc_frames: Vec<Vec<u8>> = (0..4).map(|i| make_frame(i, 6)).collect();
    let stereo_tracks = [
        TrackDef { start: 0, duration: 4, title: "One", performer: "Artist" },
        TrackDef { start: 4, duration: 6, title: "Two", performer: "Artist" },
    ];
    let mc_tracks = [TrackDef { start: 0, duration: 4, title: "MC1", performer: "Artist" }];
    std::fs::write(
        &iso,
        build_synthetic_iso("Artist", &stereo_tracks, &stereo_frames, Some(&mc_tracks), Some(&mc_frames)),
    )
    .unwrap();

    // Write Track 1's exact DSD64 bytes to a DSF file to verify path parity.
    let ref_t1 = reference_scarletbook_dsd(&iso, Slot::TwoChannel, 1);
    let ref_t2 = reference_scarletbook_dsd(&iso, Slot::TwoChannel, 2);
    let ref_mc = reference_scarletbook_dsd(&iso, Slot::Multichannel, 1);
    let planar_t1 = deinterleave(&ref_t1, 2);
    write_dsf(&dsf, &planar_t1);

    let stereo = sacd::list_tracks(&iso, SacdArea::Stereo).unwrap();
    let mc = sacd::list_tracks(&iso, SacdArea::Multichannel).unwrap();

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

    for fmt in formats {
        // Stereo Track 1: ISO capture matches scarletbook extraction and DSF capture bit for bit.
        let (iso_info, mut iso_stream) = source::open_dsd(&stereo[0].path).unwrap();
        let (dsf_info, mut dsf_stream) = source::open_dsd(&dsf).unwrap();
        assert!(!iso_info.converted);
        assert!(!dsf_info.converted);
        assert_eq!(iso_info.encoding, dsf_info.encoding);
        assert_eq!(iso_info.rate, dsf_info.rate);
        assert_eq!(iso_info.frames, dsf_info.frames);

        let mut iso_cap = Capture::default();
        let mut dsf_cap = Capture::default();
        let mut iso_phase = DopPhase::start();
        let mut dsf_phase = DopPhase::start();
        let iso_bytes = source::pack_dsd(iso_stream.as_mut(), fmt, &mut iso_phase, &mut iso_cap).unwrap();
        let dsf_bytes = source::pack_dsd(dsf_stream.as_mut(), fmt, &mut dsf_phase, &mut dsf_cap).unwrap();
        assert_eq!(iso_bytes, dsf_bytes, "{fmt:?}");
        assert_eq!(iso_cap.as_bytes(), dsf_cap.as_bytes(), "{fmt:?} ISO vs DSF capture mismatch");

        let unpacked =
            dsd::unpack(fmt, BitOrder::MsbFirst, 2, iso_cap.as_bytes(), &mut DopPhase::start()).unwrap();
        assert_eq!(unpacked, planar_t1, "{fmt:?} ISO capture vs scarletbook mismatch");

        // Multichannel (6 ch): capture matches scarletbook extraction bit for bit.
        let (mc_info, mut mc_stream) = source::open_dsd(&mc[0].path).unwrap();
        assert!(!mc_info.converted);
        assert_eq!(mc_info.channels, 6);
        let mut mc_cap = Capture::default();
        source::pack_dsd(mc_stream.as_mut(), fmt, &mut DopPhase::start(), &mut mc_cap).unwrap();
        let mc_unpacked =
            dsd::unpack(fmt, BitOrder::MsbFirst, 6, mc_cap.as_bytes(), &mut DopPhase::start()).unwrap();
        assert_eq!(mc_unpacked, deinterleave(&ref_mc, 6), "{fmt:?} multichannel capture mismatch");
    }

    // Gapless raw DSD/DoP across contiguous tracks leaks zero neighbour bytes.
    let mut joined_cap = Capture::default();
    let mut phase = DopPhase::start();
    for tr in &stereo {
        let (_, mut s) = source::open_dsd(&tr.path).unwrap();
        source::pack_dsd(s.as_mut(), DsdFormat::Dop, &mut phase, &mut joined_cap).unwrap();
    }
    let mut all_frames = ref_t1;
    all_frames.extend(ref_t2);
    let all_planar = deinterleave(&all_frames, 2);
    let all_refs: Vec<&[u8]> = all_planar.iter().map(Vec::as_slice).collect();
    let mut continuous_wire = Vec::new();
    dsd::pack(DsdFormat::Dop, BitOrder::MsbFirst, &all_refs, &mut DopPhase::start(), &mut continuous_wire)
        .unwrap();
    assert_eq!(joined_cap.as_bytes(), continuous_wire.as_slice(), "DoP across track boundary mismatch");

    // PCM fallback path is also byte-identical between ISO and DSF for the same standalone track
    // (on a multi-track disc, contiguous Track 1 additionally borrows Track 2's first frame as
    // its right FIR neighbour for gapless continuity; a single-track disc has neither neighbour).
    let single_iso = dir.join("single.iso");
    let single_track = [TrackDef { start: 0, duration: 4, title: "Solo", performer: "Artist" }];
    std::fs::write(
        &single_iso,
        build_synthetic_iso("Artist", &single_track, &stereo_frames[..4], None, None),
    )
    .unwrap();
    let single_listed = sacd::list_tracks(&single_iso, SacdArea::Stereo).unwrap();
    let mut iso_src = source::open(&single_listed[0].path).unwrap();
    let mut dsf_src = source::open(&dsf).unwrap();
    let mut iso_pcm = Vec::new();
    let mut dsf_pcm = Vec::new();
    while iso_src.read(&mut iso_pcm).unwrap() > 0 {}
    while dsf_src.read(&mut dsf_pcm).unwrap() > 0 {}
    assert_eq!(iso_pcm, dsf_pcm, "PCM fallback ISO vs DSF mismatch");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sacd_gapless_tracks_match_continuous_conversion_and_seek() {
    let dir = scratch("gapless");
    let iso = dir.join("live.iso");
    let stereo_frames: Vec<Vec<u8>> = (0..12).map(|i| make_frame(i, 2)).collect();
    let tracks = [
        TrackDef { start: 0, duration: 5, title: "Part One", performer: "Band" },
        TrackDef { start: 5, duration: 7, title: "Part Two", performer: "Band" },
    ];
    std::fs::write(&iso, build_synthetic_iso("Band", &tracks, &stereo_frames, None, None)).unwrap();

    // Reference: convert all 12 frames in one continuous run.
    let mut conv = Converter::new(PcmConfig::new(PcmRate::Hz88200, Cutoff::Standard, 2)).unwrap();
    let mut ref_i32 = vec![0i32; 12 * PCM_PER_SACD_FRAME * 2];
    let refs: Vec<&[u8]> = stereo_frames.iter().map(Vec::as_slice).collect();
    conv.convert(Run::new(&refs[..]), PcmOut::I32(&mut ref_i32), None).unwrap();
    let ref_pcm: Vec<f32> = ref_i32.iter().map(|&v| v as f32 / 8_388_608.0).collect();

    // Play Track 1 and Track 2 separately via source::open and concatenate.
    let listed = sacd::list_tracks(&iso, SacdArea::Stereo).unwrap();
    let mut s1 = source::open(&listed[0].path).unwrap();
    let mut s2 = source::open(&listed[1].path).unwrap();
    assert_eq!(s1.info().container, Container::SacdIso);
    assert_eq!(s1.info().encoding, Encoding::Dsd { rate: 2_822_400 });
    assert!(s1.info().converted);
    assert_eq!(s1.info().title, "Part One");
    assert_eq!(s1.info().artist.as_deref(), Some("Band"));

    let mut joined = Vec::new();
    while s1.read(&mut joined).unwrap() > 0 {}
    assert_eq!(joined.len(), 5 * PCM_PER_SACD_FRAME * 2);
    while s2.read(&mut joined).unwrap() > 0 {}
    assert_eq!(joined.len(), ref_pcm.len());
    assert_eq!(joined, ref_pcm, "track boundary must be bit-identical to continuous conversion");

    // Seek inside Track 2 (sub-frame target) and compare to continuous reference.
    let target = (2 * PCM_PER_SACD_FRAME + 300) as u64;
    let landed = s2.seek(target).unwrap();
    assert_eq!(landed, target);
    let mut after = Vec::new();
    while s2.read(&mut after).unwrap() > 0 {}
    let ref_start = (5 * PCM_PER_SACD_FRAME + target as usize) * 2;
    assert_eq!(after, ref_pcm[ref_start..], "post-seek PCM must match continuous conversion");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sacd_player_expands_tracks_and_supports_multichannel_area() {
    let dir = scratch("player");
    let iso = dir.join("hybrid.iso");
    let stereo_frames: Vec<Vec<u8>> = (0..6).map(|i| make_frame(i, 2)).collect();
    let mc_frames: Vec<Vec<u8>> = (0..4).map(|i| make_frame(i, 6)).collect();
    let stereo_tracks = [
        TrackDef { start: 0, duration: 3, title: "S1", performer: "Artist" },
        TrackDef { start: 3, duration: 3, title: "S2", performer: "Artist" },
    ];
    let mc_tracks = [TrackDef { start: 0, duration: 4, title: "MC1", performer: "Artist" }];
    std::fs::write(
        &iso,
        build_synthetic_iso("Artist", &stereo_tracks, &stereo_frames, Some(&mc_tracks), Some(&mc_frames)),
    )
    .unwrap();

    // Default stereo area.
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![iso.clone()])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    let state = player.state();
    assert_eq!(state.queue.len(), 2);
    assert_eq!(state.queue_meta.get(&state.queue[0]).map(|m| m.title.as_str()), Some("S1"));
    assert_eq!(state.queue_meta.get(&state.queue[1]).map(|m| m.title.as_str()), Some("S2"));
    assert_eq!(state.queue_meta.get(&state.queue[0]).and_then(|m| m.artist.as_deref()), Some("Artist"));

    // Multichannel area selectable via command.
    player.send(Command::SetSacdArea(SacdArea::Multichannel)).unwrap();
    player.send(Command::Open(vec![iso])).unwrap();
    let seen_mc = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen_mc.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen_mc:?}");
    assert!(seen_mc.iter().any(|e| matches!(
        e,
        Event::State(s) if s.track.as_ref().is_some_and(|t| t.title == "MC1" && t.channels == 6)
    )));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn non_sacd_iso_is_refused_politely() {
    let dir = scratch("refuse");
    let iso = dir.join("data.iso");
    // Write a fake ISO-9660-like image with CD001 signature and no SACDMTOC.
    let mut data = vec![0u8; 600 * S];
    put(&mut data, 16 * S, b"\x01CD001\x01");
    std::fs::write(&iso, data).unwrap();

    let list_err = sacd::list_tracks(&iso, SacdArea::Stereo).unwrap_err().to_string();
    assert!(list_err.contains("SACD"), "{list_err}");

    let open_err = source::open(&iso).unwrap_err().to_string();
    assert!(open_err.contains("SACD"), "{open_err}");

    // Empty and tiny files are also refused cleanly.
    let empty = dir.join("empty.iso");
    std::fs::write(&empty, []).unwrap();
    assert!(sacd::list_tracks(&empty, SacdArea::Stereo).is_err());

    // Player emits TrackFailed and ends cleanly without crashing or hanging.
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![iso.clone()])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(seen.iter().any(|e| matches!(e, Event::TrackFailed { path, .. } if *path == iso)));
    let _ = std::fs::remove_dir_all(dir);
}
