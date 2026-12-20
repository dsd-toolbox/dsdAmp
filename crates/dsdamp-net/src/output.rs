//! The sink the endpoint writes. Capture keeps audio bytes and drops silence.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use crate::error::Result;
use crate::format::{Caps, StreamFormat};

/// One opened output. `pad_to` is the clock period; bytes past `audio` are silence on a
/// device and nothing in a capture file.
pub trait AudioOut: Send {
    /// Write `audio`, and account for a period of `pad_to` bytes (`pad_to >= audio.len()`).
    /// The bool is a clock fault observed while writing (a device xrun).
    fn emit(&mut self, audio: &[u8], pad_to: usize) -> Result<bool>;
    /// Drop anything not already written. Used by `Abort`.
    fn abort(&mut self) -> Result<()>;
    /// Finish a clean stream (flush a file, drain a device).
    fn finish(&mut self) -> Result<()>;
}

/// Opens an output once the player has offered a layout.
pub trait OpenOut: Send {
    /// What this output can take. Called before the hello is answered.
    fn caps(&mut self) -> Result<Caps>;
    /// Device clock, or the pace the caller asked for (immediate, sleep, manual).
    fn device_clock(&self) -> bool;
    /// Open for `format`. `period` is the underrun quantum, in bytes.
    fn open(&mut self, format: &StreamFormat, period: usize) -> Result<Box<dyn AudioOut>>;
}

/// Capture file. Silence is not written.
#[derive(Debug)]
pub struct CaptureFile {
    file: File,
    written: u64,
}

impl CaptureFile {
    /// Create or truncate `path`.
    pub fn create(path: &Path) -> Result<Self> {
        Ok(Self { file: File::create(path)?, written: 0 })
    }

    /// Audio bytes written so far.
    pub fn written(&self) -> u64 {
        self.written
    }
}

impl AudioOut for CaptureFile {
    fn emit(&mut self, audio: &[u8], pad_to: usize) -> Result<bool> {
        if pad_to < audio.len() {
            return Err(crate::error::Error::Device("period shorter than audio".to_owned()));
        }
        self.file.write_all(audio)?;
        self.written += audio.len() as u64;
        Ok(false)
    }

    fn abort(&mut self) -> Result<()> {
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.file.flush()?;
        Ok(())
    }
}

/// Opens a capture file. Every protocol layout is accepted. The clock is the caller's pace.
#[derive(Debug)]
pub struct CaptureOpen {
    /// File truncated when the hello is accepted.
    pub path: std::path::PathBuf,
}

impl OpenOut for CaptureOpen {
    fn caps(&mut self) -> Result<Caps> {
        Ok(Caps::ALL)
    }

    fn device_clock(&self) -> bool {
        false
    }

    fn open(&mut self, _format: &StreamFormat, _period: usize) -> Result<Box<dyn AudioOut>> {
        Ok(Box::new(CaptureFile::create(&self.path)?))
    }
}
