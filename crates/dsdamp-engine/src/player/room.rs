//! The player's side of room correction: loading a filter, turning it on and off, and giving
//! the renderer the one that applies now.

use super::{Core, Event, Status};
use crate::error::Result;
use crate::room::RoomFilter;
use std::path::PathBuf;

/// The room-correction filter loaded.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct RoomState {
    /// The impulse response's file.
    pub path: PathBuf,
    /// The rate it was made for, in Hz. On a stream at another rate it is resampled.
    pub rate: u32,
    /// Taps per channel in the file.
    pub taps: usize,
    /// Channels in the file: one for all channels of the music, or one each.
    pub channels: usize,
    /// Its largest gain at any frequency, in decibels. Above 0, that much headroom
    /// ([`super::Command::SetHeadroom`]) keeps it from clipping loud music.
    pub peak_gain_db: f64,
}

/// The player's room-correction settings.
#[derive(Debug, Default)]
pub(super) struct Rooms {
    filter: Option<RoomFilter>,
    enabled: bool,
    /// The renderer is applying `filter`.
    applied: bool,
}

impl Rooms {
    pub(super) fn state(&self) -> Option<RoomState> {
        self.filter.as_ref().map(|f| RoomState {
            path: f.path().to_owned(),
            rate: f.rate(),
            taps: f.len(),
            channels: f.channels(),
            peak_gain_db: f.peak_gain_db(),
        })
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn applied(&self) -> bool {
        self.applied
    }
}

impl Core {
    pub(super) fn set_room_filter(&mut self, path: Option<PathBuf>) {
        let filter = match path.map(|p| RoomFilter::open(&p).map_err(|e| (p, e))).transpose() {
            Ok(filter) => filter,
            Err((path, e)) => {
                self.emit(&Event::RoomFilterFailed { path, error: e.to_string() });
                return;
            }
        };
        let enabled = filter.is_some();
        self.change_room(Rooms { filter, enabled, applied: false });
    }

    pub(super) fn set_room_enabled(&mut self, on: bool) {
        let filter = self.room.filter.clone();
        let enabled = on && filter.is_some();
        if enabled != self.room.enabled {
            self.change_room(Rooms { filter, enabled, applied: self.room.applied });
        } else {
            self.publish();
        }
    }

    /// Takes over `new`, or reports why the renderer refused it and keeps what was there.
    fn change_room(&mut self, new: Rooms) {
        if self.state.status == Status::Playing {
            // The position, and which track is audible, as of now.
            self.tick();
        }
        let old = std::mem::replace(&mut self.room, new);
        if let Err(e) = self.push_room() {
            let failed = std::mem::replace(&mut self.room, old);
            if let Some(filter) = failed.filter {
                let path = filter.path().to_owned();
                self.emit(&Event::RoomFilterFailed { path, error: e.to_string() });
            }
        }
        self.push_gain(false);
        self.publish();
    }

    /// Gives the renderer the filter that applies now, or none.
    pub(super) fn push_room(&mut self) -> Result<()> {
        let apply = self.room.enabled && !self.bit_perfect && self.renderer.engine_gain();
        self.renderer.set_room(self.room.filter.clone().filter(|_| apply))?;
        self.room.applied = apply;
        Ok(())
    }

    /// [`Self::push_room`] when a setting it depends on may have changed.
    pub(super) fn sync_room(&mut self) {
        let apply = self.room.enabled && !self.bit_perfect && self.renderer.engine_gain();
        if apply == self.room.applied {
            return;
        }
        if let (Err(e), Some(filter)) = (self.push_room(), &self.room.filter) {
            let path = filter.path().to_owned();
            self.emit(&Event::RoomFilterFailed { path, error: e.to_string() });
        }
    }
}
