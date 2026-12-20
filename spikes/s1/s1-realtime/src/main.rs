// SPDX-License-Identifier: GPL-3.0-or-later
//! S1 spike (#5): can dsd-upsample's `Stream` feed a DSD512 or DSD1024 device in real time?
//!
//! One converter thread per channel (each owns a mono `Stream`) writes into its own SPSC ring
//! (rtrb). A sink on a simulated device clock pulls one period at a time from the rings,
//! packs `DSD_U32_LE` frames and discards them, as a push driver would. The run measures:
//!
//! - per-channel speed: seconds of audio converted per second of CPU on that thread;
//! - the worst single push against the audio it covers;
//! - underruns on the device clock, and the smallest ring margin seen while playing;
//! - start-up time to fill the ring (what a start or a seek costs) and the end-to-end latency;
//! - allocations on the sink thread (must be zero) and per push on the converter threads.
//!
//! `--mode max` drains the rings as fast as possible instead, for the throughput ceiling.
//! `--input pass --mult 2048` skips conversion and streams prepared DSD2048 bytes, to check
//! the ring, packer and sink at that data rate (dsd-upsample 0.2 tops out at DSD1024).
//!
//! Throwaway code. Findings: `docs/spikes/s1.md`.

mod alloc;

use std::cell::Cell;
use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dsd_upsample::{InputFormat, Options, Output, Stream};
use rtrb::{Consumer, Producer, RingBuffer};
use s1_sink::{ClockSink, DSD_IDLE, DsdFrame, FrameSource, Period, Sink, StreamSpec, pack_interleaved};

#[global_allocator]
static ALLOC: alloc::Counting = alloc::Counting;

type Res<T> = Result<T, Box<dyn Error + Send + Sync>>;

const CHANNELS: usize = 2;
/// Pushes ignored before counting allocations (the filters fill their history first).
const WARMUP_PUSHES: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Input {
    Dsd64,
    Pcm44,
    Pass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Clock,
    Max,
}

#[derive(Clone, Copy, Debug)]
struct Config {
    input: Input,
    mult: u32,
    seconds: f64,
    block_ms: f64,
    prefill_ms: f64,
    period_ms: f64,
    mode: Mode,
}

/// What one converter thread measured.
#[derive(Debug, Default)]
struct ChanReport {
    pushes: u64,
    compute: Duration,
    worst_push: Duration,
    allocs_after_warmup: u64,
    pushes_after_warmup: u64,
    bytes: u64,
    delay_samples: u64,
}

/// State shared between the converter threads, the sink's source and the main thread.
#[derive(Debug, Default)]
struct Shared {
    produced: [AtomicU64; CHANNELS],
    workers_done: AtomicU64,
    drained: AtomicBool,
    /// Underruns while the converters were still running (real ones).
    underrun_periods: AtomicU64,
    /// Smallest ring fill, in bytes per channel, right after a period was taken.
    min_fill: AtomicU64,
    sink_allocs: AtomicU64,
    playing: AtomicBool,
}

fn out_rate(mult: u32) -> u64 {
    44_100 * u64::from(mult)
}

fn bytes_per_sec(mult: u32) -> f64 {
    out_rate(mult) as f64 / 8.0
}

/// Per-channel input, prepared before timing starts.
enum Prepared {
    Dsd(Vec<u8>),
    Pcm(Vec<f64>),
    Pass(Vec<u8>),
}

fn sine(freq: f64, seconds: f64) -> Vec<f64> {
    let n = (seconds * 44_100.0) as usize;
    let a = 0.5; // -6 dBFS
    (0..n).map(|i| a * (std::f64::consts::TAU * freq * i as f64 / 44_100.0).sin()).collect()
}

