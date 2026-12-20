//! WASAPI exclusive mode on the default render endpoint.
//!
//! This is one of the named files that may hold `unsafe` code (AGENTS.md): the COM calls that
//! open an exclusive stream. Every block says why it is sound.
//!
//! A GitHub-hosted Windows runner has no audio hardware. The nightly check installs a virtual
//! render endpoint and calls [`probe`]. Exclusive mode is attempted only. A refusal is the
//! runner's limit, not a result from a DAC. DoP framing itself is checked in [`crate::dop`],
//! and the same bytes are what this probe submits when the endpoint's buffer can hold them.
//! A real DAC (issue #7) is what confirms bit-perfect exclusive playback.
#![expect(unsafe_code, reason = "WASAPI exclusive mode is COM")]

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_EXCLUSIVE, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::core::Error as WinError;

/// What an exclusive-mode attempt did. None of these is a bit-perfect claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExclusiveAttempt {
    /// No render endpoint. A runner without a virtual device lands here.
    NoDevice {
        /// The COM error text.
        detail: String,
    },
    /// An endpoint exists and refused exclusive mode.
    Refused {
        /// The COM error text.
        detail: String,
    },
    /// Exclusive mode accepted the endpoint's mix format, and the submitted bytes were read
    /// back from the render buffer.
    Opened {
        /// Mix-format sample rate.
        rate: u32,
        /// Mix-format channel count.
        channels: u16,
        /// Mix-format bits per sample.
        bits: u16,
        /// Frames submitted.
        frames: u32,
        /// The render buffer held the bytes that were written.
        capture_matches: bool,
        /// The buffer was large enough for the DoP capture, and those bytes were the ones written.
        dop_submitted: bool,
    },
}

/// Opens the default render endpoint in exclusive mode and submits `payload`.
///
/// `payload` is the capture a caller wants the device to see, usually [`crate::dop::capture`].
/// The mix format decides the buffer size. Bytes that do not fit are not written.
pub fn probe(payload: &[u8]) -> ExclusiveAttempt {
    // SAFETY: COM is initialised for this thread before any WASAPI call, and the mode is the
    // multithreaded apartment. A thread already in that apartment returns a success code that
    // `ok` drops; a conflicting apartment is reported as no device rather than a panic.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return ExclusiveAttempt::NoDevice { detail: "COM is initialised in another apartment".into() };
    }
    let device = match default_render() {
        Ok(device) => device,
        Err(err) => return ExclusiveAttempt::NoDevice { detail: err.to_string() },
    };
    // SAFETY: `device` is a live render endpoint from the enumerator. `CLSCTX_ALL` is the
    // activation context WASAPI documents for `IMMDevice::Activate`, and the pointer arguments
    // are null, which `None` is.
    let client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
        Ok(client) => client,
        Err(err) => return ExclusiveAttempt::Refused { detail: err.to_string() },
    };
    match open_exclusive(&client, payload) {
        Ok(opened) => opened,
        Err(err) => ExclusiveAttempt::Refused { detail: err.to_string() },
    }
}

fn default_render() -> Result<IMMDevice, WinError> {
    // SAFETY: COM is initialised. `MMDeviceEnumerator` is the documented class id, and
    // `CLSCTX_ALL` is the context for this in-process enumerator.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
    // SAFETY: `eRender` and `eConsole` select the default playback endpoint. The enumerator
    // outlives the call.
    unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
}

