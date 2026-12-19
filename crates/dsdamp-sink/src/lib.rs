//! DSD and PCM frame formats, the frame packers and the `Sink` trait of
//! [dsdamp](https://github.com/dsd-toolbox/dsdamp).
//!
//! The packers turn per-channel DSD or PCM into the frame layout a driver takes (`DSD_U8`,
//! `DSD_U16_LE/BE`, `DSD_U32_LE/BE`, DoP, ASIO `Int8` LSB/MSB). A capture sink records exactly
//! the bytes a backend would hand to its driver, so bit-perfect output is tested without
//! hardware. Platform backends sit behind features.
//!
//! Empty until milestone M1 (frame packers); see `docs/design.md`.
