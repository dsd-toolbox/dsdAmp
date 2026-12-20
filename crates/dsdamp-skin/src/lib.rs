//! Classic Winamp 2.x skins for dsdamp: loading `.wsz` files and drawing the classic windows
//! pixel for pixel from them.
//!
//! Pure drawing and hit-testing: no window system, no audio and no player state here, so
//! every window can be rendered and checked in tests, and any front end (the desktop GUI, a
//! touch remote) can use it. Forked from g-amp's `gamp-skin` and `gamp-ui` crates (MIT); see
//! PROVENANCE.md.

pub mod archive;
mod default_skin;
pub mod eq_window;
pub mod font;
pub mod frame;
pub mod info_window;
pub mod jump_window;
pub mod lang;
pub mod library_window;
pub mod main_window;
pub mod menu;
pub mod playlist_window;
pub mod region;
pub mod skin;
pub mod vis;

pub use frame::Frame;
pub use skin::{Error, Limits, Skin};