fn prepare(cfg: &Config, ch: usize) -> Res<Prepared> {
    let freq = [997.0, 1499.0][ch % 2];
    match cfg.input {
        Input::Pcm44 => Ok(Prepared::Pcm(sine(freq, cfg.seconds))),
        Input::Dsd64 => {
            let pcm = sine(freq, cfg.seconds);
            let mut s =
                Stream::new(InputFormat::Pcm { rate: 44_100 }, 1, &Options::new(Output::Dsd { mult: 64 }))?;
            let mut out = Vec::with_capacity(pcm.len() * 8);
            for b in pcm.chunks(4096) {
                s.push_pcm(&[b], &mut |o| {
                    out.extend_from_slice(&o[0]);
                    Ok(())
                })?;
            }
            s.finish(&mut |o| {
                out.extend_from_slice(&o[0]);
                Ok(())
            })?;
            Ok(Prepared::Dsd(out))
        }
        Input::Pass => {
            // One second of a fixed pseudo-random pattern, repeated.
            let n = bytes_per_sec(cfg.mult) as usize;
            let mut x = 0x2545_f491_4f6c_dd1du64 ^ ch as u64;
            let v = (0..n)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x.to_le_bytes()[0]
                })
                .collect();
            Ok(Prepared::Pass(v))
        }
    }
}

/// Writes all of `bytes`, waiting while the ring is full. Returns the time spent waiting.
fn write_all(prod: &mut Producer<u8>, mut bytes: &[u8]) -> Duration {
    let mut waited = Duration::ZERO;
    loop {
        let (_, rest) = prod.push_partial_slice(bytes);
        bytes = rest;
        if bytes.is_empty() {
            return waited;
        }
        let t = Instant::now();
        std::thread::sleep(Duration::from_micros(500));
        waited += t.elapsed();
    }
}

fn worker(
    cfg: Config,
    ch: usize,
    input: Input2,
    mut prod: Producer<u8>,
    shared: Arc<Shared>,
) -> Res<ChanReport> {
    let mut rep = ChanReport::default();
    let waited = Cell::new(Duration::ZERO);
    let mut emit = |o: &[Vec<u8>]| -> dsd_upsample::Result<()> {
        waited.set(waited.get() + write_all(&mut prod, &o[0]));
        shared.produced[ch].fetch_add(o[0].len() as u64, Ordering::Relaxed);
        Ok(())
    };
    match input {
        Input2::Conv(mut stream, src) => {
            rep.delay_samples = stream.delay();
            let blocks: Vec<Block<'_>> = src.blocks(cfg.block_ms);
            for b in blocks {
                let (w0, t, a0) = (waited.get(), Instant::now(), alloc::thread_allocs());
                match b {
                    Block::Dsd(x) => stream.push_dsd(&[x], &mut emit)?,
                    Block::Pcm(x) => stream.push_pcm(&[x], &mut emit)?,
                }
                timed(&mut rep, waited.get() - w0, t, a0);
            }
            stream.finish(&mut emit)?;
        }
        Input2::Pass(pattern) => {
            let per_block = (bytes_per_sec(cfg.mult) * cfg.block_ms / 1000.0) as usize;
            let total = (bytes_per_sec(cfg.mult) * cfg.seconds) as usize;
            let mut done = 0;
            let mut pos = 0;
            let mut block = vec![0u8; per_block];
            while done < total {
                let (w0, t, a0) = (waited.get(), Instant::now(), alloc::thread_allocs());
                let n = per_block.min(total - done);
                for (i, byte) in block[..n].iter_mut().enumerate() {
                    *byte = pattern[(pos + i) % pattern.len()];
                }
                pos = (pos + n) % pattern.len();
                emit(&[block[..n].to_vec()])?;
                done += n;
                timed(&mut rep, waited.get() - w0, t, a0);
            }
        }
    }
    rep.bytes = shared.produced[ch].load(Ordering::Relaxed);
    shared.workers_done.fetch_add(1, Ordering::Release);
    Ok(rep)
}

