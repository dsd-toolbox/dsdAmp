//! The listening side: one player, many paired clients.

use super::discover::Advertiser;
use super::io::{read_frames, write_frame};
use super::pair::Pairing;
use super::wire::{Frame, Notice, Snapshot, WIRE_API, WireCmd, to_command};
use super::{Error, Result};
use crate::conns::{ACCEPT_RETRY, Conns, WRITE_WAIT, wake};
use crate::{Event, Session};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Open connections at once. Further connections are dropped.
const MAX_CONN: usize = 8;
/// How long a client may take to pair.
const PAIR_WAIT: Duration = Duration::from_secs(5);
/// How long a command may take to show up in the player state.
const APPLY: Duration = Duration::from_millis(250);
/// Bad codes on one connection before it is closed.
const ATTEMPTS: u8 = 4;
/// How long a paired connection may stay silent before the listener sends the position. A
/// client that lost its network never closes; the write is what finds out, and frees its slot.
const HEARTBEAT: Duration = Duration::from_secs(30);

struct Hub {
    seq: AtomicU64,
    state: Mutex<Snapshot>,
    cv: Condvar,
    slots: Mutex<Vec<SyncSender<Notice>>>,
}

impl Hub {
    fn new(state: Snapshot) -> Hub {
        Hub {
            seq: AtomicU64::new(0),
            state: Mutex::new(state),
            cv: Condvar::new(),
            slots: Mutex::new(Vec::new()),
        }
    }

    fn wait_after(&self, seq: u64, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = lock(&self.state);
        while self.seq.load(Ordering::SeqCst) == seq {
            let now = std::time::Instant::now();
            if now >= deadline {
                return;
            }
            guard = match self.cv.wait_timeout(guard, deadline - now) {
                Ok((next, result)) => {
                    if result.timed_out() {
                        return;
                    }
                    next
                }
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    fn publish(&self, event: &Event, session: &Mutex<Session>) {
        let notice = match event {
            Event::State(state) => {
                let session = lock(session);
                Notice::State {
                    state: Snapshot::detailed(state, session.clipped_samples(), &session.peak_guard()),
                }
            }
            other => match Notice::from_event(other) {
                Some(notice) => notice,
                None => return,
            },
        };
        if let Notice::State { state } = &notice {
            *lock(&self.state) = state.clone();
            self.seq.fetch_add(1, Ordering::SeqCst);
            self.cv.notify_all();
        }
        lock(&self.slots).retain(|tx| match tx.try_send(notice.clone()) {
            Ok(()) | Err(TrySendError::Full(_)) => true,
            Err(TrySendError::Disconnected(_)) => false,
        });
    }

    fn subscribe(&self) -> Receiver<Notice> {
        let (tx, rx) = mpsc::sync_channel(32);
        lock(&self.slots).push(tx);
        rx
    }
}

struct Shared {
    stop: Arc<AtomicBool>,
    session: Arc<Mutex<Session>>,
    pairing: Pairing,
    hub: Hub,
    active: AtomicUsize,
}

impl Shared {
    fn snapshot(&self, detailed: bool) -> Snapshot {
        let session = lock(&self.session);
        if detailed {
            Snapshot::detailed(&session.state(), session.clipped_samples(), &session.peak_guard())
        } else {
            Snapshot::from_state(&session.state())
        }
    }
}

/// A control listener. Dropping it stops the threads and the advertisement.
pub struct RemoteServer {
    local: SocketAddr,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
    fanout: Option<JoinHandle<()>>,
    conns: Arc<Conns>,
    _advertiser: Option<Advertiser>,
}

impl std::fmt::Debug for RemoteServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteServer").field("local", &self.local).finish_non_exhaustive()
    }
}

impl RemoteServer {
    /// Listens on `addr` (port 0 picks a free port) and serves `session`.
    ///
    /// `advertise` is the mDNS instance name. `None` does not advertise, which is what the
    /// loopback tests use: they connect to [`Self::local_addr`] and stand in for a remote on
    /// another machine. A real DAC is not involved. Playback stays on `session`'s output.
    pub fn spawn(
        addr: SocketAddr,
        session: Session,
        pairing: Pairing,
        advertise: Option<&str>,
    ) -> Result<RemoteServer> {
        RemoteServer::spawn_shared(addr, Arc::new(Mutex::new(session)), pairing, advertise)
    }

