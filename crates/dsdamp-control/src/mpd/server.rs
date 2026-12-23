//! The TCP listener. One thread accepts, one watches the queue version, one serves each client.

use super::error::{Error, Result};
use super::paths;
use super::proto::{self, Cmd, LineDecoder, MAX_ENTRIES, MAX_LIST};
use crate::conns::{ACCEPT_RETRY, Conns, WRITE_WAIT, wake};
use crate::{Command, Event, Repeat, Session, State, Status};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const GREETING: &[u8] = b"OK MPD 0.21.0\n";
const MAX_CLIENTS: usize = 8;
const READ_WAIT: Duration = Duration::from_millis(200);

/// A listener. Dropping it stops the threads.
pub struct MpdServer {
    stop: Arc<AtomicBool>,
    addr: SocketAddr,
    accept: Option<JoinHandle<()>>,
    versions: Option<JoinHandle<()>>,
    conns: Arc<Conns>,
}

impl std::fmt::Debug for MpdServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpdServer").field("addr", &self.addr).finish_non_exhaustive()
    }
}

impl MpdServer {
    /// Bind `addr` and serve `session`. `root`, when set, is the only directory `add` and
    /// `lsinfo` may name. Port 0 picks a free port. The default a front end should use is
    /// the loopback interface.
    pub fn spawn(addr: SocketAddr, session: Arc<Mutex<Session>>, root: Option<PathBuf>) -> Result<MpdServer> {
        if let Some(root) = &root {
            if paths::canonical_dir(root).as_deref() != Some(root.as_path()) {
                return Err(Error::Library);
            }
        }
        let listener = TcpListener::bind(addr)?;
        let bound = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let playlist = Arc::new(AtomicU64::new(0));
        let hub = Arc::new(Hub {
            session,
            root,
            single: AtomicBool::new(false),
            playlist: Arc::clone(&playlist),
            stop: Arc::clone(&stop),
        });
        let versions = spawn_named("dsdamp-mpd-ver", {
            let hub = Arc::clone(&hub);
            move || version_loop(&hub)
        })?;
        let conns = Arc::new(Conns::default());
        let accept = spawn_named("dsdamp-mpd", {
            let hub = Arc::clone(&hub);
            let conns = Arc::clone(&conns);
            move || accept_loop(&listener, &hub, &conns)
        })?;
        Ok(MpdServer { stop, addr: bound, accept: Some(accept), versions: Some(versions), conns })
    }

    /// The address that was bound.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for MpdServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        wake(self.addr);
        if let Some(thread) = self.accept.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.versions.take() {
            let _ = thread.join();
        }
        self.conns.close();
    }
}

/// Canonical library directory.
pub fn canonical_root(path: &Path) -> Result<PathBuf> {
    paths::canonical_dir(path).ok_or(Error::Library)
}

struct Hub {
    session: Arc<Mutex<Session>>,
    root: Option<PathBuf>,
    single: AtomicBool,
    playlist: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

struct Conn<'a> {
    stream: &'a mut TcpStream,
    hub: &'a Hub,
    events: std::sync::mpsc::Receiver<Event>,
    dec: LineDecoder,
    list: Option<List>,
    idle: Option<Vec<String>>,
    dirty: bool,
}

struct List {
    per_command: bool,
    cmds: Vec<Cmd>,
}