/// Books one push: its time minus the time it waited for ring space.
fn timed(rep: &mut ChanReport, waited: Duration, t: Instant, a0: u64) {
    let dt = t.elapsed().saturating_sub(waited);
    rep.compute += dt;
    rep.worst_push = rep.worst_push.max(dt);
    rep.pushes += 1;
    if rep.pushes > WARMUP_PUSHES {
        rep.allocs_after_warmup += alloc::thread_allocs() - a0;
        rep.pushes_after_warmup += 1;
    }
}

/// A worker's input once its stream is built.
enum Input2 {
    Conv(Box<Stream>, Prepared),
    Pass(Vec<u8>),
}

enum Block<'a> {
    Dsd(&'a [u8]),
    Pcm(&'a [f64]),
}

impl Prepared {
    fn blocks(&self, block_ms: f64) -> Vec<Block<'_>> {
        match self {
            Prepared::Dsd(v) => {
                let n = ((2_822_400.0 / 8.0 * block_ms / 1000.0) as usize).max(1);
                v.chunks(n).map(Block::Dsd).collect()
            }
            Prepared::Pcm(v) => {
                let n = ((44_100.0 * block_ms / 1000.0) as usize).max(1);
                v.chunks(n).map(Block::Pcm).collect()
            }
            Prepared::Pass(_) => Vec::new(),
        }
    }
}

/// The sink's source: pulls a period from each channel's ring and packs it.
struct RingSource {
    cons: Vec<Consumer<u8>>,
    scratch: Vec<Vec<u8>>,
    frame: DsdFrame,
    shared: Arc<Shared>,
}

impl FrameSource for RingSource {
    fn fill(&mut self, period: Period<'_, '_>) -> usize {
        let a0 = alloc::thread_allocs();
        let Period::Interleaved(out) = period else {
            return 0;
        };
        let bpc = self.frame.bytes_per_channel();
        let need = out.len() / self.cons.len();
        let mut got = usize::MAX;
        let mut min_left = u64::MAX;
        for (c, s) in self.cons.iter_mut().zip(self.scratch.iter_mut()) {
            let (a, b) = c.pop_partial_slice(&mut s[..need]);
            let n = a.len() + b.len();
            s[n..need].fill(DSD_IDLE);
            got = got.min(n / bpc);
            min_left = min_left.min(c.slots() as u64);
        }
        let chans: [&[u8]; CHANNELS] = [&self.scratch[0][..need], &self.scratch[1][..need]];
        pack_interleaved(self.frame, &chans, out);
        let finished = self.shared.workers_done.load(Ordering::Acquire) == CHANNELS as u64;
        if !finished {
            if self.shared.playing.load(Ordering::Relaxed) {
                self.shared.min_fill.fetch_min(min_left, Ordering::Relaxed);
            }
            if got < need / bpc {
                self.shared.underrun_periods.fetch_add(1, Ordering::Relaxed);
            }
        } else if self.cons.iter().all(|c| c.slots() == 0) {
            self.shared.drained.store(true, Ordering::Release);
        }
        self.shared.sink_allocs.fetch_add(alloc::thread_allocs() - a0, Ordering::Relaxed);
        got
    }
}

#[derive(Debug)]
struct Report {
    cfg: Config,
    chans: Vec<ChanReport>,
    startup: Duration,
    wall: Duration,
    underruns: u64,
    min_margin_ms: f64,
    sink_allocs: u64,
    late_periods: u64,
    max_late: Duration,
    build: Duration,
}

/// The converter threads, the consumer end of each channel's ring, and the slowest
/// `Stream::new`.
type Workers = (Vec<JoinHandle<Res<ChanReport>>>, Vec<Consumer<u8>>, Duration);

