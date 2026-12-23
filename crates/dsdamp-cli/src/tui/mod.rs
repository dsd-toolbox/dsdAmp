//! Full-screen terminal UI.
//!
//! A client of the control API: it sends commands and draws state. The screen is a grid of
//! lines painted with crossterm. ratatui stays out until the program can be built with Rust
//! 1.88 while the libraries stay on 1.85.
//!
//! This module does not call crossterm's cursor-position or keyboard-enhancement queries.
//! Those reads can block when the terminal never answers.

mod find;
mod info;
mod model;
mod outputs;
mod term;
mod view;

pub(crate) use term::run;
