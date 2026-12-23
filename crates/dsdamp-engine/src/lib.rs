//! The playback and conversion engine of [dsdamp](https://github.com/dsd-toolbox/dsdamp).
//!
//! Every feature lives here, behind the control API (`dsdamp-control`): reading sources
//! (DSF, DFF, WAV and FLAC through dsd2pcm; SACD images are not opened), the conversion
//! chain through dsd-upsample, the reader, conversion and sink threads, rate switching,
//! gapless playback and telemetry. The command-line, terminal and graphical front ends only
//! drive it. No platform code.
//!
//! What exists now is the first slice for the listenable prototype (milestone L1), plus
//! read-ahead for any path the operating system can read:
//! - [`source`]: DSF and DFF (converted to PCM at 88.2 kHz: DSD64 by dsd2pcm, DSD128 to
//!   DSD1024 by a temporary filter of its own; 96 kHz for DSD of the 48 kHz family), WAV and FLAC.
//! - [`readahead`]: a reader thread, 5 seconds of audio capped at 32 MiB, for local files
//!   and for SMB, NFS and sacdfs mounts. HTTP input is not in this version.
//! - [`renderer`]: where a track plays; [`renderer::LocalRenderer`] feeds a
//!   `dsdamp_sink::pcm::PcmSink`.
//! - [`folder`]: a folder read into the playable files in it, for `Open` and `Enqueue`.
//! - [`player`]: the queue and transport on its own thread, its state and events.
//! - [`config`]: the folder for dsdamp's own files, and writing them whole.
//! - [`upsample`]: opt-in live conversion to DSD128–DSD1024 through dsd-upsample.
//!   Playback does not use it. The bytes are counted and dropped; that stands in
//!   for a DAC.
//!
//! Converted audio is always labelled as converted ([`source::TrackInfo::converted`]); this
//! path makes no bit-perfect claim.

mod command_name;
pub mod config;
mod decode;
pub mod error;
mod expand;
pub mod folder;
mod highrate;
#[cfg(test)]
mod highrate_tests;
pub mod player;
pub mod playlist_file;
mod queue;
pub mod readahead;
mod regular;
pub mod renderer;
pub mod resample;
pub mod sacd;
pub mod source;
pub mod upsample;

pub use error::{Error, Result};