fn spawn_workers(cfg: Config, shared: &Arc<Shared>, cap: usize) -> Res<Workers> {
    let mut handles = Vec::new();
    let mut cons = Vec::new();
    let mut build = Duration::ZERO;
    for ch in 0..CHANNELS {
        let input = prepare(&cfg, ch)?;
        let input2 = match (cfg.input, input) {
            (Input::Pass, Prepared::Pass(v)) => Input2::Pass(v),
            (_, p) => {
                let fmt = match cfg.input {
                    Input::Dsd64 => InputFormat::Dsd { rate: 2_822_400 },
                    _ => InputFormat::Pcm { rate: 44_100 },
                };
                let t = Instant::now();
                let s = Stream::new(fmt, 1, &Options::new(Output::Dsd { mult: cfg.mult }))?;
                build = build.max(t.elapsed());
                Input2::Conv(Box::new(s), p)
            }
        };
        let (prod, con) = RingBuffer::<u8>::new(cap);
        cons.push(con);
        let sh = Arc::clone(shared);
        handles.push(
            std::thread::Builder::new()
                .name(format!("convert-{ch}"))
                .spawn(move || worker_entry(cfg, ch, input2, prod, sh))?,
        );
    }
    Ok((handles, cons, build))
}

fn worker_entry(
    cfg: Config,
    ch: usize,
    input: Input2,
    prod: Producer<u8>,
    shared: Arc<Shared>,
) -> Res<ChanReport> {
    let r = worker(cfg, ch, input, prod, Arc::clone(&shared));
    if r.is_err() {
        shared.workers_done.fetch_add(1, Ordering::Release);
    }
    r
}

fn run(cfg: Config) -> Res<Report> {
    let shared = Arc::new(Shared { min_fill: AtomicU64::new(u64::MAX), ..Shared::default() });
    let bps = bytes_per_sec(cfg.mult);
    let prefill = (bps * cfg.prefill_ms / 1000.0) as u64;
    // Room for the prefill, one block of output and the same again of slack.
    let cap = (2 * prefill as usize).max((bps * cfg.block_ms / 1000.0) as usize * 4);
    let frame = DsdFrame::U32Le;
    let period_frames = ((bps * cfg.period_ms / 1000.0) as usize / frame.bytes_per_channel()).max(1);
    let need = period_frames * frame.bytes_per_channel();

    let (handles, cons, build) = spawn_workers(cfg, &shared, cap)?;
    let t0 = Instant::now();
    while shared.produced.iter().any(|p| p.load(Ordering::Relaxed) < prefill)
        && shared.workers_done.load(Ordering::Acquire) < CHANNELS as u64
    {
        std::thread::sleep(Duration::from_micros(200));
    }
    let startup = t0.elapsed();
    shared.playing.store(true, Ordering::Relaxed);
    let mut source = Box::new(RingSource {
        cons,
        scratch: vec![vec![0u8; need]; CHANNELS],
        frame,
        shared: Arc::clone(&shared),
    });
    let (mut late_periods, mut max_late) = (0, Duration::ZERO);
    match cfg.mode {
        Mode::Clock => {
            let mut sink = ClockSink::new(period_frames, 2);
            sink.negotiate(&StreamSpec { dsd_rate: (out_rate(cfg.mult)) as u32, channels: CHANNELS as u16 })?;
            sink.start(source)?;
            while !shared.drained.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(20));
            }
            sink.stop()?;
            let st = sink.stats();
            late_periods = st.late_periods.load(Ordering::Relaxed);
            max_late = Duration::from_nanos(st.max_late_ns.load(Ordering::Relaxed));
        }
        Mode::Max => {
            let mut buf = vec![0u8; need * CHANNELS];
            while !shared.drained.load(Ordering::Acquire) {
                if source.cons.iter().all(|c| c.slots() >= need)
                    || shared.workers_done.load(Ordering::Acquire) == CHANNELS as u64
                {
                    source.fill(Period::Interleaved(&mut buf));
                } else {
                    std::thread::yield_now();
                }
            }
        }
    }
    let wall = t0.elapsed();
    let mut chans = Vec::new();
    for h in handles {
        chans.push(h.join().map_err(|_| "converter thread panicked")??);
    }
    let min_fill = shared.min_fill.load(Ordering::Relaxed);
    Ok(Report {
        cfg,
        chans,
        startup,
        wall,
        underruns: if cfg.mode == Mode::Clock { shared.underrun_periods.load(Ordering::Relaxed) } else { 0 },
        min_margin_ms: if min_fill == u64::MAX { f64::NAN } else { min_fill as f64 / bps * 1000.0 },
        sink_allocs: shared.sink_allocs.load(Ordering::Relaxed),
        late_periods,
        max_late,
        build,
    })
}