    /// [`Self::spawn`] for a session another listener serves too ([`crate::mpd::MpdServer`]).
    pub fn spawn_shared(
        addr: SocketAddr,
        session: Arc<Mutex<Session>>,
        pairing: Pairing,
        advertise: Option<&str>,
    ) -> Result<RemoteServer> {
        let listener = TcpListener::bind(addr)?;
        let local = listener.local_addr()?;
        let advertiser = match advertise {
            Some(name) => Some(Advertiser::start(name, local.port())?),
            None => None,
        };
        let snap = Snapshot::from_state(&lock(&session).state());
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            stop: Arc::clone(&stop),
            session,
            pairing,
            hub: Hub::new(snap),
            active: AtomicUsize::new(0),
        });
        let events = lock(&shared.session).subscribe();
        let fanout_shared = Arc::clone(&shared);
        let fanout = std::thread::Builder::new()
            .name("dsdamp-remote-events".to_owned())
            .spawn(move || fanout(events, fanout_shared))
            .map_err(Error::Io)?;
        let conns = Arc::new(Conns::default());
        let accept_shared = Arc::clone(&shared);
        let accept_conns = Arc::clone(&conns);
        let accept = std::thread::Builder::new()
            .name("dsdamp-remote-accept".to_owned())
            .spawn(move || accept_loop(&listener, &accept_shared, &accept_conns))
            .map_err(Error::Io)?;
        Ok(RemoteServer {
            local,
            stop,
            accept: Some(accept),
            fanout: Some(fanout),
            conns,
            _advertiser: advertiser,
        })
    }

    /// The address that was bound, including a port chosen as 0.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        wake(self.local);
        if let Some(thread) = self.accept.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.fanout.take() {
            let _ = thread.join();
        }
        self.conns.close();
    }
}

fn fanout(events: Receiver<Event>, shared: Arc<Shared>) {
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => shared.hub.publish(&event, &shared.session),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>, conns: &Conns) {
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if shared.stop.load(Ordering::Relaxed) {
                    break;
                }
                spawn_conn(stream, shared, conns);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // A peer that is already gone, or no free descriptor: neither ends the listener.
            Err(_) => std::thread::sleep(ACCEPT_RETRY),
        }
    }
}

