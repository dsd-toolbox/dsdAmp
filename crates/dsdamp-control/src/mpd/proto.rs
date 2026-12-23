//! Line splitting and command parsing for the MPD subset. No sockets.

use std::collections::VecDeque;

/// Longest command line, in bytes, not counting the newline.
pub const MAX_LINE: usize = 4_096;
/// Complete lines held when a peer sends them faster than they are read.
const MAX_QUEUED: usize = 256;
/// Commands in one `command_list`.
pub const MAX_LIST: usize = 64;
/// Queue entries or directory entries in one reply.
pub const MAX_ENTRIES: usize = 1_024;

const COMMANDS: &[&str] = &[
    "add",
    "clear",
    "command_list_begin",
    "command_list_end",
    "command_list_ok_begin",
    "commands",
    "currentsong",
    "idle",
    "lsinfo",
    "next",
    "noidle",
    "pause",
    "ping",
    "play",
    "playlistinfo",
    "previous",
    "random",
    "repeat",
    "seek",
    "seekcur",
    "setvol",
    "single",
    "status",
    "stop",
];

/// One command a client sent.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// No effect.
    Ping,
    /// Player fields.
    Status,
    /// The current queue entry.
    CurrentSong,
    /// One entry, or the whole queue when `pos` is absent.
    PlaylistInfo {
        /// Queue position.
        pos: Option<u64>,
    },
    /// Append a file under the library directory.
    Add {
        /// Path relative to the library directory.
        uri: String,
    },
    /// Remove every queue entry.
    Clear,
    /// Resume, or start this queue position.
    Play {
        /// Queue position. Absent means resume.
        pos: Option<u64>,
    },
    /// Pause, or resume when `on` is false. Absent means pause.
    Pause {
        /// `Some(true)` pauses.
        on: Option<bool>,
    },
    /// Stop.
    Stop,
    /// Next entry.
    Next,
    /// Previous entry.
    Previous,
    /// Seek within one queue entry. Seconds are absolute.
    Seek {
        /// Queue position.
        song: u64,
        /// Seconds from the start of that entry.
        secs: f64,
    },
    /// Seek within the current entry. The text may start with `+` or `-`.
    SeekCur {
        /// The time argument, unchanged.
        spec: String,
    },
    /// Volume, 0 to 100.
    SetVol {
        /// 0 is the floor, 100 is unity.
        vol: u8,
    },
    /// The command names this subset implements.
    Commands,
    /// Repeat on or off.
    Repeat {
        /// `1` is on.
        on: bool,
    },
    /// Shuffle on or off.
    Random {
        /// `1` is on.
        on: bool,
    },
    /// Repeat-one, remembered even while repeat is off.
    Single {
        /// `1` is on.
        on: bool,
    },
    /// One directory level under the library directory.
    LsInfo {
        /// Relative path. Empty is the library root.
        uri: String,
    },
    /// Wait until the player changes. An empty list means any subsystem.
    Idle {
        /// Subsystem names, lower case.
        subsystems: Vec<String>,
    },
    /// Cancel [`Cmd::Idle`].
    NoIdle,
    /// Start a list. `per_command` sends `list_OK` after each command.
    ListBegin {
        /// True for `command_list_ok_begin`.
        per_command: bool,
    },
    /// Run the list.
    ListEnd,
    /// The name is not in this subset.
    Unknown(String),
}

/// A line that is not a command this parser can classify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadArgs {
    /// The command name.
    pub command: String,
}

/// A line, or too many lines, exceeded the cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLong;

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("line too long")
    }
}

impl std::error::Error for TooLong {}

/// Bytes in, complete lines out. A line over [`MAX_LINE`] is an error.
#[derive(Debug, Default)]
pub struct LineDecoder {
    buf: Vec<u8>,
    pending: VecDeque<String>,
}

impl LineDecoder {
    /// An empty decoder.
    pub fn new() -> LineDecoder {
        LineDecoder::default()
    }

    /// Accept `data`. Complete lines become available from [`Self::next_line`].
    pub fn push(&mut self, mut data: &[u8]) -> std::result::Result<(), TooLong> {
        while !data.is_empty() {
            if let Some(i) = data.iter().position(|b| *b == b'\n') {
                let (line, rest) = data.split_at(i);
                if self.buf.len() + line.len() > MAX_LINE {
                    return Err(TooLong);
                }
                self.buf.extend_from_slice(line);
                data = &rest[1..];
                let owned = std::mem::take(&mut self.buf);
                let text = String::from_utf8(owned).map_err(|_| TooLong)?;
                let text = text.strip_suffix('\r').unwrap_or(&text).to_owned();
                if self.pending.len() >= MAX_QUEUED {
                    return Err(TooLong);
                }
                self.pending.push_back(text);
            } else {
                if self.buf.len() + data.len() > MAX_LINE {
                    return Err(TooLong);
                }
                self.buf.extend_from_slice(data);
                break;
            }
        }
        Ok(())
    }

