// SPDX-License-Identifier: GPL-3.0-or-later
//! The Windows side of the ASIO spike. The `unsafe` here is FFI into the ASIO SDK.
#![expect(unsafe_code, reason = "ASIO driver FFI: ASIOFuture and the driver's raw channel buffers")]

use std::ffi::c_void;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ndsd_asio_sys as sys;
use s1_sink::{FrameSource, Period};

use crate::alloc;

// From the ASIO SDK's asio.h (ASIOFuture selectors and ASIOIoFormatType). Defined here so the
// spike does not depend on how bindgen names anonymous enum members.
const K_ASIO_SET_IO_FORMAT: i32 = 0x2311_1961;
const K_ASIO_GET_IO_FORMAT: i32 = 0x2311_1983;
const K_ASIO_CAN_DO_IO_FORMAT: i32 = 0x2311_2004;
const K_ASIO_PCM_FORMAT: i32 = 0;
const K_ASIO_DSD_FORMAT: i32 = 1;

/// `ASIOIoFormat`: a format type followed by reserved bytes, 512 bytes in all.
#[repr(C)]
struct IoFormat {
    format_type: i32,
    future: [u8; 508],
}

fn ase_name(e: i32) -> String {
    match e {
        0 => "ASE_OK".into(),
        0x3f48_47a0 => "ASE_SUCCESS".into(),
        -1000 => "ASE_NotPresent".into(),
        -999 => "ASE_HWMalfunction".into(),
        -998 => "ASE_InvalidParameter".into(),
        -997 => "ASE_InvalidMode".into(),
        -996 => "ASE_SPNotAdvancing".into(),
        -995 => "ASE_NoClock".into(),
        -994 => "ASE_NoMemory".into(),
        x => format!("{x}"),
    }
}

fn future(selector: i32, format_type: i32) -> (i32, i32) {
    let mut f = IoFormat { format_type, future: [0; 508] };
    // SAFETY: a driver is loaded and initialised (load_driver succeeded); ASIOFuture with the
    // IoFormat selectors reads and may write one ASIOIoFormat, which `f` is (repr(C), 512
    // bytes, as in asio.h), and the pointer is valid for the duration of the call.
    let r = unsafe { sys::asio_import::ASIOFuture(selector, (&raw mut f).cast::<c_void>()) };
    (r, f.format_type)
}

/// Asks the driver about DSD mode and reports each answer. Returns true if DSD mode was
/// entered (it is switched back to PCM before returning).
fn probe_dsd() -> bool {
    let (can, _) = future(K_ASIO_CAN_DO_IO_FORMAT, K_ASIO_DSD_FORMAT);
    println!("ASIOFuture(kAsioCanDoIoFormat, DSD) = {}", ase_name(can));
    let (get, cur) = future(K_ASIO_GET_IO_FORMAT, -1);
    println!("ASIOFuture(kAsioGetIoFormat) = {} (format type {cur})", ase_name(get));
    let (set, _) = future(K_ASIO_SET_IO_FORMAT, K_ASIO_DSD_FORMAT);
    println!("ASIOFuture(kAsioSetIoFormat, DSD) = {}", ase_name(set));
    let entered = set == 0x3f48_47a0 || set == 0;
    if entered {
        let (back, _) = future(K_ASIO_SET_IO_FORMAT, K_ASIO_PCM_FORMAT);
        println!("ASIOFuture(kAsioSetIoFormat, PCM) = {}", ase_name(back));
    } else {
        println!("DSD mode refused; the driver stays in PCM (expected for a software driver)");
    }
    entered
}

/// A planar tone in the driver's sample type, through the draft `FrameSource` interface.
struct Tone {
    phase: [f64; 2],
    step: [f64; 2],
    float: bool,
    bytes: usize,
}

impl FrameSource for Tone {
    fn fill(&mut self, period: Period<'_, '_>) -> usize {
        let Period::Planar(chans) = period else { return 0 };
        let mut frames = 0;
        for (c, buf) in chans.iter_mut().enumerate() {
            let (p, s) = (&mut self.phase[c % 2], self.step[c % 2]);
            frames = buf.len() / self.bytes;
            for out in buf.chunks_exact_mut(self.bytes) {
                let x = 0.1 * p.sin();
                *p = (*p + s) % std::f64::consts::TAU;
                if self.float {
                    out.copy_from_slice(&(x as f32).to_le_bytes());
                } else {
                    out.copy_from_slice(&((x * f64::from(i32::MAX)) as i32).to_le_bytes());
                }
            }
        }
        frames
    }
}

