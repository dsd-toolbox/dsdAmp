//! The playback and conversion engine of [dsdamp](https://github.com/dsd-toolbox/dsdamp).
//!
//! Every feature lives here, behind the control API (`dsdamp-control`): reading sources
//! (DSF, DFF, WAV, FLAC through dsd2pcm; SACD images through scarletbook), the conversion
//! chain through dsd-upsample, the reader, conversion and sink threads, rate switching,
//! gapless playback and telemetry. The command-line, terminal and graphical front ends only
//! drive it. No platform code.
//!
//! Empty until milestone M2 (headless player); see `docs/design.md`.
