//! What "file info" shows, in every front end: what a file holds, and for the track that
//! plays, what happens to its samples on the way to the output.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{Delivery, Encoding, Result, State, TrackInfo, find, probe};

/// A file's facts as text, ready to show.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileInfo {
    /// `Artist - Title`, or the title alone.
    pub heading: String,
    /// The file.
    pub path: PathBuf,
    /// Label and value, in the order to show them.
    pub rows: Vec<(&'static str, String)>,
}

impl FileInfo {
    /// What `track` holds.
    pub fn of(track: &TrackInfo) -> FileInfo {
        let mut rows = vec![
            ("Format", track.container.to_string()),
            ("Audio", audio(track)),
            ("Channels", channels(track.channels)),
        ];
        if let Some(bps) = track.bit_rate_bps {
            rows.push(("Bit rate", format!("{} kbps uncompressed", bps / 1000)));
        }
        rows.push(("Length", clock(track.duration())));
        FileInfo {
            heading: find::titled(&track.title, track.artist.as_deref()),
            path: track.path.clone(),
            rows,
        }
    }

    /// What the file at `path` holds. Opens the file, so call it where waiting for a slow
    /// disk is fine, and not on the thread that draws.
    ///
    /// # Errors
    ///
    /// When the file can't be opened or its format isn't supported.
    pub fn read(path: &Path) -> Result<FileInfo> {
        probe(path).map(|t| FileInfo::of(&t))
    }

    /// The track playing or paused: what it holds and how it reaches the output. `None` when
    /// nothing is open.
    pub fn playing(state: &State) -> Option<FileInfo> {
        let track = state.track.as_ref()?;
        let mut info = FileInfo::of(track);
        if let Some(out) = &state.output {
            info.rows.push(("Output", format!("{}: {}", out.device, out.describe())));
        }
        if let Some(path) = signal_path(state, track) {
            info.rows.push(("Signal path", path));
        }
        if state.bit_perfect {
            info.rows.push(("Bit-perfect mode", "on".to_owned()));
        }
        Some(info)
    }
}

/// `DSD64, 2.8224 MHz, 1 bit` or `PCM, 96 kHz, 24 bit`.
fn audio(track: &TrackInfo) -> String {
    let mut s = match track.encoding {
        Encoding::Dsd { rate } => format!("DSD{}, {} MHz", rate / 44_100, f64::from(rate) / 1e6),
        Encoding::Pcm { rate } => format!("PCM, {} kHz", f64::from(rate) / 1e3),
        // Kinds of audio added to the engine later.
        _ => return track.describe(),
    };
    if let Some(bits) = track.bit_depth {
        s.push_str(&format!(", {bits} bit"));
    }
    s
}

fn channels(n: u16) -> String {
    match n {
        1 => "1 (mono)".to_owned(),
        2 => "2 (stereo)".to_owned(),
        n => n.to_string(),
    }
}

/// What dsdamp does to the samples, when that is known. It speaks for dsdamp alone: the output
/// and the operating system may change them too, so this never says playback is bit-perfect.
///
/// `None` when nothing is reported. A network output may convert the track without saying so
/// here, and its format is in the output row.
fn signal_path(state: &State, track: &TrackInfo) -> Option<String> {
    let out = state.output.as_ref()?;
    if out.delivery == Delivery::Dsd {
        return Some("native DSD".to_owned());
    }
    let mut steps = Vec::new();
    if track.converted {
        steps.push("converted from DSD to PCM".to_owned());
    }
    if out.resampled_from.is_some() {
        steps.push("resampled".to_owned());
    }
    if state.gain_applied {
        let eq = &state.equalizer;
        let equalized = eq.on && (eq.preamp_db != 0.0 || eq.bands_db.iter().any(|b| *b != 0.0));
        let dsp = equalized || !steps.is_empty();
        if equalized {
            steps.push("equalizer".to_owned());
        }
        if !state.fixed_volume && state.volume_db < 0.0 {
            steps.push(format!("volume {:.1} dB", state.volume_db));
        }
        if !state.fixed_volume && state.balance != 0.0 {
            steps.push("balance".to_owned());
        }
        if dsp && state.headroom_db < 0.0 {
            steps.push(format!("headroom {:.1} dB", state.headroom_db));
        }
        if state.muted {
            steps.push("muted".to_owned());
        }
        if steps.is_empty() {
            steps.push("not changed by dsdamp".to_owned());
        }
    }
    (!steps.is_empty()).then(|| steps.join(", "))
}

/// `m:ss`, or `h:mm:ss` from an hour.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::FileInfo;
    use crate::{Delivery, OutputInfo, State, probe};

    /// One second of silent 44.1 kHz, 16-bit stereo.
    fn wav(dir: &Path) -> std::path::PathBuf {
        let data = 44_100u32 * 4;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&44_100u32.to_le_bytes());
        b.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data.to_le_bytes());
        b.resize(b.len() + data as usize, 0);
        let path = dir.join("tone.wav");
        std::fs::write(&path, b).unwrap();
        path
    }

    fn row<'a>(info: &'a FileInfo, label: &str) -> Option<&'a str> {
        info.rows.iter().find(|(l, _)| *l == label).map(|(_, v)| v.as_str())
    }

    #[test]
    fn a_file_and_the_playing_track_are_described() {
        let dir = std::env::temp_dir().join(format!("dsdamp-info-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = wav(&dir);
        let info = FileInfo::read(&path).unwrap();
        assert_eq!(info.heading, "tone");
        assert_eq!(row(&info, "Format"), Some("WAV"));
        assert_eq!(row(&info, "Audio"), Some("PCM, 44.1 kHz, 16 bit"));
        assert_eq!(row(&info, "Channels"), Some("2 (stereo)"));
        assert_eq!(row(&info, "Bit rate"), Some("1411 kbps uncompressed"));
        assert_eq!(row(&info, "Length"), Some("0:01"));
        assert_eq!(row(&info, "Signal path"), None);
        assert!(FileInfo::read(&dir.join("absent.wav")).is_err());

        let mut state = State::default();
        assert_eq!(FileInfo::playing(&state), None);
        state.track = Some(probe(&path).unwrap());
        let mut out = OutputInfo::new("Speakers", "PCM 44.1 kHz, 2 ch");
        state.output = Some(out.clone());
        let path_of = |state: &State| {
            let info = FileInfo::playing(state).unwrap();
            row(&info, "Signal path").map(str::to_owned)
        };
        assert_eq!(path_of(&state).as_deref(), Some("not changed by dsdamp"));

        // Headroom applies only where samples are processed anyway.
        state.headroom_db = -3.0;
        assert_eq!(path_of(&state).as_deref(), Some("not changed by dsdamp"));
        state.volume_db = -6.0;
        out.resampled_from = Some(48_000);
        state.output = Some(out.clone());
        assert_eq!(path_of(&state).as_deref(), Some("resampled, volume -6.0 dB, headroom -3.0 dB"));

        // A network speaker has its own volume and may convert without saying so here.
        state.gain_applied = false;
        out.resampled_from = None;
        state.output = Some(out.clone());
        assert_eq!(path_of(&state), None);

        out.delivery = Delivery::Dsd;
        state.output = Some(out);
        assert_eq!(path_of(&state).as_deref(), Some("native DSD"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
