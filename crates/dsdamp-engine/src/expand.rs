//! What `Open` and `Enqueue` do with the paths they are given: a folder, a playlist and a SACD
//! ISO each become the files or tracks they hold.
//!
//! Reading a folder can take long (a large library, a slow network mount), so it never runs on
//! the player's thread: [`Scans`] reads it on a thread of its own, one request at a time and in
//! the order they came, and the player collects each result when it is ready.

use crate::folder;
use crate::player::QueueMeta;
use crate::playlist_file;
use crate::sacd::{self, SacdArea};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Paths replaced by what they hold.
#[derive(Debug, Default)]
pub(crate) struct Expanded {
    /// The queue entries, in order.
    pub(crate) paths: Vec<PathBuf>,
    /// Metadata of the entries that have some (SACD ISO tracks).
    pub(crate) meta: BTreeMap<PathBuf, QueueMeta>,
    /// What was left out, and why.
    pub(crate) failed: Vec<(PathBuf, String)>,
}

/// Replaces each folder with the playable files in it, each M3U, M3U8 or PLS file with the
/// files it lists, and each SACD ISO with its tracks (and metadata) for `area`. An ISO in a
/// folder counts too. What can't be read is listed in [`Expanded::failed`] and left out.
pub(crate) fn expand(paths: Vec<PathBuf>, area: SacdArea, cancel: &AtomicBool) -> Expanded {
    let mut out = Expanded::default();
    for path in paths {
        if path.is_dir() {
            match folder::read(&path, folder::Limits::default(), cancel) {
                Ok(found) => {
                    out.failed.extend(found.problems);
                    for file in found.files {
                        if cancel.load(Ordering::Relaxed) {
                            return out;
                        }
                        out.file(file, area);
                    }
                }
                Err(e) => out.failed.push((path, e.to_string())),
            }
        } else if playlist_file::is_playlist(&path) {
            #[cfg(test)]
            hold(&path);
            match playlist_file::read(&path, playlist_file::Limits::default()) {
                Ok(list) => out.paths.extend(list.entries),
                Err(e) => out.failed.push((path, e.to_string())),
            }
        } else {
            out.file(path, area);
        }
    }
    out
}

/// The name of a playlist whose reading a test holds up.
#[cfg(test)]
const SLOW: &str = "slow.m3u";

/// Stands in for a mount that doesn't answer: a pipe called [`SLOW`] is waited for, and becomes
/// an ordinary file with what was written to it.
#[cfg(test)]
fn hold(path: &std::path::Path) {
    if path.ends_with(SLOW) && std::fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        if let Ok(text) = std::fs::read(path) {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::write(path, text);
        }
    }
}

impl Expanded {
    fn file(&mut self, path: PathBuf, area: SacdArea) {
        if !sacd::is_iso(&path) {
            self.paths.push(path);
            return;
        }
        match sacd::list_tracks(&path, area) {
            Ok(tracks) => {
                for tr in tracks {
                    self.meta.insert(tr.path.clone(), QueueMeta::new(tr.title, tr.artist, tr.duration));
                    self.paths.push(tr.path);
                }
            }
            Err(e) => self.failed.push((path, e.to_string())),
        }
    }
}

/// What to do with the files once they are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Replace the queue.
    Open,
    /// Append to the queue.
    Enqueue,
}

/// A request that waits for its turn.
struct Job {
    target: Target,
    paths: Vec<PathBuf>,
    area: SacdArea,
}

/// The request being read. Dropping it tells its thread to stop, without waiting for it: a read
/// that hangs on a dead mount must not hang the player.
struct Running {
    target: Target,
    cancel: Arc<AtomicBool>,
    result: Receiver<Expanded>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The requests that hold a folder, and those that came after one.
#[derive(Default)]
pub(crate) struct Scans {
    running: Option<Running>,
    waiting: VecDeque<Job>,
    /// Stop was asked for since the last `Open`: fill the queue, but don't play.
    held: bool,
}

impl Scans {
    /// Whether these paths have to go through here: one is a folder, or an earlier request is
    /// not finished and the order has to be kept.
    pub(crate) fn wanted(&self, paths: &[PathBuf]) -> bool {
        self.running.is_some() || paths.iter().any(|p| p.is_dir())
    }

    pub(crate) fn push(&mut self, target: Target, paths: Vec<PathBuf>, area: SacdArea) {
        self.waiting.push_back(Job { target, paths, area });
        self.start();
    }

    /// Drops every request: a newer `Open` replaces what they would have put in the queue.
    pub(crate) fn clear(&mut self) {
        *self = Scans::default();
    }

    /// Whether an `Open` is not finished.
    pub(crate) fn opening(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.target == Target::Open)
    }

    pub(crate) fn hold(&mut self, held: bool) {
        self.held = held;
    }

    pub(crate) fn held(&self) -> bool {
        self.held
    }

    /// The oldest request, if it is finished.
    pub(crate) fn poll(&mut self) -> Option<(Target, Expanded)> {
        let running = self.running.as_ref()?;
        let expanded = match running.result.try_recv() {
            Ok(expanded) => expanded,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => failure("reading the files stopped unexpectedly"),
        };
        let target = running.target;
        self.running = None;
        self.start();
        Some((target, expanded))
    }

    fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some(Job { target, paths, area }) = self.waiting.pop_front() else { return };
        let (tx, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        // Without a thread the closure, and `tx` in it, is dropped, and `poll` reports that.
        let _ = std::thread::Builder::new().name("dsdamp-folder".to_owned()).spawn(move || {
            // No receiver any more: the request was dropped.
            let _ = tx.send(expand(paths, area, &stop));
        });
        self.running = Some(Running { target, cancel, result });
    }
}

fn failure(why: &str) -> Expanded {
    Expanded { failed: vec![(PathBuf::new(), why.to_owned())], ..Expanded::default() }
}

#[cfg(all(test, unix, not(miri)))]
mod tests;
