//! Frames, their limits, and the decision for every command.

use super::*;

fn roundtrip(frame: &Frame) {
    let mut buf = Vec::new();
    encode(frame, &mut buf).unwrap();
    let got = Decoder::new().push(&buf).unwrap();
    assert_eq!(got, vec![frame.clone()]);
    if buf.len() > 3 {
        let mut split = Decoder::new();
        assert!(split.push(&buf[..3]).unwrap().is_empty());
        assert_eq!(split.push(&buf[3..]).unwrap(), vec![frame.clone()]);
    }
}

#[test]
fn commands_and_state_roundtrip() {
    roundtrip(&Frame::Hello { api: 2, token: None });
    roundtrip(&Frame::Hello { api: 2, token: Some("ab".repeat(32)) });
    roundtrip(&Frame::Challenge);
    roundtrip(&Frame::Pair { code: "135790".to_owned() });
    roundtrip(&Frame::Cmd { cmd: WireCmd::SetVolume { db: -12.0 } });
    roundtrip(&Frame::Cmd { cmd: WireCmd::Open { paths: vec!["a.flac".to_owned()] } });
    roundtrip(&Frame::Bye);
}

#[test]
fn a_long_header_is_rejected_without_reading_a_body() {
    let mut buf = Vec::new();
    buf.extend_from_slice(&u32::MAX.to_le_bytes());
    let err = Decoder::new().push(&buf).unwrap_err();
    assert!(matches!(err, Error::TooLarge));
}

#[test]
fn junk_json_is_malformed() {
    let body = b"{\"op\":\"nope\"}";
    let mut buf = Vec::new();
    buf.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    buf.extend_from_slice(body);
    assert!(matches!(Decoder::new().push(&buf).unwrap_err(), Error::Malformed));
}

#[test]
fn an_empty_length_is_rejected() {
    assert!(matches!(Decoder::new().push(&[0, 0, 0, 0]).unwrap_err(), Error::TooLarge));
}

#[test]
fn volume_and_repeat_become_commands() {
    let cmd = to_command(WireCmd::SetVolume { db: -6.5 }).unwrap();
    assert_eq!(cmd, Command::SetVolume(-6.5));
    let cmd = to_command(WireCmd::SetRepeat { mode: "all".to_owned() }).unwrap();
    assert_eq!(cmd, Command::SetRepeat(Repeat::All));
    assert!(to_command(WireCmd::SetRepeat { mode: "nope".to_owned() }).is_err());
    assert!(to_command(WireCmd::Open { paths: vec![String::new()] }).is_err());
    assert!(to_command(WireCmd::SetEqBand { band: 99, db: 0.0 }).is_err());
}

/// Commands this transport refuses on purpose, by [`Command::NAMES`]. `from_command` answers
/// [`Error::Unsupported`] for them.
const NOT_CARRIED: &[&str] = &["load_queue", "load_sound", "switch_output"];

/// One of each command the transport carries, with every value in range.
fn carried() -> Vec<Command> {
    vec![
        Command::Open(vec!["a.flac".into(), "b/c.dsf".into()]),
        Command::Play,
        Command::Pause,
        Command::TogglePause,
        Command::Stop,
        Command::Next,
        Command::Previous,
        Command::Seek(Duration::from_millis(1_234)),
        Command::PlayIndex(3),
        Command::Enqueue(vec!["d.wav".into()]),
        Command::Remove(vec![0, 2]),
        Command::Move { from: 1, to: 4 },
        Command::SetVolume(-6.5),
        Command::SetBalance(0.25),
        Command::SetMute(true),
        Command::SetShuffle(true),
        Command::ToggleShuffle,
        Command::SetRepeat(Repeat::One),
        Command::CycleRepeat,
        Command::SetEqEnabled(true),
        Command::SetPreamp(-3.0),
        Command::SetEqBand { band: 9, db: 4.5 },
        Command::SetEqPreset(Preset::Jazz),
        Command::SetBitPerfect(true),
        Command::SetHeadroom(-3.0),
        Command::SetFixedVolume(true),
        Command::SetPeakGuard(true),
        Command::SetSacdArea(SacdArea::Multichannel),
    ]
}