fn input_name(i: Input) -> &'static str {
    match i {
        Input::Dsd64 => "DSD64",
        Input::Pcm44 => "PCM 44.1k",
        Input::Pass => "pass-through",
    }
}

fn print_header() {
    println!(
        "| input | output | mode | speed per channel thread (x real time) | worst push / its audio | \
         underruns | min ring margin | Stream::new | start-up | latency | sink allocs | allocs per push | late wake-ups (max) |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|");
}

fn print_row(r: &Report) {
    let audio_s = r.cfg.seconds;
    let speeds: Vec<String> =
        r.chans.iter().map(|c| format!("{:.2}", audio_s / c.compute.as_secs_f64().max(1e-9))).collect();
    let worst = r.chans.iter().map(|c| c.worst_push).max().unwrap_or_default();
    let delay = r.chans.iter().map(|c| c.delay_samples).max().unwrap_or(0) as f64
        / out_rate(r.cfg.mult) as f64
        * 1000.0;
    let allocs: f64 = r
        .chans
        .iter()
        .map(|c| c.allocs_after_warmup as f64 / c.pushes_after_warmup.max(1) as f64)
        .sum::<f64>()
        / r.chans.len() as f64;
    let mode = match r.cfg.mode {
        Mode::Clock => format!("clock {} ms", r.cfg.period_ms),
        Mode::Max => format!("max ({:.2}x wall)", audio_s / r.wall.as_secs_f64()),
    };
    println!(
        "| {} | DSD{} | {} | {} | {:.2} | {} | {} | {:.0} ms | {:.0} ms | {:.0} ms | {} | {:.1} | {} ({:.2} ms) |",
        input_name(r.cfg.input),
        r.cfg.mult,
        mode,
        speeds.join(" / "),
        worst.as_secs_f64() / (r.cfg.block_ms / 1000.0),
        r.underruns,
        if r.cfg.mode == Mode::Clock { format!("{:.0} ms", r.min_margin_ms) } else { "-".into() },
        r.build.as_secs_f64() * 1000.0,
        r.startup.as_secs_f64() * 1000.0,
        r.cfg.prefill_ms + delay + 2.0 * r.cfg.period_ms,
        r.sink_allocs,
        allocs,
        r.late_periods,
        r.max_late.as_secs_f64() * 1000.0,
    );
}

fn parse_args() -> Res<(Vec<Config>, bool)> {
    let mut base = Config {
        input: Input::Dsd64,
        mult: 1024,
        seconds: 20.0,
        block_ms: 10.0,
        prefill_ms: 500.0,
        period_ms: 5.0,
        mode: Mode::Clock,
    };
    let (mut inputs, mut mults, mut modes) = (Vec::new(), Vec::new(), Vec::new());
    let mut header = true;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--input" => inputs.push(match val()?.as_str() {
                "dsd64" => Input::Dsd64,
                "pcm44" => Input::Pcm44,
                "pass" => Input::Pass,
                v => return Err(format!("unknown input {v}").into()),
            }),
            "--mult" => mults.push(val()?.parse()?),
            "--mode" => modes.push(match val()?.as_str() {
                "clock" => Mode::Clock,
                "max" => Mode::Max,
                v => return Err(format!("unknown mode {v}").into()),
            }),
            "--seconds" => base.seconds = val()?.parse()?,
            "--block-ms" => base.block_ms = val()?.parse()?,
            "--prefill-ms" => base.prefill_ms = val()?.parse()?,
            "--period-ms" => base.period_ms = val()?.parse()?,
            "--no-header" => header = false,
            _ => return Err(format!("unknown argument {a}").into()),
        }
    }
    if inputs.is_empty() {
        inputs = vec![Input::Dsd64, Input::Pcm44];
    }
    if mults.is_empty() {
        mults = vec![512, 1024];
    }
    if modes.is_empty() {
        modes = vec![Mode::Max, Mode::Clock];
    }
    let mut cfgs = Vec::new();
    for &input in &inputs {
        for &mult in &mults {
            if (input == Input::Pass) != (mult == 2048) {
                continue;
            }
            for &mode in &modes {
                cfgs.push(Config { input, mult, mode, ..base });
            }
        }
    }
    Ok((cfgs, header))
}

