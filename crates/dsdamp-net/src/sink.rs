//! Sink thread. It copies periods out of the ring and does not read the socket.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rtrb::Consumer;

use crate::error::{Error, Result};
use crate::output::AudioOut;

/// Commands the socket thread (and a manual test clock) send the sink.
#[derive(Debug)]
pub(crate) enum Cmd {
    /// Audio was queued. Immediate pace only.
    Wake,
    /// One period is due. `clock_fault` counts a clock underrun as well.
    Tick { clock_fault: bool },
    /// Play every byte still queued. A short tail is not an underrun.
    Drain,
    /// Drop every byte still queued.
    Abort,
    /// Leave the thread.
    Stop,
}

/// How the sink waits between periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Write a full period as soon as it is queued.
    Immediate,
    /// Wait one nominal period. A late wake is a clock underrun.
    Sleep,
    /// Each [`Cmd::Tick`] is one period.
    Manual,
    /// `emit` blocks on the device.
    Device,
}

/// Counters the socket thread reads. The sink is the only writer.
pub(crate) struct Shared {
    pub bytes: AtomicU64,
    pub buffer_underruns: AtomicU64,
    pub clock_underruns: AtomicU64,
    pub done: AtomicBool,
    pub error: Mutex<Option<String>>,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            bytes: AtomicU64::new(0),
            buffer_underruns: AtomicU64::new(0),
            clock_underruns: AtomicU64::new(0),
            done: AtomicBool::new(false),
            error: Mutex::new(None),
        }
    }
}

struct Counts {
    bytes: u64,
    buffer: u64,
    clock: u64,
}

pub(crate) struct Launch {
    pub consumer: Consumer<u8>,
    pub out: Box<dyn AudioOut>,
    pub rx: Receiver<Cmd>,
    pub shared: Arc<Shared>,
    pub kind: Kind,
    pub period: usize,
    pub start_fill: usize,
}

pub(crate) fn spawn(launch: Launch) -> JoinHandle<()> {
    thread::spawn(move || {
        let Launch { mut consumer, mut out, rx, shared, kind, period, start_fill } = launch;
        let result = run(&mut consumer, &mut *out, &rx, &shared, kind, period, start_fill);
        if let Err(e) = result {
            if let Ok(mut slot) = shared.error.lock() {
                *slot = Some(e.to_string());
            }
        }
        let _ = out.finish();
        shared.done.store(true, Ordering::Release);
    })
}

fn run(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    rx: &Receiver<Cmd>,
    shared: &Shared,
    kind: Kind,
    period: usize,
    start_fill: usize,
) -> Result<()> {
    let mut buf = vec![0u8; period.max(1)];
    let mut counts = Counts { bytes: 0, buffer: 0, clock: 0 };
    match kind {
        Kind::Immediate => loop_immediate(consumer, out, rx, shared, &mut buf, period, &mut counts),
        Kind::Manual => loop_manual(consumer, out, rx, shared, &mut buf, period, &mut counts),
        Kind::Sleep | Kind::Device => {
            if !wait_start(consumer, out, rx, shared, &mut buf, start_fill, &mut counts)? {
                return Ok(());
            }
            if kind == Kind::Sleep {
                loop_sleep(consumer, out, rx, shared, &mut buf, period, &mut counts)
            } else {
                loop_device(consumer, out, rx, shared, &mut buf, period, &mut counts)
            }
        }
    }
}