    /// The next complete line, without its newline.
    pub fn next_line(&mut self) -> Option<String> {
        self.pending.pop_front()
    }
}

/// Parse one line. `Ok(None)` is an empty line. `Err` is a known command with bad arguments.
pub fn parse_line(line: &str) -> Result<Option<Cmd>, BadArgs> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let (name, args) = split_name(line);
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
        return Ok(Some(Cmd::Unknown(name)));
    }
    parse_named(&name, args.trim())
}

/// Whether `line` is the first line of an HTTP request (`POST / HTTP/1.1`). A command starts in
/// lower case, so a path such as `HTTP/a.flac` in one is not mistaken for it.
pub(super) fn is_http(line: &str) -> bool {
    line.starts_with(|c: char| c.is_ascii_uppercase())
        && line.trim_end().rsplit(' ').next().is_some_and(|last| last.starts_with("HTTP/"))
}

/// `ACK` line. The command and the message are kept to one line.
pub fn ack(code: u32, index: usize, command: &str, message: &str) -> String {
    let command = token(command);
    let message = one_line(message);
    format!("ACK [{code}@{index}] {{{command}}} {message}\n")
}

/// Body plus the terminating `OK` line. `body` is empty or already ends with a newline.
pub fn finish(body: &str) -> String {
    if body.is_empty() { "OK\n".to_owned() } else { format!("{body}OK\n") }
}

/// The `commands` reply, without the trailing `OK`.
pub fn commands_body() -> String {
    let mut out = String::new();
    for name in COMMANDS {
        push_kv(&mut out, "command", name);
    }
    out
}

/// Fields the `status` reply carries.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusFields {
    /// 0 to 100. 0 when the player is muted.
    pub volume: u8,
    /// Repeat is on.
    pub repeat: bool,
    /// Shuffle is on.
    pub random: bool,
    /// Repeat-one is selected.
    pub single: bool,
    /// Increments when the queue changes.
    pub playlist: u64,
    /// Queue length.
    pub playlistlength: u64,
    /// `play`, `pause` or `stop`.
    pub state: &'static str,
    /// Current position.
    pub song: Option<u64>,
    /// Seconds played.
    pub elapsed: Option<f64>,
    /// Track length in seconds.
    pub duration: Option<f64>,
    /// `rate:bits:channels`, when known.
    pub audio: Option<String>,
    /// Kilobits per second, when known.
    pub bitrate: Option<u64>,
}

/// The `status` reply, without the trailing `OK`.
pub fn format_status(fields: &StatusFields) -> String {
    let mut out = String::new();
    push_kv(&mut out, "volume", &fields.volume.to_string());
    push_kv(&mut out, "repeat", if fields.repeat { "1" } else { "0" });
    push_kv(&mut out, "random", if fields.random { "1" } else { "0" });
    push_kv(&mut out, "single", if fields.single { "1" } else { "0" });
    push_kv(&mut out, "consume", "0");
    push_kv(&mut out, "playlist", &fields.playlist.to_string());
    push_kv(&mut out, "playlistlength", &fields.playlistlength.to_string());
    push_kv(&mut out, "state", fields.state);
    if let Some(song) = fields.song {
        push_kv(&mut out, "song", &song.to_string());
        push_kv(&mut out, "songid", &(song + 1).to_string());
    }
    if let (Some(elapsed), Some(duration)) = (fields.elapsed, fields.duration) {
        let e = elapsed.clamp(0.0, 86_400.0) as u64;
        let d = duration.clamp(0.0, 86_400.0) as u64;
        push_kv(&mut out, "time", &format!("{e}:{d}"));
        push_kv(&mut out, "elapsed", &format_secs(elapsed));
        push_kv(&mut out, "duration", &format_secs(duration));
    }
    if let Some(audio) = &fields.audio {
        push_kv(&mut out, "audio", audio);
    }
    if let Some(bitrate) = fields.bitrate {
        push_kv(&mut out, "bitrate", &bitrate.to_string());
    }
    out
}

/// One queue entry in a `playlistinfo` or `currentsong` reply.
pub fn format_song(file: &str, title: &str, pos: u64, duration: Option<f64>) -> String {
    let mut out = String::new();
    push_kv(&mut out, "file", file);
    push_kv(&mut out, "Title", title);
    push_kv(&mut out, "Pos", &pos.to_string());
    push_kv(&mut out, "Id", &(pos + 1).to_string());
    if let Some(duration) = duration {
        let secs = duration.clamp(0.0, 86_400.0) as u64;
        push_kv(&mut out, "Time", &secs.to_string());
        push_kv(&mut out, "duration", &format_secs(duration));
    }
    out
}