#[derive(Debug, Default)]
struct CbStats {
    calls: AtomicU64,
    allocs: AtomicU64,
    max_fill_ns: AtomicU64,
    min_gap_ns: AtomicU64,
    max_gap_ns: AtomicU64,
}

/// Raw pointers of the driver's double buffers: [half][channel].
struct Buffers(Vec<[usize; 2]>);

fn play_pcm(driver: &sys::Driver, seconds: u64) -> Result<(), String> {
    let rate = driver.sample_rate().map_err(|e| format!("sample rate: {e:?}"))?;
    let ty = driver.output_data_type().map_err(|e| format!("output type: {e:?}"))?;
    println!("PCM output: {rate} Hz, sample type {ty:?}");
    let (float, bytes) = match ty {
        sys::AsioSampleType::ASIOSTFloat32LSB => (true, 4),
        sys::AsioSampleType::ASIOSTInt32LSB => (false, 4),
        other => return Err(format!("the spike does not write {other:?}")),
    };
    let streams =
        driver.prepare_output_stream(None, 2, None).map_err(|e| format!("create buffers: {e:?}"))?;
    let out = streams.output.ok_or("no output stream")?;
    let frames = usize::try_from(out.buffer_size).map_err(|e| e.to_string())?;
    println!("buffer: {frames} frames per half ({:.2} ms)", frames as f64 / rate * 1000.0);
    let bufs =
        Buffers(out.buffer_infos.iter().map(|b| [b.buffers[0] as usize, b.buffers[1] as usize]).collect());
    let mut tone = Tone {
        phase: [0.0; 2],
        step: [std::f64::consts::TAU * 997.0 / rate, std::f64::consts::TAU * 1499.0 / rate],
        float,
        bytes,
    };
    // One second of the pattern, prepared before the callback. The callback only copies it.
    // The read-back is the byte-exact check FlexASIO allows: the driver buffer, not a DAC.
    let pattern_frames = rate.round() as usize;
    let mut left = vec![0u8; pattern_frames * bytes];
    let mut right = vec![0u8; pattern_frames * bytes];
    {
        let mut slices: [&mut [u8]; 2] = [left.as_mut_slice(), right.as_mut_slice()];
        tone.fill(Period::Planar(&mut slices));
    }
    if left.is_empty() {
        return Err("sample rate was 0; no pattern to compare".into());
    }
    let pattern = [left, right];
    println!("prepared pattern, channel 0, first 8 bytes: {:02x?}", &pattern[0][..8.min(pattern[0].len())]);
    let mismatch = Arc::new(AtomicU64::new(0));
    let compared = Arc::new(AtomicU64::new(0));
    let stats = Arc::new(CbStats { min_gap_ns: AtomicU64::new(u64::MAX), ..CbStats::default() });
    let st = Arc::clone(&stats);
    let bad = Arc::clone(&mismatch);
    let seen = Arc::clone(&compared);
    let mut last = None::<Instant>;
    let mut cursor = 0usize;
    driver.add_callback(move |info: &sys::CallbackInfo| {
        let t = Instant::now();
        let a0 = alloc::thread_allocs();
        if let Some(l) = last.replace(t) {
            let gap = u64::try_from(t.duration_since(l).as_nanos()).unwrap_or(u64::MAX);
            st.min_gap_ns.fetch_min(gap, Ordering::Relaxed);
            st.max_gap_ns.fetch_max(gap, Ordering::Relaxed);
        }
        let half = usize::from(info.buffer_index != 0);
        let mut slices: [&mut [u8]; 2] = [&mut [], &mut []];
        for (slot, b) in slices.iter_mut().zip(&bufs.0) {
            // SAFETY: ASIO hands the host this half of each channel's double buffer for the
            // duration of the callback; it is `frames * bytes` bytes long (the size passed to
            // ASIOCreateBuffers and the sample type's width), and no other slice aliases it.
            *slot = unsafe { std::slice::from_raw_parts_mut(b[half] as *mut u8, frames * bytes) };
        }
        let mut bad_here = 0u64;
        let mut seen_here = 0u64;
        for (channel, slot) in slices.iter_mut().enumerate().take(pattern.len()) {
            let src = &pattern[channel];
            for (i, byte) in slot.iter_mut().enumerate() {
                let expect = src[(cursor + i) % src.len()];
                *byte = expect;
                seen_here += 1;
                // SAFETY: `byte` is one byte of the driver buffer for this callback. A volatile
                // read keeps the compare in a release build, so it checks the buffer and not
                // the value just written in a register.
                let got = unsafe { std::ptr::read_volatile(byte) };
                if got != expect {
                    bad_here += 1;
                }
            }
        }
        if let Some(first) = slices.first() {
            cursor = (cursor + first.len()) % pattern[0].len().max(1);
        }
        bad.fetch_add(bad_here, Ordering::Relaxed);
        seen.fetch_add(seen_here, Ordering::Relaxed);
        st.allocs.fetch_add(alloc::thread_allocs() - a0, Ordering::Relaxed);
        st.max_fill_ns
            .fetch_max(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
        st.calls.fetch_add(1, Ordering::Relaxed);
    });
    driver.start().map_err(|e| format!("start: {e:?}"))?;
    std::thread::sleep(Duration::from_secs(seconds));
    driver.stop().map_err(|e| format!("stop: {e:?}"))?;
    let calls = stats.calls.load(Ordering::Relaxed);
    let want = seconds as f64 * rate / frames as f64;
    println!(
        "callbacks: {calls} in {seconds} s (nominal {want:.0}); allocations in callbacks: {}; \
         slowest fill {:.3} ms; gap between callbacks {:.3} to {:.3} ms (nominal {:.3} ms)",
        stats.allocs.load(Ordering::Relaxed),
        stats.max_fill_ns.load(Ordering::Relaxed) as f64 / 1e6,
        stats.min_gap_ns.load(Ordering::Relaxed) as f64 / 1e6,
        stats.max_gap_ns.load(Ordering::Relaxed) as f64 / 1e6,
        frames as f64 / rate * 1000.0,
    );
    let mismatches = mismatch.load(Ordering::Relaxed);
    let bytes_compared = compared.load(Ordering::Relaxed);
    println!(
        "capture compared: {bytes_compared} bytes, mismatches: {mismatches} (callback buffer, not a DAC loopback)"
    );
    if calls == 0 {
        return Err("the driver never called back".into());
    }
    if bytes_compared == 0 || mismatches != 0 {
        return Err(format!("capture mismatch: {mismatches} of {bytes_compared}"));
    }
    println!("capture match: yes");
    Ok(())
}

pub fn main() -> ExitCode {
    let want = std::env::args().nth(1);
    let asio = sys::Asio::new();
    let names = asio.driver_names();
    println!("ASIO drivers: {names:?}");
    let Some(name) = want
        .or_else(|| names.iter().find(|n| n.contains("FlexASIO")).cloned())
        .or_else(|| names.first().cloned())
    else {
        println!("no ASIO driver installed");
        return ExitCode::from(2);
    };
    let driver = match asio.load_driver(&name) {
        Ok(d) => d,
        Err(e) => {
            println!("loading {name}: {e:?}");
            return ExitCode::from(3);
        }
    };
    println!("loaded {name}: channels {:?}, buffer sizes {:?}", driver.channels(), driver.buffersize_range());
    let dsd = probe_dsd();
    println!("DSD mode entered: {dsd}");
    let seconds = std::env::var("S1_ASIO_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n: &u64| *n > 0)
        .unwrap_or(5);
    match play_pcm(&driver, seconds) {
        Ok(()) => ExitCode::SUCCESS,
        // 4: the callback ran and the buffer did not match. That is our bug, not a refusal.
        Err(e) if e.starts_with("capture") => {
            println!("PCM playback: {e}");
            ExitCode::from(4)
        }
        // 5: the driver did not open or did not call back. The simulated-DAC job may retry
        // shared mode. A capture mismatch must not take this path.
        Err(e) => {
            println!("PCM playback: {e}");
            ExitCode::from(5)
        }
    }
}
