//! Endpoint role: one TCP connection, a ring, and a sink thread.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rtrb::{Consumer, Producer};

use crate::error::{self, Error, Result};
use crate::format::{Caps, StreamFormat, buffer_and_period, max_audio, rate_bit, start_fill};
use crate::output::{AudioOut, OpenOut};
use crate::sink::{self, Cmd, Kind, Shared};
use crate::wire::{self, Data, Decoder, Finished, Hello, Message, PREAMBLE, ServerHello, Status, VERSION};

/// How long a quiet peer may sit before the connection closes.
pub const QUIET: Duration = Duration::from_secs(5);

/// Counts from a finished stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// Audio bytes written to the sink.
    pub bytes: u64,
    /// Periods that came due with the ring short.
    pub buffer_underruns: u64,
    /// Device xruns, or capture-clock wakes more than one period late.
    pub clock_underruns: u64,
}

/// Test clock. [`ManualClock::tick`] is one period.
#[derive(Debug)]
pub struct ManualClock {
    tx: SyncSender<Cmd>,
}

impl ManualClock {
    /// `underrun_first` holds credit at zero until one tick has been taken, so that tick
    /// finds an empty ring.
    pub fn create(underrun_first: bool) -> (Self, Pace) {
        let (tx, rx) = sink::command_channel();
        (Self { tx: tx.clone() }, Pace::Manual(ManualPace { underrun_first, tx, rx }))
    }

    /// Demand one period. `clock_fault` also counts a clock underrun.
    pub fn tick(&self, clock_fault: bool) -> Result<()> {
        sink::send_cmd(&self.tx, Cmd::Tick { clock_fault })
    }
}

/// Test clock channel. Constructed by [`ManualClock::create`].
#[derive(Debug)]
pub struct ManualPace {
    underrun_first: bool,
    tx: SyncSender<Cmd>,
    rx: std::sync::mpsc::Receiver<Cmd>,
}

/// Clock used when the output is not a device.
#[derive(Debug)]
pub enum Pace {
    /// Write queued audio as soon as a period is full. No invented underruns.
    Immediate,
    /// Wait 50 ms between periods.
    Sleep,
    /// Periods come from [`ManualClock`].
    Manual(ManualPace),
}

/// Knobs for one connection.
pub struct ServeCfg {
    /// Ignored when the output has its own device clock.
    pub pace: Pace,
    /// Preamble and idle limit.
    pub quiet: Duration,
    /// Set to stop the connection.
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for ServeCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServeCfg")
            .field("quiet", &self.quiet)
            .field("pace", &pace_name(&self.pace))
            .finish_non_exhaustive()
    }
}

fn pace_name(pace: &Pace) -> &'static str {
    match pace {
        Pace::Immediate => "immediate",
        Pace::Sleep => "sleep",
        Pace::Manual(_) => "manual",
    }
}

/// Speak one stream on `stream` and write it through `open`.
pub fn serve_one(mut stream: TcpStream, open: &mut dyn OpenOut, cfg: ServeCfg) -> Result<Report> {
    stream.set_nodelay(true)?;
    preamble_server(&mut stream, cfg.quiet)?;
    stream.set_nonblocking(true)?;
    let device_clock = open.device_clock();
    let caps = open.caps()?;
    let mut conn = Conn::new(stream, open, cfg, caps, device_clock)?;
    conn.pump()
}

fn preamble_server(stream: &mut TcpStream, quiet: Duration) -> Result<()> {
    stream.set_read_timeout(Some(quiet))?;
    let mut mag = [0u8; 4];
    loop {
        match stream.read_exact(&mut mag) {
            Ok(()) => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::TimedOut => return Err(Error::Idle),
            Err(e) => return Err(e.into()),
        }
    }
    stream.set_read_timeout(None)?;
    if mag != PREAMBLE {
        return Err(Error::Malformed);
    }
    stream.write_all(&PREAMBLE)?;
    Ok(())
}

