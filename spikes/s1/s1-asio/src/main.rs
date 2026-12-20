// SPDX-License-Identifier: GPL-3.0-or-later
//! S1 spike (#26): a throwaway ASIO player on ndsd-asio-sys.
//!
//! It loads an ASIO driver (FlexASIO by default), asks it to switch to DSD with
//! `ASIOFuture(kAsioCanDoIoFormat / kAsioSetIoFormat, kASIODSDFormat)` and reports the answer,
//! then plays a PCM tone through ASIO's callback model for a few seconds, pulling each half
//! buffer from an `s1_sink::FrameSource` in planar layout, and measures the callback.
//!
//! Windows only. Findings: `docs/spikes/s1.md`.

#[cfg(windows)]
mod alloc;
#[cfg(windows)]
mod win;

#[cfg(windows)]
#[global_allocator]
static ALLOC: alloc::Counting = alloc::Counting;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    win::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("s1-asio runs on Windows only");
}