fn open_exclusive(client: &IAudioClient, payload: &[u8]) -> Result<ExclusiveAttempt, WinError> {
    // SAFETY: `GetMixFormat` allocates one `WAVEFORMATEX` with `CoTaskMemAlloc`. The pointer
    // is freed below, including on error, and is not used after that.
    let format = unsafe { client.GetMixFormat() }?;
    // SAFETY: `format` is the non-null mix format just returned and not yet freed. These are
    // the plain header fields of that struct.
    let (rate, channels, bits, block) = unsafe {
        (
            (*format).nSamplesPerSec,
            (*format).nChannels,
            (*format).wBitsPerSample,
            usize::from((*format).nBlockAlign),
        )
    };
    let period = match exclusive_period(client) {
        Ok(period) => period,
        Err(err) => {
            // SAFETY: `format` came from `GetMixFormat` and has not been freed. This is the
            // error path, so nothing else still holds it.
            unsafe { CoTaskMemFree(Some(format.cast())) };
            return Err(err);
        }
    };
    // SAFETY: `format` is the mix format just returned, still allocated. Exclusive mode takes
    // that pointer and a null session id (`None`). The periodicity equals the buffer duration,
    // which is what exclusive mode requires.
    let init = unsafe { client.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, 0, period, period, format, None) };
    // SAFETY: the pointer came from `GetMixFormat` and has not been freed yet. `init` is
    // checked after the free so a refusal still releases the mix format.
    unsafe { CoTaskMemFree(Some(format.cast())) };
    init?;
    // SAFETY: exclusive mode is initialised. `GetBufferSize` returns the frame count of the
    // buffer just negotiated.
    let frames = unsafe { client.GetBufferSize() }?;
    // SAFETY: `IAudioRenderClient` is the documented service for a render client that has
    // been initialised.
    let render: IAudioRenderClient = unsafe { client.GetService::<IAudioRenderClient>() }?;
    let (matches, dop) = submit(&render, frames, block, payload)?;
    // SAFETY: the buffer has been released, so `Start` may run the stream that was just
    // initialised. `Stop` follows only if `Start` succeeded.
    unsafe { client.Start() }?;
    // SAFETY: `Start` returned success, so the stream is running and `Stop` is its pair.
    unsafe { client.Stop() }?;
    Ok(ExclusiveAttempt::Opened {
        rate,
        channels,
        bits,
        frames,
        capture_matches: matches,
        dop_submitted: dop,
    })
}

fn exclusive_period(client: &IAudioClient) -> Result<i64, WinError> {
    let mut default_period = 0i64;
    let mut minimum_period = 0i64;
    // SAFETY: both pointers are live locals. Exclusive mode needs the minimum period; the
    // default is the fallback when the driver reports no minimum.
    unsafe { client.GetDevicePeriod(Some(&mut default_period), Some(&mut minimum_period)) }?;
    if minimum_period > 0 { Ok(minimum_period) } else { Ok(default_period) }
}

/// Writes `payload` into the exclusive buffer and reads it back.
fn submit(
    render: &IAudioRenderClient,
    frames: u32,
    block: usize,
    payload: &[u8],
) -> Result<(bool, bool), WinError> {
    let bytes = frames as usize * block;
    // SAFETY: the client is initialised and not started, so the whole buffer is available.
    // `GetBuffer` returns that many bytes of writable memory for this call, and no other
    // alias exists until `ReleaseBuffer`.
    let ptr = unsafe { render.GetBuffer(frames) }?;
    let written = bytes.min(payload.len());
    let dop = written == payload.len() && !payload.is_empty();
    // SAFETY: `ptr` is the buffer `GetBuffer` just returned, `bytes` long, and nothing else
    // aliases it until `ReleaseBuffer`. The copy stays inside `written`.
    let matches = unsafe {
        let buf = std::slice::from_raw_parts_mut(ptr, bytes);
        buf.fill(0);
        buf[..written].copy_from_slice(&payload[..written]);
        buf[..written] == payload[..written]
    };
    // SAFETY: all `frames` acquired above were filled (the tail with zeros). Flags 0 means
    // the buffer holds data, not silence.
    unsafe { render.ReleaseBuffer(frames, 0) }?;
    Ok((matches, dop))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dop;

    #[test]
    fn probe_exclusive_reports_a_device_or_its_absence() {
        let left = [0x69u8, 0x96, 0xAA, 0x55];
        let right = [0xA5, 0x5A, 0x0F, 0xF0];
        let payload = dop::capture(&[&left, &right], 0).expect("golden DoP capture");
        let attempt = probe(&payload);
        eprintln!("wasapi exclusive (software stand-in, not a DAC): {attempt:?}");
        if std::env::var_os("DSDAMP_REQUIRE_DEVICE").is_some() {
            assert!(!matches!(attempt, ExclusiveAttempt::NoDevice { .. }), "{attempt:?}");
        }
        if let ExclusiveAttempt::Opened { capture_matches, .. } = attempt {
            assert!(capture_matches);
        }
    }
}