fn spawn_conn(stream: TcpStream, shared: &Arc<Shared>, conns: &Conns) {
    let prev = shared.active.fetch_add(1, Ordering::Relaxed);
    if prev >= MAX_CONN {
        shared.active.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let events = shared.hub.subscribe();
    let shared = Arc::clone(shared);
    let on_fail = Arc::clone(&shared);
    let served = conns.serve("dsdamp-remote-conn", stream, move |stream| {
        let conn = Conn {
            stream,
            dec: super::wire::Decoder::new(),
            authed: false,
            detailed: false,
            attempts: 0,
            started: std::time::Instant::now(),
            last_sent: std::time::Instant::now(),
            events,
        };
        conn.run(&shared);
        shared.active.fetch_sub(1, Ordering::Relaxed);
    });
    if served.is_err() {
        on_fail.active.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Conn {
    stream: TcpStream,
    dec: super::wire::Decoder,
    authed: bool,
    /// The client asked for [`Snapshot::details`].
    detailed: bool,
    attempts: u8,
    started: std::time::Instant,
    last_sent: std::time::Instant,
    events: Receiver<Notice>,
}

impl Conn {
    fn run(mut self, shared: &Shared) {
        let _ = self.stream.set_nodelay(true);
        let _ = self.stream.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = self.stream.set_write_timeout(Some(WRITE_WAIT));
        let mut scratch = [0u8; 8192];
        loop {
            if shared.stop.load(Ordering::Relaxed) || (!self.authed && self.started.elapsed() > PAIR_WAIT) {
                break;
            }
            // A failed write may have sent half a frame, so the connection can't go on.
            if self.flush_events().and_then(|()| self.heartbeat(shared)).is_err() {
                break;
            }
            match read_frames(&mut self.stream, &mut self.dec, &mut scratch) {
                Ok(frames) if frames.is_empty() => continue,
                Ok(frames) => {
                    if frames.into_iter().any(|frame| self.handle(frame, shared).unwrap_or(true)) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn handle(&mut self, frame: Frame, shared: &Shared) -> Result<bool> {
        if !self.authed {
            return self.unauthed(frame, shared);
        }
        match frame {
            Frame::Cmd { cmd } => self.command(cmd, shared),
            Frame::Details => {
                self.detailed = true;
                self.send(&Frame::State { state: shared.snapshot(true) })?;
                Ok(false)
            }
            Frame::Bye => Ok(true),
            _ => self.reject("unexpected"),
        }
    }

    fn unauthed(&mut self, frame: Frame, shared: &Shared) -> Result<bool> {
        match frame {
            Frame::Hello { api, token } => self.hello(api, token.as_deref(), shared),
            Frame::Pair { code } => self.pair(&code, shared),
            _ => self.reject("pair first"),
        }
    }

    fn hello(&mut self, api: u32, token: Option<&str>, shared: &Shared) -> Result<bool> {
        if !(WIRE_API..=crate::API_VERSION).contains(&api) {
            return self.reject("version");
        }
        if token.is_some_and(|token| shared.pairing.accept_token(token)) {
            self.mark_authed(shared)?;
            return Ok(false);
        }
        self.send(&Frame::Challenge)?;
        Ok(false)
    }

    fn pair(&mut self, code: &str, shared: &Shared) -> Result<bool> {
        if self.attempts >= ATTEMPTS {
            return self.reject("too many attempts");
        }
        if let Err(err) = shared.pairing.check_code(code) {
            self.attempts += 1;
            return self.reject(&err.to_string());
        }
        let token = shared.pairing.issue_token()?;
        self.send(&Frame::Paired { token })?;
        self.mark_authed(shared)?;
        Ok(false)
    }

    fn command(&mut self, cmd: WireCmd, shared: &Shared) -> Result<bool> {
        let command = to_command(cmd)?;
        let seq = shared.hub.seq.load(Ordering::SeqCst);
        lock(&shared.session).send(command)?;
        shared.hub.wait_after(seq, APPLY);
        self.send(&Frame::State { state: shared.snapshot(self.detailed) })?;
        Ok(false)
    }

    fn mark_authed(&mut self, shared: &Shared) -> Result<()> {
        while self.events.try_recv().is_ok() {}
        self.authed = true;
        self.send(&Frame::State { state: shared.snapshot(self.detailed) })
    }

    fn flush_events(&mut self) -> Result<()> {
        if !self.authed {
            while self.events.try_recv().is_ok() {}
            return Ok(());
        }
        while let Ok(mut event) = self.events.try_recv() {
            if let Notice::State { state } = &mut event {
                if !self.detailed {
                    state.details = None;
                }
            }
            self.send(&Frame::Event { event })?;
        }
        Ok(())
    }

    fn heartbeat(&mut self, shared: &Shared) -> Result<()> {
        if !self.authed || self.last_sent.elapsed() < HEARTBEAT {
            return Ok(());
        }
        let position = lock(&shared.session).state().position;
        match Notice::from_event(&Event::Position(position)) {
            Some(event) => self.send(&Frame::Event { event }),
            None => Ok(()),
        }
    }

    fn reject(&mut self, why: &str) -> Result<bool> {
        self.send(&Frame::Reject { why: why.to_owned() })?;
        Ok(true)
    }

    fn send(&mut self, frame: &Frame) -> Result<()> {
        write_frame(&mut self.stream, frame)?;
        self.last_sent = std::time::Instant::now();
        Ok(())
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