struct Conn<'a> {
    stream: TcpStream,
    open: &'a mut dyn OpenOut,
    quiet: Duration,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    outbuf: Vec<u8>,
    readbuf: Vec<u8>,
    dec: Decoder,
    producer: Option<Producer<u8>>,
    tx: SyncSender<Cmd>,
    rx: Option<std::sync::mpsc::Receiver<Cmd>>,
    shared: Arc<Shared>,
    sink: Option<JoinHandle<()>>,
    format: Option<StreamFormat>,
    caps: Caps,
    credit: u64,
    pushed: u64,
    next_seq: u64,
    max_audio: usize,
    buffer: usize,
    period: usize,
    start_fill: usize,
    phase: Phase,
    last_rx: Instant,
    reported_b: u64,
    reported_c: u64,
    last_status: Instant,
    underrun_first: bool,
    kind: Kind,
    device_clock: bool,
}

enum Phase {
    Hello,
    Run,
    Closing,
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        let _ = self.stream.shutdown(Shutdown::Both);
        if let Some(handle) = self.sink.take() {
            let _ = handle.join();
        }
    }
}

impl<'a> Conn<'a> {
    fn new(
        stream: TcpStream,
        open: &'a mut dyn OpenOut,
        cfg: ServeCfg,
        caps: Caps,
        device_clock: bool,
    ) -> Result<Self> {
        let (underrun_first, kind, tx, rx) = match cfg.pace {
            Pace::Immediate => {
                let (tx, rx) = sink::command_channel();
                (false, Kind::Immediate, tx, rx)
            }
            Pace::Sleep => {
                let (tx, rx) = sink::command_channel();
                (false, Kind::Sleep, tx, rx)
            }
            Pace::Manual(manual) => (manual.underrun_first, Kind::Manual, manual.tx, manual.rx),
        };
        Ok(Self {
            stream,
            open,
            quiet: cfg.quiet,
            cancel: cfg.cancel,
            outbuf: Vec::new(),
            readbuf: vec![0; 16 * 1024],
            dec: Decoder::new(),
            producer: None,
            tx,
            rx: Some(rx),
            shared: Arc::new(Shared::new()),
            sink: None,
            format: None,
            caps,
            credit: 0,
            pushed: 0,
            next_seq: 0,
            max_audio: 0,
            buffer: 0,
            period: 0,
            start_fill: 0,
            phase: Phase::Hello,
            last_rx: Instant::now(),
            reported_b: 0,
            reported_c: 0,
            last_status: Instant::now() - Duration::from_secs(1),
            underrun_first,
            kind,
            device_clock,
        })
    }

