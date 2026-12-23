//! TEMP: the interface of the room filter, until the real module is merged.

use crate::error::{Error, Result};
use std::path::Path;
use std::sync::Arc;

/// A room-correction filter read from an impulse-response file.
#[derive(Clone, Debug)]
pub struct RoomFilter {
    room: Arc<dsd_upsample::Room>,
}

impl RoomFilter {
    /// Reads the filter at `path`.
    pub fn open(path: &Path) -> Result<RoomFilter> {
        let room = dsd_upsample::Room::from_file(path).map_err(|e| Error::Upsample(e.to_string()))?;
        Ok(RoomFilter { room: Arc::new(room) })
    }

    /// The largest gain of any channel's response, in decibels.
    pub fn peak_gain_db(&self) -> f64 {
        self.room.peak_gain_db()
    }

    /// The filter for a conversion whose PCM starts at `input_rate`.
    pub fn for_conversion(&self, input_rate: u32) -> Result<Arc<dsd_upsample::Room>> {
        let _ = input_rate;
        Ok(Arc::clone(&self.room))
    }
}