fn spawn_named(name: &str, body: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>> {
    std::thread::Builder::new().name(name.into()).spawn(body).map_err(Error::from)
}

fn version_loop(hub: &Hub) {
    let rx = match hub.session.lock() {
        Ok(session) => session.subscribe(),
        Err(_) => return,
    };
    let mut last = Vec::new();
    while !hub.stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(READ_WAIT) {
            Ok(Event::State(state)) => {
                if last != state.queue {
                    hub.playlist.fetch_add(1, Ordering::Relaxed);
                    last = state.queue;
                }
            }
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn accept_loop(listener: &TcpListener, hub: &Arc<Hub>, conns: &Conns) {
    let clients = Arc::new(AtomicUsize::new(0));
    loop {
        if hub.stop.load(Ordering::Relaxed) {
            break;
        }
        let (stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // A peer that is already gone, or no free descriptor: neither ends the listener.
            Err(_) => {
                std::thread::sleep(ACCEPT_RETRY);
                continue;
            }
        };
        if hub.stop.load(Ordering::Relaxed) {
            break;
        }
        if clients.fetch_add(1, Ordering::Relaxed) >= MAX_CLIENTS {
            clients.fetch_sub(1, Ordering::Relaxed);
            continue;
        }
        let hub = Arc::clone(hub);
        let clients = Arc::clone(&clients);
        let on_fail = Arc::clone(&clients);
        let served = conns.serve("dsdamp-mpd-conn", stream, move |stream| {
            client(stream, &hub);
            clients.fetch_sub(1, Ordering::Relaxed);
        });
        if served.is_err() {
            on_fail.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

fn client(mut stream: TcpStream, hub: &Hub) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(WRITE_WAIT));
    if stream.write_all(GREETING).is_err() {
        return;
    }
    let events = match hub.session.lock() {
        Ok(session) => session.subscribe(),
        Err(_) => return,
    };
    let mut conn = Conn {
        stream: &mut stream,
        hub,
        events,
        dec: LineDecoder::new(),
        list: None,
        idle: None,
        dirty: false,
    };
    let _ = conn.run();
}

impl Conn<'_> {
    fn run(&mut self) -> std::io::Result<()> {
        let mut buf = [0u8; 1024];
        while !self.hub.stop.load(Ordering::Relaxed) {
            self.pump();
            if self.answer_idle() {
                continue;
            }
            self.stream.set_read_timeout(Some(READ_WAIT))?;
            match self.stream.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    if self.dec.push(&buf[..n]).is_err() {
                        self.send(&proto::ack(2, 0, "", "line too long"))?;
                        return Ok(());
                    }
                    self.drain_lines()?;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn drain_lines(&mut self) -> std::io::Result<()> {
        while let Some(line) = self.dec.next_line() {
            // A web page can make the browser on this machine send an HTTP request here, with
            // commands as its body. Close before the body is read as commands.
            if proto::is_http(&line) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            if self.on_line(&line)? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// `true` when the connection should close.
    fn on_line(&mut self, line: &str) -> std::io::Result<bool> {
        let parsed = match proto::parse_line(line) {
            Ok(Some(cmd)) => cmd,
            Ok(None) => return Ok(false),
            Err(bad) => {
                self.leave_modes();
                self.send(&proto::ack(2, 0, &bad.command, "bad arguments"))?;
                return Ok(false);
            }
        };
        if self.idle.is_some() {
            return self.while_idle(parsed);
        }
        if self.list.is_some() {
            return self.push_list(parsed);
        }
        self.plain(parsed)
    }

    fn while_idle(&mut self, cmd: Cmd) -> std::io::Result<bool> {
        self.idle = None;
        if matches!(cmd, Cmd::NoIdle) {
            self.send("OK\n")?;
            return Ok(false);
        }
        self.send(&proto::ack(5, 0, &cmd_name(&cmd), "only noidle is allowed"))?;
        Ok(false)
    }

    fn push_list(&mut self, cmd: Cmd) -> std::io::Result<bool> {
        if matches!(cmd, Cmd::ListEnd) {
            let Some(list) = self.list.take() else { return Ok(false) };
            self.send(&run_list(&list, self.hub))?;
            self.dirty = false;
            return Ok(false);
        }
        let too_long = self.list.as_ref().is_some_and(|list| list.cmds.len() >= MAX_LIST);
        if matches!(cmd, Cmd::ListBegin { .. } | Cmd::Idle { .. } | Cmd::NoIdle) || too_long {
            self.list = None;
            self.send(&proto::ack(2, 0, &cmd_name(&cmd), "bad command list"))?;
            return Ok(false);
        }
        if let Some(list) = self.list.as_mut() {
            list.cmds.push(cmd);
        }
        Ok(false)
    }

    fn plain(&mut self, cmd: Cmd) -> std::io::Result<bool> {
        match cmd {
            Cmd::ListBegin { per_command } => {
                self.list = Some(List { per_command, cmds: Vec::new() });
                Ok(false)
            }
            Cmd::ListEnd => {
                self.send(&proto::ack(5, 0, "command_list_end", "no command list"))?;
                Ok(false)
            }
            Cmd::Idle { subsystems } => {
                self.idle = Some(subsystems);
                Ok(false)
            }
            other => {
                self.send(&run_one(&other, self.hub, 0))?;
                self.dirty = false;
                Ok(false)
            }
        }
    }

    fn pump(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            if !matches!(event, Event::Position(_)) {
                self.dirty = true;
            }
        }
    }

    /// `true` when an `idle` reply was written.
    fn answer_idle(&mut self) -> bool {
        let Some(wanted) = self.idle.clone() else { return false };
        if !self.dirty {
            return false;
        }
        let Some(body) = proto::idle_hits(&wanted) else { return false };
        self.dirty = false;
        self.idle = None;
        self.send(&proto::finish(&body)).is_ok()
    }

    fn leave_modes(&mut self) {
        self.list = None;
        self.idle = None;
    }

    fn send(&mut self, bytes: &str) -> std::io::Result<()> {
        self.stream.write_all(bytes.as_bytes())
    }
}

fn run_list(list: &List, hub: &Hub) -> String {
    let mut out = String::new();
    for (index, cmd) in list.cmds.iter().enumerate() {
        match reply_body(cmd, hub) {
            Ok(body) => {
                out.push_str(&body);
                if list.per_command {
                    out.push_str("list_OK\n");
                }
            }
            Err(message) => {
                out.push_str(&proto::ack(message.code, index, &cmd_name(cmd), &message.text));
                return out;
            }
        }
    }
    proto::finish(&out)
}

fn run_one(cmd: &Cmd, hub: &Hub, index: usize) -> String {
    match reply_body(cmd, hub) {
        Ok(body) => proto::finish(&body),
        Err(message) => proto::ack(message.code, index, &cmd_name(cmd), &message.text),
    }
}

struct Fail {
    code: u32,
    text: String,
}

fn reply_body(cmd: &Cmd, hub: &Hub) -> std::result::Result<String, Fail> {
    match cmd {
        Cmd::Ping | Cmd::NoIdle => Ok(String::new()),
        Cmd::Commands => Ok(proto::commands_body()),
        Cmd::Status => status_body(hub),
        Cmd::CurrentSong => current_song(hub),
        Cmd::PlaylistInfo { pos } => playlist_info(hub, *pos),
        Cmd::LsInfo { uri } => lsinfo(hub, uri),
        Cmd::Add { uri } => add(hub, uri),
        Cmd::Clear => clear(hub),
        Cmd::Play { pos: None } => send(hub, Command::Play),
        Cmd::Play { pos: Some(pos) } => play_at(hub, *pos),
        Cmd::Pause { on: None | Some(true) } => send(hub, Command::Pause),
        Cmd::Pause { on: Some(false) } => send(hub, Command::Play),
        Cmd::Stop => send(hub, Command::Stop),
        Cmd::Next => send(hub, Command::Next),
        Cmd::Previous => send(hub, Command::Previous),
        Cmd::SetVol { vol } => setvol(hub, *vol),
        Cmd::Repeat { on } => set_repeat(hub, *on),
        Cmd::Random { on } => send(hub, Command::SetShuffle(*on)),
        Cmd::Single { on } => set_single(hub, *on),
        Cmd::Seek { song, secs } => seek_song(hub, *song, *secs),
        Cmd::SeekCur { spec } => seek_cur(hub, spec),
        Cmd::Unknown(_) => Err(fail(5, "unknown command")),
        Cmd::Idle { .. } | Cmd::ListBegin { .. } | Cmd::ListEnd => Err(fail(5, "not in this command list")),
    }
}

fn status_body(hub: &Hub) -> std::result::Result<String, Fail> {
    let state = player_state(hub)?;
    let track = state.track.as_ref();
    Ok(proto::format_status(&proto::StatusFields {
        volume: if state.muted { 0 } else { proto::db_to_vol(state.volume_db) },
        repeat: state.repeat != Repeat::Off,
        random: state.shuffle,
        single: state.repeat == Repeat::One || hub.single.load(Ordering::Relaxed),
        playlist: hub.playlist.load(Ordering::Relaxed),
        playlistlength: u64::try_from(state.queue.len()).unwrap_or(u64::MAX),
        state: status_word(state.status),
        song: state.index.and_then(|i| u64::try_from(i).ok()),
        elapsed: track.map(|_| state.position.as_secs_f64()),
        duration: track.map(|t| t.duration().as_secs_f64()),
        audio: track.and_then(audio_field),
        bitrate: track.and_then(|t| t.bit_rate_bps.map(|b| b / 1000)),
    }))
}

fn current_song(hub: &Hub) -> std::result::Result<String, Fail> {
    let state = player_state(hub)?;
    let Some(index) = state.index else { return Ok(String::new()) };
    song_at(&state, hub.root.as_deref(), index)
}

fn playlist_info(hub: &Hub, pos: Option<u64>) -> std::result::Result<String, Fail> {
    let state = player_state(hub)?;
    let mut out = String::new();
    let end = state.queue.len().min(MAX_ENTRIES);
    match pos {
        Some(pos) => {
            let index = usize::try_from(pos).map_err(|_| fail(2, "bad position"))?;
            if index >= state.queue.len() {
                return Err(fail(50, "no such entry"));
            }
            song_at(&state, hub.root.as_deref(), index)
        }
        None => {
            for index in 0..end {
                out.push_str(&song_at(&state, hub.root.as_deref(), index)?);
            }
            Ok(out)
        }
    }
}

fn song_at(state: &State, root: Option<&Path>, index: usize) -> std::result::Result<String, Fail> {
    let path = state.queue.get(index).ok_or_else(|| fail(50, "no such entry"))?;
    let file = display_path(root, path);
    let current = state.index == Some(index);
    let (title, duration) = if current {
        let title = state.track.as_ref().map(|t| t.title.clone()).unwrap_or_else(|| file.clone());
        let duration = state.track.as_ref().map(|t| t.duration().as_secs_f64());
        (title, duration)
    } else {
        let title =
            path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| file.clone());
        (title, None)
    };
    let pos = u64::try_from(index).unwrap_or(u64::MAX);
    Ok(proto::format_song(&file, &title, pos, duration))
}

fn lsinfo(hub: &Hub, uri: &str) -> std::result::Result<String, Fail> {
    let root = hub.root.as_deref().ok_or_else(|| fail(52, "no library directory"))?;
    let path = paths::resolve(root, uri).map_err(|_| fail(2, "bad path"))?;
    if path.is_file() {
        let rel = paths::relative(root, &path).unwrap_or_default();
        return Ok(proto::format_entry("file", &rel));
    }
    if !path.is_dir() {
        return Err(fail(50, "no such entry"));
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&path).map_err(|_| fail(52, "cannot read the directory"))? {
        let entry = entry.map_err(|_| fail(52, "cannot read the directory"))?;
        if names.len() >= MAX_ENTRIES {
            break;
        }
        let kind = entry.file_type().map_err(|_| fail(52, "cannot read the directory"))?;
        if kind.is_symlink() {
            continue;
        }
        let full = entry.path();
        let Some(rel) = paths::relative(root, &full) else { continue };
        let key = if kind.is_dir() { "directory" } else { "file" };
        names.push(proto::format_entry(key, &rel));
    }
    names.sort();
    Ok(names.concat())
}

fn add(hub: &Hub, uri: &str) -> std::result::Result<String, Fail> {
    let root = hub.root.as_deref().ok_or_else(|| fail(52, "no library directory"))?;
    let path = paths::resolve(root, uri).map_err(|_| fail(2, "bad path"))?;
    if !path.is_file() {
        return Err(fail(50, "no such file"));
    }
    let state = player_state(hub)?;
    if state.queue.len() >= MAX_ENTRIES {
        return Err(fail(51, "the queue is full"));
    }
    send(hub, Command::Enqueue(vec![path]))
}

fn clear(hub: &Hub) -> std::result::Result<String, Fail> {
    let state = player_state(hub)?;
    if state.queue.is_empty() {
        return Ok(String::new());
    }
    let indexes: Vec<usize> = (0..state.queue.len()).collect();
    send(hub, Command::Remove(indexes))
}

fn play_at(hub: &Hub, pos: u64) -> std::result::Result<String, Fail> {
    let index = usize::try_from(pos).map_err(|_| fail(2, "bad position"))?;
    let state = player_state(hub)?;
    if index >= state.queue.len() {
        return Err(fail(50, "no such entry"));
    }
    send(hub, Command::PlayIndex(index))
}

fn setvol(hub: &Hub, vol: u8) -> std::result::Result<String, Fail> {
    send(hub, Command::SetVolume(proto::vol_to_db(vol)))?;
    send(hub, Command::SetMute(vol == 0))
}

fn set_repeat(hub: &Hub, on: bool) -> std::result::Result<String, Fail> {
    let single = hub.single.load(Ordering::Relaxed);
    let mode = if !on {
        Repeat::Off
    } else if single {
        Repeat::One
    } else {
        Repeat::All
    };
    send(hub, Command::SetRepeat(mode))
}

fn set_single(hub: &Hub, on: bool) -> std::result::Result<String, Fail> {
    hub.single.store(on, Ordering::Relaxed);
    let state = player_state(hub)?;
    if state.repeat == Repeat::Off {
        return Ok(String::new());
    }
    send(hub, Command::SetRepeat(if on { Repeat::One } else { Repeat::All }))
}

fn seek_song(hub: &Hub, song: u64, secs: f64) -> std::result::Result<String, Fail> {
    let state = player_state(hub)?;
    let current = state.index.and_then(|i| u64::try_from(i).ok());
    if current != Some(song) {
        return Err(fail(2, "seek of another entry is not in this subset"));
    }
    let Some(target) = std::time::Duration::try_from_secs_f64(secs).ok() else {
        return Err(fail(2, "bad time"));
    };
    send(hub, Command::Seek(target))
}

fn seek_cur(hub: &Hub, spec: &str) -> std::result::Result<String, Fail> {
    let state = player_state(hub)?;
    if state.index.is_none() {
        return Err(fail(50, "not playing"));
    }
    let Some(target) = proto::apply_seek(spec, state.position) else {
        return Err(fail(2, "bad time"));
    };
    send(hub, Command::Seek(target))
}

fn send(hub: &Hub, command: Command) -> std::result::Result<String, Fail> {
    let session = hub.session.lock().map_err(|_| fail(52, "the player stopped"))?;
    session.send(command).map_err(|e| fail(52, &e.to_string()))?;
    Ok(String::new())
}

fn player_state(hub: &Hub) -> std::result::Result<State, Fail> {
    let session = hub.session.lock().map_err(|_| fail(52, "the player stopped"))?;
    Ok(session.state())
}

fn display_path(root: Option<&Path>, path: &Path) -> String {
    if let Some(root) = root {
        if let Some(rel) = paths::relative(root, path) {
            if !rel.is_empty() {
                return rel;
            }
        }
    }
    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "track".to_owned())
}

fn audio_field(track: &crate::TrackInfo) -> Option<String> {
    let bits = track.bit_depth?;
    Some(format!("{}:{bits}:{}", track.rate, track.channels))
}

fn status_word(status: Status) -> &'static str {
    match status {
        Status::Playing => "play",
        Status::Paused => "pause",
        Status::Stopped => "stop",
        _ => "stop",
    }
}

fn cmd_name(cmd: &Cmd) -> String {
    match cmd {
        Cmd::Ping => "ping",
        Cmd::Status => "status",
        Cmd::CurrentSong => "currentsong",
        Cmd::PlaylistInfo { .. } => "playlistinfo",
        Cmd::Add { .. } => "add",
        Cmd::Clear => "clear",
        Cmd::Play { .. } => "play",
        Cmd::Pause { .. } => "pause",
        Cmd::Stop => "stop",
        Cmd::Next => "next",
        Cmd::Previous => "previous",
        Cmd::Seek { .. } => "seek",
        Cmd::SeekCur { .. } => "seekcur",
        Cmd::SetVol { .. } => "setvol",
        Cmd::Commands => "commands",
        Cmd::Repeat { .. } => "repeat",
        Cmd::Random { .. } => "random",
        Cmd::Single { .. } => "single",
        Cmd::LsInfo { .. } => "lsinfo",
        Cmd::Idle { .. } => "idle",
        Cmd::NoIdle => "noidle",
        Cmd::ListBegin { per_command: false } => "command_list_begin",
        Cmd::ListBegin { per_command: true } => "command_list_ok_begin",
        Cmd::ListEnd => "command_list_end",
        Cmd::Unknown(name) => return name.clone(),
    }
    .to_owned()
}

fn fail(code: u32, text: &str) -> Fail {
    Fail { code, text: text.to_owned() }
}