#[test]
fn every_command_has_a_wire_decision() {
    let samples = carried();
    for name in Command::NAMES {
        let is_carried = samples.iter().any(|c| c.name() == *name);
        assert!(
            is_carried != NOT_CARRIED.contains(name),
            "`{name}` needs one decision: carry it in from_command and to_command and add a sample to \
             carried(), or list it in NOT_CARRIED"
        );
    }
    for command in samples {
        let wire = from_command(command.clone()).unwrap();
        let frame = Frame::Cmd { cmd: wire.clone() };
        roundtrip(&frame);
        // The name on the wire is the command's own name.
        let json = serde_json::to_value(&frame).unwrap();
        assert_eq!(json["cmd"]["do"], command.name());
        assert_eq!(to_command(wire).unwrap(), command);
    }
}

fn decode_json(body: &str) -> Result<Vec<Frame>> {
    let mut buf = u32::try_from(body.len()).unwrap().to_le_bytes().to_vec();
    buf.extend_from_slice(body.as_bytes());
    Decoder::new().push(&buf)
}

#[test]
fn version_3_values_are_checked() {
    let headroom = |db| to_command(WireCmd::SetHeadroom { db });
    assert_eq!(headroom(-40.0).unwrap(), Command::SetHeadroom(HEADROOM_MIN_DB));
    assert_eq!(headroom(6.0).unwrap(), Command::SetHeadroom(0.0));
    assert!(headroom(f32::NAN).is_err());
    assert!(headroom(f32::NEG_INFINITY).is_err());
    for area in ["", "Stereo", "quad"] {
        assert!(to_command(WireCmd::SetSacdArea { area: area.to_owned() }).is_err(), "{area}");
    }
    for body in [
        r#"{"op":"cmd","cmd":{"do":"set_headroom","db":-1e300}}"#,
        r#"{"op":"cmd","cmd":{"do":"set_volume","db":1e300}}"#,
        r#"{"op":"cmd","cmd":{"do":"set_headroom","db":null}}"#,
        r#"{"op":"cmd","cmd":{"do":"set_headroom"}}"#,
        r#"{"op":"cmd","cmd":{"do":"set_bit_perfect","on":1}}"#,
        r#"{"op":"cmd","cmd":{"do":"set_bit_perfect","on":true,"also":1}}"#,
        r#"{"op":"cmd","cmd":{"do":"set_sacd_area","area":2}}"#,
        r#"{"op":"cmd","cmd":{"do":"set_output","name":"x"}}"#,
    ] {
        assert!(matches!(decode_json(body), Err(Error::Malformed)), "{body}");
    }
}

fn detailed_state() -> State {
    let mut state = State::default();
    state.queue = vec!["disc.iso#1".into(), "b.flac".into()];
    state.queue_meta.insert(
        "disc.iso#1".into(),
        crate::QueueMeta::new("One", Some("Someone".to_owned()), Duration::from_secs(61)),
    );
    state.bit_perfect = true;
    state.headroom_db = -3.0;
    state.fixed_volume = true;
    state.peak_guard = true;
    state.sacd_area = SacdArea::Multichannel;
    state.feed.mount = crate::MountKind::Nfs;
    state.feed.stalls = 2;
    state.feed.stall_wait = Duration::from_millis(40);
    let mut output = crate::OutputInfo::new("DAC", "PCM 48 kHz, 2 ch");
    output.mixer = crate::MixerResampling::Known { rate: 48_000 };
    output.resampled_from = Some(44_100);
    state.output = Some(output);
    state
}