fn wait_start(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    rx: &Receiver<Cmd>,
    shared: &Shared,
    buf: &mut [u8],
    start_fill: usize,
    counts: &mut Counts,
) -> Result<bool> {
    loop {
        if consumer.slots() >= start_fill {
            return Ok(true);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Cmd::Drain) => {
                drain(consumer, out, shared, buf, counts)?;
                return Ok(false);
            }
            Ok(Cmd::Abort) => {
                discard(consumer, buf);
                out.abort()?;
                return Ok(false);
            }
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(false),
            Ok(Cmd::Wake) | Ok(Cmd::Tick { .. }) | Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn loop_immediate(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    rx: &Receiver<Cmd>,
    shared: &Shared,
    buf: &mut [u8],
    period: usize,
    counts: &mut Counts,
) -> Result<()> {
    loop {
        if consumer.slots() >= period {
            emit_period(consumer, out, shared, buf, period, counts, false)?;
            continue;
        }
        match rx.recv() {
            Ok(Cmd::Wake) | Ok(Cmd::Tick { .. }) => {}
            Ok(Cmd::Drain) => return drain(consumer, out, shared, buf, counts),
            Ok(Cmd::Abort) => {
                discard(consumer, buf);
                return out.abort();
            }
            Ok(Cmd::Stop) | Err(_) => return Ok(()),
        }
    }
}

fn loop_manual(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    rx: &Receiver<Cmd>,
    shared: &Shared,
    buf: &mut [u8],
    period: usize,
    counts: &mut Counts,
) -> Result<()> {
    loop {
        match rx.recv() {
            Ok(Cmd::Tick { clock_fault }) => {
                emit_period(consumer, out, shared, buf, period, counts, clock_fault)?;
            }
            Ok(Cmd::Drain) => return drain(consumer, out, shared, buf, counts),
            Ok(Cmd::Abort) => {
                discard(consumer, buf);
                return out.abort();
            }
            Ok(Cmd::Wake) | Ok(Cmd::Stop) | Err(_) => return Ok(()),
        }
    }
}

fn loop_sleep(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    rx: &Receiver<Cmd>,
    shared: &Shared,
    buf: &mut [u8],
    period: usize,
    counts: &mut Counts,
) -> Result<()> {
    let wait = Duration::from_millis(50);
    loop {
        let started = Instant::now();
        match rx.recv_timeout(wait) {
            Ok(Cmd::Drain) => return drain(consumer, out, shared, buf, counts),
            Ok(Cmd::Abort) => {
                discard(consumer, buf);
                return out.abort();
            }
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Cmd::Wake) | Ok(Cmd::Tick { .. }) => {}
            Err(RecvTimeoutError::Timeout) => {
                if is_late(started.elapsed(), wait) {
                    note_clock(shared, counts);
                }
                emit_period(consumer, out, shared, buf, period, counts, false)?;
            }
        }
    }
}

fn loop_device(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    rx: &Receiver<Cmd>,
    shared: &Shared,
    buf: &mut [u8],
    period: usize,
    counts: &mut Counts,
) -> Result<()> {
    loop {
        match rx.try_recv() {
            Ok(Cmd::Drain) => return drain(consumer, out, shared, buf, counts),
            Ok(Cmd::Abort) => {
                discard(consumer, buf);
                return out.abort();
            }
            Ok(Cmd::Stop) | Err(TryRecvError::Disconnected) => return Ok(()),
            Ok(Cmd::Wake) | Ok(Cmd::Tick { .. }) | Err(TryRecvError::Empty) => {}
        }
        emit_period(consumer, out, shared, buf, period, counts, false)?;
    }
}

fn emit_period(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    shared: &Shared,
    buf: &mut [u8],
    period: usize,
    counts: &mut Counts,
    fault: bool,
) -> Result<()> {
    let n = pop_at_most(consumer, &mut buf[..period]);
    if n < period {
        counts.buffer += 1;
        shared.buffer_underruns.store(counts.buffer, Ordering::Release);
    }
    let clock = out.emit(&buf[..n], period)?;
    if fault || clock {
        note_clock(shared, counts);
    }
    counts.bytes += n as u64;
    shared.bytes.store(counts.bytes, Ordering::Release);
    Ok(())
}

fn note_clock(shared: &Shared, counts: &mut Counts) {
    counts.clock += 1;
    shared.clock_underruns.store(counts.clock, Ordering::Release);
}

fn drain(
    consumer: &mut Consumer<u8>,
    out: &mut dyn AudioOut,
    shared: &Shared,
    buf: &mut [u8],
    counts: &mut Counts,
) -> Result<()> {
    loop {
        let n = pop_at_most(consumer, buf);
        if n == 0 {
            return Ok(());
        }
        let _ = out.emit(&buf[..n], n)?;
        counts.bytes += n as u64;
        shared.bytes.store(counts.bytes, Ordering::Release);
    }
}

fn discard(consumer: &mut Consumer<u8>, buf: &mut [u8]) {
    while pop_at_most(consumer, buf) > 0 {}
}

fn pop_at_most(consumer: &mut Consumer<u8>, buf: &mut [u8]) -> usize {
    let (got, _) = consumer.pop_partial_slice(buf);
    got.len()
}

/// A wake more than one period late is a clock underrun.
pub(crate) fn is_late(elapsed: Duration, period: Duration) -> bool {
    elapsed > period.saturating_add(period)
}

/// Channel bound for wake-ups. Control commands use a blocking send, so a full queue of
/// wakes cannot drop a drain.
pub(crate) fn command_channel() -> (SyncSender<Cmd>, Receiver<Cmd>) {
    std::sync::mpsc::sync_channel(16)
}

/// Blocking send of a command that must arrive.
pub(crate) fn send_cmd(tx: &SyncSender<Cmd>, cmd: Cmd) -> Result<()> {
    tx.send(cmd).map_err(|_| Error::Cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem {
        audio: Vec<u8>,
        gaps: usize,
        fault: bool,
    }

    impl AudioOut for Mem {
        fn emit(&mut self, audio: &[u8], pad_to: usize) -> Result<bool> {
            self.audio.extend_from_slice(audio);
            if pad_to > audio.len() {
                self.gaps += pad_to - audio.len();
            }
            Ok(self.fault)
        }
        fn abort(&mut self) -> Result<()> {
            Ok(())
        }
        fn finish(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn late_wake_is_more_than_one_period() {
        let period = Duration::from_millis(50);
        assert!(!is_late(Duration::from_millis(50), period));
        assert!(!is_late(Duration::from_millis(100), period));
        assert!(is_late(Duration::from_millis(101), period));
    }

    #[test]
    fn empty_period_is_a_buffer_underrun_and_not_captured() {
        let (prod, mut cons) = rtrb::RingBuffer::<u8>::new(64);
        let _ = prod;
        let shared = Shared::new();
        let mut mem = Mem { audio: Vec::new(), gaps: 0, fault: false };
        let mut buf = vec![0u8; 32];
        let mut counts = Counts { bytes: 0, buffer: 0, clock: 0 };
        emit_period(&mut cons, &mut mem, &shared, &mut buf, 32, &mut counts, false).unwrap();
        assert!(mem.audio.is_empty());
        assert_eq!(mem.gaps, 32);
        assert_eq!(counts.buffer, 1);
        assert_eq!(counts.clock, 0);
        assert_eq!(counts.bytes, 0);
    }

    #[test]
    fn clock_fault_does_not_drop_audio() {
        let (mut prod, mut cons) = rtrb::RingBuffer::<u8>::new(64);
        assert!(prod.push_partial_slice(&[7u8; 16]).1.is_empty());
        let shared = Shared::new();
        let mut mem = Mem { audio: Vec::new(), gaps: 0, fault: false };
        let mut buf = vec![0u8; 16];
        let mut counts = Counts { bytes: 0, buffer: 0, clock: 0 };
        emit_period(&mut cons, &mut mem, &shared, &mut buf, 16, &mut counts, true).unwrap();
        assert_eq!(mem.audio, vec![7u8; 16]);
        assert_eq!(mem.gaps, 0);
        assert_eq!(counts.buffer, 0);
        assert_eq!(counts.clock, 1);
    }

    #[test]
    fn drain_keeps_a_short_tail() {
        let (mut prod, mut cons) = rtrb::RingBuffer::<u8>::new(64);
        assert!(prod.push_partial_slice(&[1, 2, 3]).1.is_empty());
        let shared = Shared::new();
        let mut mem = Mem { audio: Vec::new(), gaps: 0, fault: false };
        let mut buf = vec![0u8; 32];
        let mut counts = Counts { bytes: 0, buffer: 0, clock: 0 };
        drain(&mut cons, &mut mem, &shared, &mut buf, &mut counts).unwrap();
        assert_eq!(mem.audio, vec![1, 2, 3]);
        assert_eq!(counts.buffer, 0);
        assert_eq!(shared.bytes.load(Ordering::Acquire), 3);
    }
}
