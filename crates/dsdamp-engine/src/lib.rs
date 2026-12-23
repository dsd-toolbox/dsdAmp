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
//! - [`source`]: DSF and DFF (DSD64, converted to PCM at 88.2 kHz by dsd2pcm), WAV and FLAC.
//! - [`readahead`]: a reader thread, 5 seconds of audio capped at 32 MiB, for local files
//!   and for SMB, NFS and sacdfs mounts. HTTP input is not in this version.
//! - [`renderer`]: where a track plays; [`renderer::LocalRenderer`] feeds a
//!   `dsdamp_sink::pcm::PcmSink`.
//! - [`player`]: the queue and transport on its own thread, its state and events.
//! - [`config`]: the folder for dsdamp's own files, and writing them whole.
//! - [`profile`]: named choices for that conversion: filter, modulator order, gain and more.
//! - [`upsample`]: opt-in live conversion to DSD128–DSD1024 through dsd-upsample.
//!   Playback does not use it. The bytes are counted and dropped; that stands in
//!   for a DAC.
//!
//! Converted audio is always labelled as converted ([`source::TrackInfo::converted`]); this
//! path makes no bit-perfect claim.

pub mod config;
mod decode;
pub mod error;
pub mod player;
pub mod playlist_file;
pub mod profile;
mod queue;
pub mod readahead;
pub mod renderer;
pub mod resample;
pub mod room;
pub mod sacd;
pub mod source;
pub mod upsample;

pub use error::{Error, Result};
