//! Untrusted DSD channel bytes through the frame packers.
//! A buffer the packer accepts must unpack back to the same bytes, and a split DoP stream
//! must match the one-shot pack. A length the packer rejects is an error, not a panic.
#![no_main]

use dsdamp_sink::dsd::{BitOrder, DSF_BLOCK, DopPhase, DsdFormat, pack, split_dsf_blocks, unpack};
use libfuzzer_sys::fuzz_target;

fn format_of(byte: u8) -> DsdFormat {
    match byte % 8 {
        0 => DsdFormat::U8,
        1 => DsdFormat::U16Le,
        2 => DsdFormat::U16Be,
        3 => DsdFormat::U32Le,
        4 => DsdFormat::U32Be,
        5 => DsdFormat::AsioLsb1,
        6 => DsdFormat::AsioMsb1,
        _ => DsdFormat::Dop,
    }
}

fn round_trip(format: DsdFormat, order: BitOrder, planar: &[&[u8]]) {
    let mut out = Vec::new();
    pack(format, order, planar, &mut DopPhase::start(), &mut out)
        .expect("a whole number of containers packs");
    let back =
        unpack(format, order, planar.len(), &out, &mut DopPhase::start()).expect("packed bytes unpack");
    assert_eq!(back.len(), planar.len());
    for (got, want) in back.iter().zip(planar.iter()) {
        assert_eq!(got.as_slice(), *want);
    }
    if format == DsdFormat::Dop && planar[0].len() >= format.sample_bytes() * 2 {
        let cut = format.sample_bytes();
        let head: Vec<&[u8]> = planar.iter().map(|channel| &channel[..cut]).collect();
        let tail: Vec<&[u8]> = planar.iter().map(|channel| &channel[cut..]).collect();
        let mut split = Vec::new();
        let mut phase = DopPhase::start();
        pack(format, order, &head, &mut phase, &mut split).expect("the first DoP frame packs");
        pack(format, order, &tail, &mut phase, &mut split).expect("the rest of the DoP stream packs");
        assert_eq!(split, out);
    }
}

fn dsf_round_trip(payload: &[u8], channels: usize) {
    let Ok(planar) = split_dsf_blocks(payload, channels) else {
        return;
    };
    let per = planar[0].len();
    let mut image = Vec::with_capacity(payload.len());
    let mut at = 0;
    while at < per {
        let n = (per - at).min(DSF_BLOCK);
        for channel in &planar {
            image.extend_from_slice(&channel[at..at + n]);
        }
        at += n;
    }
    assert_eq!(image, payload);
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 {
        return;
    }
    let channels = usize::from(data[0] % 8) + 1;
    let format = format_of(data[1]);
    let order = if data[2] & 1 == 0 { BitOrder::MsbFirst } else { BitOrder::LsbFirst };
    let mut payload = &data[3..];
    if payload.len() > 2048 {
        payload = &payload[..2048];
    }
    let _ = pack(format, order, &[&payload], &mut DopPhase::start(), &mut Vec::new());
    let _ = unpack(format, order, channels, payload, &mut DopPhase::start());
    dsf_round_trip(payload, channels);

    let width = channels * format.sample_bytes();
    let usable = payload.len() - payload.len() % width;
    let payload = &payload[..usable];
    let per = usable / channels;
    let planar: Vec<&[u8]> = (0..channels).map(|index| &payload[index * per..(index + 1) * per]).collect();
    round_trip(format, order, &planar);
});
