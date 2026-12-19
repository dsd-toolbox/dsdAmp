//! The versioned control API of [dsdamp](https://github.com/dsd-toolbox/dsdamp): play, seek,
//! queue, settings and telemetry.
//!
//! Every front end (command line, terminal UI, Winamp-style GUI, the Android remote) is a
//! client of this API, so none of them gets a feature another can't reach. Used in-process
//! first, then over a local socket.
//!
//! Empty until milestone M2; see `docs/design.md`.