fn main() -> Res<()> {
    let (cfgs, header) = parse_args()?;
    if cfgs.is_empty() {
        return Err("nothing to run (pass-through runs only at --mult 2048, conversion only below)".into());
    }
    if header {
        print_header();
    }
    for cfg in cfgs {
        print_row(&run(cfg)?);
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;

    fn convert(fmt: InputFormat, chans: &[Prepared], n_streams: usize, dither: bool) -> Vec<Vec<u8>> {
        let mut o = Options::new(Output::Dsd { mult: 128 });
        o.dither = dither;
        let per = chans.len() / n_streams;
        let mut out = vec![Vec::new(); chans.len()];
        for (k, group) in chans.chunks(per).enumerate() {
            let mut s = Stream::new(fmt, per as u16, &o).unwrap();
            let mut emit = |b: &[Vec<u8>]| {
                for (i, v) in b.iter().enumerate() {
                    out[k * per + i].extend_from_slice(v);
                }
                Ok(())
            };
            match &group[0] {
                Prepared::Dsd(_) => {
                    let v: Vec<&[u8]> = group
                        .iter()
                        .map(|p| if let Prepared::Dsd(v) = p { &v[..] } else { &[][..] })
                        .collect();
                    s.push_dsd(&v, &mut emit).unwrap();
                }
                _ => {
                    let v: Vec<&[f64]> = group
                        .iter()
                        .map(|p| if let Prepared::Pcm(v) = p { &v[..] } else { &[][..] })
                        .collect();
                    s.push_pcm(&v, &mut emit).unwrap();
                }
            }
            s.finish(&mut emit).unwrap();
        }
        out
    }

    /// The engine runs one mono Stream per channel thread; it must give the bytes of one
    /// stereo Stream, or file conversion and live playback would differ. It does without
    /// dither. With dither it does not: the dither generator is seeded by the channel's index
    /// in its Stream, so every mono Stream gets channel 0's sequence (room correction picks its
    /// taps the same way). A U1 requirement: build channel `c` of an `n`-channel stream.
    #[test]
    fn mono_streams_match_one_stereo_stream() {
        for input in [Input::Dsd64, Input::Pcm44] {
            let cfg = Config {
                input,
                mult: 128,
                seconds: 0.2,
                block_ms: 10.0,
                prefill_ms: 0.0,
                period_ms: 5.0,
                mode: Mode::Max,
            };
            let chans = [prepare(&cfg, 0).unwrap(), prepare(&cfg, 1).unwrap()];
            let fmt = match input {
                Input::Dsd64 => InputFormat::Dsd { rate: 2_822_400 },
                _ => InputFormat::Pcm { rate: 44_100 },
            };
            for dither in [false, true] {
                let one = convert(fmt, &chans, 1, dither);
                let two = convert(fmt, &chans, 2, dither);
                assert_eq!(one[0], two[0], "{input:?} dither {dither}: left");
                assert_eq!(one[1] == two[1], !dither, "{input:?} dither {dither}: right");
            }
        }
    }
}