#[test]
fn the_details_carry_version_3_and_roundtrip() {
    let mut guard = PeakGuardReport::default();
    guard.active = true;
    guard.limited_frames = 9;
    guard.max_reduction_db = 2.5;
    guard.true_peak_db = Some(f32::INFINITY);
    let snapshot = Snapshot::detailed(&detailed_state(), 7, &guard);
    let details = snapshot.details.clone().unwrap();
    assert_eq!(details.api, crate::API_VERSION);
    assert!(details.bit_perfect && details.fixed_volume);
    assert_eq!(details.headroom_db, -3.0);
    assert_eq!(details.sacd_area, "multichannel");
    assert_eq!(details.clipped_samples, 7);
    assert!(details.peak_guard && details.guard.active);
    assert_eq!((details.guard.limited_frames, details.guard.max_reduction_db), (9, 2.5));
    assert_eq!(details.guard.true_peak_db, None);
    assert_eq!(
        (details.feed.mount.as_str(), details.feed.stalls, details.feed.stall_wait_ms),
        ("nfs", 2, 40)
    );
    let output = details.output.unwrap();
    assert_eq!(
        (output.mixer.as_str(), output.mixer_rate, output.resampled_from),
        ("known", Some(48_000), Some(44_100))
    );
    assert_eq!(details.queue_meta.len(), 1);
    assert_eq!((details.queue_meta[0].index, details.queue_meta[0].title.as_str()), (0, "One"));
    roundtrip(&Frame::State { state: snapshot.clone() });
    roundtrip(&Frame::Event { event: Notice::State { state: snapshot } });
    roundtrip(&Frame::Details);
}

/// A peer released before the details rejects a state with a field it does not know.
#[test]
fn a_state_without_details_has_the_fields_it_always_had() {
    let json = serde_json::to_value(Snapshot::from_state(&detailed_state())).unwrap();
    let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut known = [
        "status",
        "queue",
        "queue_total",
        "index",
        "title",
        "position_ms",
        "volume_db",
        "balance",
        "muted",
        "shuffle",
        "repeat",
        "gain_applied",
        "renderer",
        "equalizer_on",
        "preamp_db",
        "bands_db",
    ];
    known.sort_unstable();
    assert_eq!(keys, known);
}

/// A later version may add fields to the details, or leave some out.
#[test]
fn details_from_another_version_are_read() {
    let mut json =
        serde_json::to_value(Snapshot::detailed(&detailed_state(), 0, &PeakGuardReport::default())).unwrap();
    let details = json["details"].as_object_mut().unwrap();
    details.remove("feed");
    details.insert("later".to_owned(), serde_json::json!({"x": [1, 2]}));
    let read: Snapshot = serde_json::from_value(json).unwrap();
    let details = read.details.unwrap();
    assert!(details.bit_perfect);
    assert_eq!(details.feed, super::super::Feed::default());
}

#[test]
fn a_queue_of_long_paths_still_fits_in_a_frame() {
    let mut state = State::default();
    for i in 0..300 {
        // Control characters take six bytes each in JSON.
        let path = std::path::PathBuf::from(format!("{i}{}", "\u{1}".repeat(200)));
        let text = "\u{2}".repeat(2_000);
        state
            .queue_meta
            .insert(path.clone(), crate::QueueMeta::new(&*text, Some(text.clone()), Duration::ZERO));
        state.queue.push(path);
    }
    state.queue.extend((0..300).map(|_| "\u{3}".repeat(9_000).into()));
    state.renderer = "\u{4}".repeat(9_000);
    let mut output = crate::OutputInfo::new("\u{5}".repeat(9_000), "\"".repeat(9_000));
    output.rate = Some(u32::MAX);
    state.output = Some(output);
    let snapshot = Snapshot::detailed(&state, u64::MAX, &PeakGuardReport::default());
    assert_eq!(snapshot.queue_total, 600);
    assert!(!snapshot.queue.is_empty() && snapshot.queue.len() < MAX_QUEUE);
    assert!(!snapshot.details.as_ref().unwrap().queue_meta.is_empty());
    let mut buf = Vec::new();
    encode(&Frame::Event { event: Notice::State { state: snapshot } }, &mut buf).unwrap();
}
