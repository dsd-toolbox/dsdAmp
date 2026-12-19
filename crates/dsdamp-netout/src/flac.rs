//! 24-bit FLAC encoding with libFLAC (through libflac-sys) into any seekable writer.
//!
//! This is one of the named files that may hold `unsafe` code (AGENTS.md): the FFI calls to
//! libFLAC's stream encoder and its three callbacks. Every block says why it is sound.
#![expect(unsafe_code, reason = "FFI to libFLAC's stream encoder")]

use crate::error::{Error, Result};
use libflac_sys as ffi;
use std::ffi::c_void;
use std::io::{Seek, SeekFrom, Write};

/// What libFLAC writes into: the caller's writer, and the first I/O error, if any.
struct Client<W> {
    out: W,
    error: Option<std::io::Error>,
}

/// A FLAC encoder writing 24-bit samples into `W`. Call [`FlacWriter::finish`]; dropping
/// it unfinished leaves an incomplete file.
pub struct FlacWriter<W: Write + Seek> {
    enc: *mut ffi::FLAC__StreamEncoder,
    /// Boxed so its address, given to libFLAC as `client_data`, stays put; `None` only after
    /// `finish` has deleted the encoder.
    client: Option<Box<Client<W>>>,
    channels: usize,
}

impl<W: Write + Seek> std::fmt::Debug for FlacWriter<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlacWriter").field("channels", &self.channels).finish_non_exhaustive()
    }
}

// SAFETY: the encoder is owned by this value alone and libFLAC keeps no thread-local state for
// it, so moving it to another thread is sound when `W` may move.
unsafe impl<W: Write + Seek + Send> Send for FlacWriter<W> {}

unsafe extern "C" fn write_cb<W: Write + Seek>(
    _enc: *const ffi::FLAC__StreamEncoder,
    buffer: *const ffi::FLAC__byte,
    bytes: usize,
    _samples: u32,
    _frame: u32,
    client: *mut c_void,
) -> ffi::FLAC__StreamEncoderWriteStatus {
    // SAFETY: `client` is the `Box<Client<W>>` given to init_stream, alive and not otherwise
    // borrowed while libFLAC runs a call on this encoder; `buffer` holds `bytes` bytes.
    let (c, data) = unsafe { (&mut *client.cast::<Client<W>>(), std::slice::from_raw_parts(buffer, bytes)) };
    match c.out.write_all(data) {
        Ok(()) => ffi::FLAC__STREAM_ENCODER_WRITE_STATUS_OK,
        Err(e) => {
            c.error.get_or_insert(e);
            ffi::FLAC__STREAM_ENCODER_WRITE_STATUS_FATAL_ERROR
        }
    }
}

unsafe extern "C" fn seek_cb<W: Write + Seek>(
    _enc: *const ffi::FLAC__StreamEncoder,
    offset: ffi::FLAC__uint64,
    client: *mut c_void,
) -> ffi::FLAC__StreamEncoderSeekStatus {
    // SAFETY: as in `write_cb`.
    let c = unsafe { &mut *client.cast::<Client<W>>() };
    match c.out.seek(SeekFrom::Start(offset)) {
        Ok(_) => ffi::FLAC__STREAM_ENCODER_SEEK_STATUS_OK,
        Err(e) => {
            c.error.get_or_insert(e);
            ffi::FLAC__STREAM_ENCODER_SEEK_STATUS_ERROR
        }
    }
}

unsafe extern "C" fn tell_cb<W: Write + Seek>(
    _enc: *const ffi::FLAC__StreamEncoder,
    offset: *mut ffi::FLAC__uint64,
    client: *mut c_void,
) -> ffi::FLAC__StreamEncoderTellStatus {
    // SAFETY: as in `write_cb`; `offset` points to a u64 libFLAC owns for this call.
    let c = unsafe { &mut *client.cast::<Client<W>>() };
    match c.out.stream_position() {
        Ok(p) => {
            // SAFETY: see above.
            unsafe { *offset = p };
            ffi::FLAC__STREAM_ENCODER_TELL_STATUS_OK
        }
        Err(e) => {
            c.error.get_or_insert(e);
            ffi::FLAC__STREAM_ENCODER_TELL_STATUS_ERROR
        }
    }
}