    fn pump(&mut self) -> Result<Report> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            if let Some(report) = self.take_done()? {
                self.queue(Message::Finished(Finished {
                    bytes: report.bytes,
                    buffer_underruns: report.buffer_underruns,
                    clock_underruns: report.clock_underruns,
                }))?;
                self.flush_all()?;
                return Ok(report);
            }
            if !matches!(self.phase, Phase::Closing) && self.last_rx.elapsed() >= self.quiet {
                self.queue(Message::Error { code: error::code_of(&Error::Idle) })?;
                let _ = self.flush_all();
                return Err(Error::Idle);
            }
            let read = self.read_some()?;
            let wrote = self.flush_some()?;
            if matches!(self.phase, Phase::Run) {
                self.grant()?;
                self.maybe_status()?;
            }
            if !read && !wrote {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    fn take_done(&mut self) -> Result<Option<Report>> {
        if self.sink.is_none() || !self.shared.done.load(Ordering::Acquire) {
            return Ok(None);
        }
        if let Ok(slot) = self.shared.error.lock() {
            if let Some(text) = slot.clone() {
                return Err(Error::Device(text));
            }
        }
        Ok(Some(Report {
            bytes: self.shared.bytes.load(Ordering::Acquire),
            buffer_underruns: self.shared.buffer_underruns.load(Ordering::Acquire),
            clock_underruns: self.shared.clock_underruns.load(Ordering::Acquire),
        }))
    }

    fn read_some(&mut self) -> Result<bool> {
        loop {
            match self.stream.read(&mut self.readbuf) {
                Ok(0) => {
                    return Err(Error::Io(std::io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "connection closed",
                    )));
                }
                Ok(n) => {
                    let msgs = self.dec.push(&self.readbuf[..n])?;
                    for msg in msgs {
                        self.handle(msg)?;
                    }
                    return Ok(true);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn flush_some(&mut self) -> Result<bool> {
        if self.outbuf.is_empty() {
            return Ok(false);
        }
        loop {
            match self.stream.write(&self.outbuf) {
                Ok(0) => {
                    return Err(Error::Io(std::io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "connection closed",
                    )));
                }
                Ok(n) => {
                    self.outbuf.drain(..n);
                    return Ok(true);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn flush_all(&mut self) -> Result<()> {
        let deadline = Instant::now() + self.quiet;
        while !self.outbuf.is_empty() {
            if self.flush_some()? {
                continue;
            }
            if Instant::now() > deadline {
                return Err(Error::Idle);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    fn queue(&mut self, msg: Message) -> Result<()> {
        wire::encode(&msg, &mut self.outbuf)
    }

    fn handle(&mut self, msg: Message) -> Result<()> {
        self.last_rx = Instant::now();
        match self.phase {
            Phase::Hello => self.handle_hello(msg),
            Phase::Run => self.handle_run(msg),
            Phase::Closing => match msg {
                Message::Error { code } => Err(error::from_code(code)),
                _ => self.fail(Error::Unexpected),
            },
        }
    }

    fn handle_hello(&mut self, msg: Message) -> Result<()> {
        match msg {
            Message::Caps => self.queue(Message::CapsReply(wire::CapsReply {
                packing_mask: self.caps.packing_mask,
                rate_mask: self.caps.rate_mask,
                channels_max: self.caps.channels_max,
            })),
            Message::ClientHello(hello) => self.on_hello(hello),
            Message::Error { code } => Err(error::from_code(code)),
            _ => self.fail(Error::Unexpected),
        }
    }

    fn handle_run(&mut self, msg: Message) -> Result<()> {
        match msg {
            Message::Data(data) => self.on_data(data),
            Message::Finish => self.begin_close(Cmd::Drain),
            Message::Abort => self.begin_close(Cmd::Abort),
            Message::Error { code } => Err(error::from_code(code)),
            _ => self.fail(Error::Unexpected),
        }
    }

    fn on_hello(&mut self, hello: Hello) -> Result<()> {
        if hello.version != VERSION {
            return self.reject(wire::reject::VERSION);
        }
        let Some(rate_bit) = rate_bit(hello.bit_rate) else {
            return self.reject(wire::reject::RATE);
        };
        if hello.channels < 1 || hello.channels > self.caps.channels_max {
            return self.reject(wire::reject::CHANNELS);
        }
        let Some(packing) = wire::hello_packing(&hello) else {
            return self.reject(wire::reject::PACKING);
        };
        if self.caps.packing_mask & packing.bit() == 0 {
            return self.reject(wire::reject::PACKING);
        }
        if self.caps.rate_mask & rate_bit == 0 {
            return self.reject(wire::reject::RATE);
        }
        let format = match StreamFormat::try_new(hello.bit_rate, hello.channels, packing) {
            Ok(format) => format,
            Err(_) => return self.reject(wire::reject::RATE),
        };
        let (buffer, period) = buffer_and_period(format);
        let audio_max = max_audio(format.stride());
        let opened = self.open.open(&format, period);
        let out = match opened {
            Ok(out) => out,
            Err(_) => return self.reject(wire::reject::DEVICE),
        };
        let (producer, consumer) = rtrb::RingBuffer::new(buffer);
        self.producer = Some(producer);
        self.format = Some(format);
        self.buffer = buffer;
        self.period = period;
        self.max_audio = audio_max;
        self.start_fill = start_fill(buffer, format.stride());
        self.queue(accept_hello(&self.caps, audio_max, buffer))?;
        self.spawn_sink(consumer, out)?;
        self.phase = Phase::Run;
        if !self.underrun_first {
            self.grant()?;
        }
        Ok(())
    }

    fn reject(&mut self, reason: u16) -> Result<()> {
        self.queue(Message::ServerHello(ServerHello {
            version: VERSION,
            accept: false,
            reject: reason,
            max_audio: 0,
            buffer_bytes: 0,
            packing_mask: self.caps.packing_mask,
            rate_mask: self.caps.rate_mask,
            channels_max: self.caps.channels_max,
        }))?;
        let _ = self.flush_all();
        Err(Error::Rejected(reason))
    }

    fn spawn_sink(&mut self, consumer: Consumer<u8>, out: Box<dyn AudioOut>) -> Result<()> {
        let rx = self.rx.take().ok_or_else(|| Error::Device("sink already started".to_owned()))?;
        let kind = if self.device_clock { Kind::Device } else { self.kind };
        self.sink = Some(sink::spawn(sink::Launch {
            consumer,
            out,
            rx,
            shared: Arc::clone(&self.shared),
            kind,
            period: self.period,
            start_fill: self.start_fill,
        }));
        Ok(())
    }

    fn on_data(&mut self, data: Data) -> Result<()> {
        let stride = self.format.ok_or(Error::Unexpected)?.stride();
        if data.sequence != self.next_seq {
            return self.fail(Error::Sequence);
        }
        if data.audio.is_empty() || data.audio.len() % stride != 0 || data.audio.len() > self.max_audio {
            return self.fail(Error::Malformed);
        }
        if data.audio.len() as u64 > self.credit {
            return self.fail(Error::Credit);
        }
        let producer = self.producer.as_mut().ok_or(Error::Unexpected)?;
        let (_wrote, rest) = producer.push_partial_slice(&data.audio);
        if !rest.is_empty() {
            return self.fail(Error::Device("ring full".to_owned()));
        }
        self.credit -= data.audio.len() as u64;
        self.pushed += data.audio.len() as u64;
        self.next_seq += 1;
        if self.kind == Kind::Immediate && !self.device_clock {
            let _ = self.tx.try_send(Cmd::Wake);
        }
        Ok(())
    }

    fn begin_close(&mut self, cmd: Cmd) -> Result<()> {
        self.phase = Phase::Closing;
        sink::send_cmd(&self.tx, cmd)
    }

    fn grant(&mut self) -> Result<()> {
        if self.underrun_first && self.shared.buffer_underruns.load(Ordering::Acquire) == 0 {
            return Ok(());
        }
        let consumed = self.shared.bytes.load(Ordering::Acquire);
        let in_ring = self.pushed.saturating_sub(consumed);
        let used = in_ring + self.credit;
        let buffer = self.buffer as u64;
        if used >= buffer {
            return Ok(());
        }
        let stride = self.format.ok_or(Error::Unexpected)?.stride() as u64;
        let free = buffer - used;
        let mut grant = free - (free % stride);
        if grant == 0 {
            return Ok(());
        }
        if grant > u32::MAX as u64 {
            grant = u32::MAX as u64 - (u32::MAX as u64 % stride);
        }
        self.queue(Message::Pull { credit: grant as u32 })?;
        self.credit += grant;
        Ok(())
    }

    fn maybe_status(&mut self) -> Result<()> {
        let buffer_underruns = self.shared.buffer_underruns.load(Ordering::Acquire);
        let clock_underruns = self.shared.clock_underruns.load(Ordering::Acquire);
        if buffer_underruns == self.reported_b && clock_underruns == self.reported_c {
            return Ok(());
        }
        if self.last_status.elapsed() < Duration::from_millis(50) {
            return Ok(());
        }
        let consumed = self.shared.bytes.load(Ordering::Acquire);
        let fill = self.pushed.saturating_sub(consumed).min(u64::from(u32::MAX)) as u32;
        let byte_rate = match self.format {
            Some(format) => format.byte_rate().min(u64::from(u32::MAX)) as u32,
            None => 0,
        };
        self.queue(Message::Status(Status {
            buffer_underruns,
            clock_underruns,
            buffer_fill: fill,
            byte_rate,
        }))?;
        self.reported_b = buffer_underruns;
        self.reported_c = clock_underruns;
        self.last_status = Instant::now();
        Ok(())
    }

    fn fail(&mut self, err: Error) -> Result<()> {
        let _ = self.queue(Message::Error { code: error::code_of(&err) });
        let _ = self.flush_all();
        Err(err)
    }
}

fn accept_hello(caps: &Caps, max_audio: usize, buffer: usize) -> Message {
    Message::ServerHello(ServerHello {
        version: VERSION,
        accept: true,
        reject: 0,
        max_audio: max_audio as u32,
        buffer_bytes: buffer as u32,
        packing_mask: caps.packing_mask,
        rate_mask: caps.rate_mask,
        channels_max: caps.channels_max,
    })
}