/// A directory or file line for `lsinfo`.
pub fn format_entry(kind: &str, path: &str) -> String {
    let mut out = String::new();
    push_kv(&mut out, kind, path);
    out
}

/// Subsystems this subset reports from `idle`.
pub fn idle_hits(wanted: &[String]) -> Option<String> {
    const OURS: &[&str] = &["mixer", "options", "player", "playlist"];
    let mut out = String::new();
    for name in OURS {
        let asked = wanted.is_empty() || wanted.iter().any(|w| w == name);
        if asked {
            push_kv(&mut out, "changed", name);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Apply a `seekcur` argument to the current position. `None` when the text is not a time.
pub fn apply_seek(spec: &str, current: std::time::Duration) -> Option<std::time::Duration> {
    let spec = spec.trim();
    let relative = spec.starts_with('+') || spec.starts_with('-');
    let value: f64 = spec.parse().ok()?;
    if !value.is_finite() || value.abs() > 86_400.0 {
        return None;
    }
    let target = if relative { current.as_secs_f64() + value } else { value };
    if target < 0.0 {
        return Some(std::time::Duration::ZERO);
    }
    std::time::Duration::try_from_secs_f64(target).ok()
}

/// Map 0..=100 onto the engine's decibel range. 100 is unity, 0 is the floor.
pub fn vol_to_db(vol: u8) -> f32 {
    let vol = u8::min(vol, 100);
    crate::VOLUME_MIN_DB + (f32::from(vol) / 100.0) * (crate::VOLUME_MAX_DB - crate::VOLUME_MIN_DB)
}

/// Map the engine's decibels onto 0..=100.
pub fn db_to_vol(db: f32) -> u8 {
    let span = crate::VOLUME_MAX_DB - crate::VOLUME_MIN_DB;
    if span <= f32::EPSILON {
        return 100;
    }
    let t = (db.clamp(crate::VOLUME_MIN_DB, crate::VOLUME_MAX_DB) - crate::VOLUME_MIN_DB) / span;
    (t * 100.0).round().clamp(0.0, 100.0) as u8
}

fn parse_named(name: &str, args: &str) -> Result<Option<Cmd>, BadArgs> {
    let bad = || BadArgs { command: name.to_owned() };
    let cmd = match name {
        "ping" if args.is_empty() => Cmd::Ping,
        "status" if args.is_empty() => Cmd::Status,
        "currentsong" if args.is_empty() => Cmd::CurrentSong,
        "clear" if args.is_empty() => Cmd::Clear,
        "next" if args.is_empty() => Cmd::Next,
        "previous" if args.is_empty() => Cmd::Previous,
        "stop" if args.is_empty() => Cmd::Stop,
        "commands" if args.is_empty() => Cmd::Commands,
        "noidle" if args.is_empty() => Cmd::NoIdle,
        "command_list_begin" if args.is_empty() => Cmd::ListBegin { per_command: false },
        "command_list_ok_begin" if args.is_empty() => Cmd::ListBegin { per_command: true },
        "command_list_end" if args.is_empty() => Cmd::ListEnd,
        "play" => Cmd::Play { pos: optional_u64(args).ok_or_else(bad)? },
        "pause" => Cmd::Pause { on: optional_bool(args).ok_or_else(bad)? },
        "playlistinfo" => Cmd::PlaylistInfo { pos: optional_u64(args).ok_or_else(bad)? },
        "setvol" => Cmd::SetVol { vol: required_vol(args).ok_or_else(bad)? },
        "repeat" => Cmd::Repeat { on: required_bool(args).ok_or_else(bad)? },
        "random" => Cmd::Random { on: required_bool(args).ok_or_else(bad)? },
        "single" => Cmd::Single { on: required_bool(args).ok_or_else(bad)? },
        "add" => Cmd::Add { uri: required_text(args).ok_or_else(bad)? },
        "lsinfo" => Cmd::LsInfo { uri: args_text(args) },
        "seekcur" => Cmd::SeekCur { spec: required_text(args).ok_or_else(bad)? },
        "seek" => {
            let mut parts = args.split_whitespace();
            let song = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
            let secs = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
            if parts.next().is_some() || !secs_ok(secs) {
                return Err(bad());
            }
            Cmd::Seek { song, secs }
        }
        "idle" => Cmd::Idle { subsystems: subsystems(args).ok_or_else(bad)? },
        _ if COMMANDS.contains(&name) => return Err(bad()),
        _ => Cmd::Unknown(name.to_owned()),
    };
    Ok(Some(cmd))
}

fn split_name(line: &str) -> (String, &str) {
    let mut parts = line.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("").to_owned();
    let args = parts.next().unwrap_or("");
    (name, args)
}

fn optional_u64(args: &str) -> Option<Option<u64>> {
    if args.is_empty() {
        return Some(None);
    }
    let mut parts = args.split_whitespace();
    let n = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Some(n))
}

fn optional_bool(args: &str) -> Option<Option<bool>> {
    if args.is_empty() {
        return Some(None);
    }
    required_bool(args).map(Some)
}

fn required_bool(args: &str) -> Option<bool> {
    match args {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn required_vol(args: &str) -> Option<u8> {
    let n: u16 = args.parse().ok()?;
    if args.split_whitespace().nth(1).is_some() || n > 100 {
        return None;
    }
    u8::try_from(n).ok()
}

fn required_text(args: &str) -> Option<String> {
    let text = unquote(args);
    if text.is_empty() || text.len() > MAX_LINE { None } else { Some(text) }
}

fn args_text(args: &str) -> String {
    unquote(args)
}

fn unquote(args: &str) -> String {
    let t = args.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

fn subsystems(args: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in args.split_whitespace() {
        if out.len() >= 16 || part.len() > 32 || !part.bytes().all(|b| b.is_ascii_lowercase()) {
            return None;
        }
        out.push(part.to_owned());
    }
    Some(out)
}

fn secs_ok(secs: f64) -> bool {
    secs.is_finite() && (0.0..86_400.0).contains(&secs)
}

fn token(name: &str) -> String {
    let t: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect();
    if t.is_empty() { "unknown".to_owned() } else { t }
}

fn one_line(message: &str) -> String {
    message.chars().filter(|c| *c != '\n' && *c != '\r').take(200).collect()
}

fn push_kv(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push_str(": ");
    for c in value.chars() {
        if c != '\n' && c != '\r' {
            out.push(c);
        }
    }
    out.push('\n');
}

fn format_secs(secs: f64) -> String {
    format!("{:.3}", secs.clamp(0.0, 86_400.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_round_trips_and_a_long_line_is_rejected() {
        let mut dec = LineDecoder::new();
        dec.push(b"ping\r\nstatus\n").expect("short lines");
        assert_eq!(dec.next_line().as_deref(), Some("ping"));
        assert_eq!(dec.next_line().as_deref(), Some("status"));
        assert_eq!(parse_line("ping"), Ok(Some(Cmd::Ping)));
        assert_eq!(parse_line("setvol 40"), Ok(Some(Cmd::SetVol { vol: 40 })));
        assert_eq!(parse_line("setvol 101"), Err(BadArgs { command: "setvol".into() }));
        assert_eq!(parse_line("play"), Ok(Some(Cmd::Play { pos: None })));
        assert_eq!(parse_line("idle player"), Ok(Some(Cmd::Idle { subsystems: vec!["player".into()] })));
        let mut huge = vec![b'a'; MAX_LINE + 1];
        huge.push(b'\n');
        assert!(LineDecoder::new().push(&huge).is_err());
    }

    #[test]
    fn volume_ends_are_the_engine_ends_and_idle_names_subsystems() {
        assert!((vol_to_db(100) - crate::VOLUME_MAX_DB).abs() < f32::EPSILON);
        assert!((vol_to_db(0) - crate::VOLUME_MIN_DB).abs() < f32::EPSILON);
        assert_eq!(db_to_vol(crate::VOLUME_MAX_DB), 100);
        assert_eq!(db_to_vol(crate::VOLUME_MIN_DB), 0);
        let body = format_status(&StatusFields {
            volume: 50,
            repeat: false,
            random: true,
            single: false,
            playlist: 2,
            playlistlength: 1,
            state: "stop",
            song: Some(0),
            elapsed: None,
            duration: None,
            audio: None,
            bitrate: None,
        });
        assert!(body.contains("volume: 50\n"));
        assert!(body.contains("songid: 1\n"));
        assert!(commands_body().contains("command: idle\n"));
        assert!(idle_hits(&["player".into()]).unwrap().contains("changed: player\n"));
        assert!(idle_hits(&["database".into()]).is_none());
        let now = std::time::Duration::from_secs(10);
        assert_eq!(apply_seek("+2.5", now), Some(std::time::Duration::from_secs_f64(12.5)));
        assert_eq!(apply_seek("-30", now), Some(std::time::Duration::ZERO));
    }

    #[test]
    fn a_request_line_is_told_from_a_command() {
        assert!(is_http("POST / HTTP/1.1"));
        assert!(is_http("GET /x HTTP/1.0\r"));
        assert!(!is_http("add HTTP/a.flac"));
        assert!(!is_http("status"));
        assert!(!is_http("Host: 127.0.0.1"));
    }
}