impl<W: Write + Seek> FlacWriter<W> {
    /// An encoder for `channels` channels (1 to 8) of 24-bit samples at `rate` Hz, writing to
    /// `out`; `frames` is the exact length if known (it goes into STREAMINFO up front).
    pub fn new(out: W, channels: u16, rate: u32, frames: Option<u64>) -> Result<FlacWriter<W>> {
        if !(1..=8).contains(&channels) || !(1..=655_350).contains(&rate) {
            return Err(Error::Encode(format!("{channels} channels at {rate} Hz")));
        }
        // SAFETY: plain constructor; a null return is handled.
        let enc = unsafe { ffi::FLAC__stream_encoder_new() };
        if enc.is_null() {
            return Err(Error::Encode("libFLAC could not allocate an encoder".to_owned()));
        }
        let mut client = Box::new(Client { out, error: None });
        let client_ptr = std::ptr::from_mut::<Client<W>>(&mut *client).cast::<c_void>();
        let w = FlacWriter { enc, client: Some(client), channels: channels.into() };
        // SAFETY: `enc` is a valid, uninitialised encoder; setters only store values.
        let ok = unsafe {
            ffi::FLAC__stream_encoder_set_channels(enc, u32::from(channels)) != 0
                && ffi::FLAC__stream_encoder_set_bits_per_sample(enc, 24) != 0
                && ffi::FLAC__stream_encoder_set_sample_rate(enc, rate) != 0
                && ffi::FLAC__stream_encoder_set_compression_level(enc, 5) != 0
                && ffi::FLAC__stream_encoder_set_total_samples_estimate(enc, frames.unwrap_or(0)) != 0
        };
        if !ok {
            return Err(Error::Encode("libFLAC refused the settings".to_owned()));
        }
        // SAFETY: `enc` is valid; the callbacks match libFLAC's signatures and cast
        // `client_data` back to the `Client<W>` that `w.client` keeps alive for the
        // encoder's lifetime (the encoder is deleted in `Drop` before the box is freed).
        let status = unsafe {
            ffi::FLAC__stream_encoder_init_stream(
                enc,
                Some(write_cb::<W>),
                Some(seek_cb::<W>),
                Some(tell_cb::<W>),
                None,
                client_ptr,
            )
        };
        if status != ffi::FLAC__STREAM_ENCODER_INIT_STATUS_OK {
            return Err(Error::Encode(format!("libFLAC init status {status}")));
        }
        Ok(w)
    }

    /// Encodes interleaved 24-bit samples (whole frames).
    pub fn write(&mut self, samples: &[i32]) -> Result<()> {
        let frames = samples.len() / self.channels;
        for chunk in samples[..frames * self.channels].chunks(1 << 16) {
            let n = u32::try_from(chunk.len() / self.channels).unwrap_or(u32::MAX);
            // SAFETY: `enc` is initialised; `chunk` holds `n * channels` samples, all within
            // 24 bits (the caller clamps), as libFLAC requires.
            let ok = unsafe { ffi::FLAC__stream_encoder_process_interleaved(self.enc, chunk.as_ptr(), n) };
            if ok == 0 {
                return Err(self.failure("encoding"));
            }
        }
        Ok(())
    }

    /// Flushes the last frame and rewrites STREAMINFO; returns the writer.
    pub fn finish(mut self) -> Result<W> {
        // SAFETY: `enc` is initialised; finish flushes through the callbacks.
        let ok = unsafe { ffi::FLAC__stream_encoder_finish(self.enc) };
        if ok == 0 {
            return Err(self.failure("finishing"));
        }
        // SAFETY: finished, so deleting frees it without further callbacks.
        unsafe { ffi::FLAC__stream_encoder_delete(self.enc) };
        self.enc = std::ptr::null_mut();
        match self.client.take() {
            Some(c) => Ok(c.out),
            None => Err(Error::Encode("encoder already finished".to_owned())),
        }
    }

    fn failure(&mut self, what: &str) -> Error {
        match self.client.as_mut().and_then(|c| c.error.take()) {
            Some(e) => Error::Io(e),
            None => Error::Encode(format!("libFLAC failed while {what}")),
        }
    }
}

impl<W: Write + Seek> Drop for FlacWriter<W> {
    fn drop(&mut self) {
        if !self.enc.is_null() {
            // SAFETY: `enc` is valid and owned; delete finishes it (its callbacks still see a
            // live `client`, freed only after this).
            unsafe { ffi::FLAC__stream_encoder_delete(self.enc) };
        }
    }
}

/// Converts `f32` samples (full scale +-1.0) to 24-bit integers, clamped.
pub fn to_i24(src: &[f32], out: &mut Vec<i32>) {
    const MAX: f32 = 8_388_607.0;
    out.extend(src.iter().map(|&s| (s * 8_388_608.0).round().clamp(-8_388_608.0, MAX) as i32));
}
