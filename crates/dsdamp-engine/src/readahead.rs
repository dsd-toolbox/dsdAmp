//! Read-ahead for a source the operating system can read.
//!
//! SMB, NFS and a sacdfs mount are ordinary paths. This module does not speak those
//! protocols. A reader thread fills a buffer measured in seconds of delivered audio and
//! also capped in bytes. The thread that plays only copies from that buffer. A stall is
//! a wait because the buffer was empty.
//!
//! The slow-source tests stand in for a long soak from a NAS and for a DAC. They do not
//! open a network share and they do not play to hardware. A real soak from sacdfs over
//! SMB, and a listen on a real DAC, are still open.

use crate::error::{Error, Result};
use crate::source::{Source, TrackInfo};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How much audio the reader tries to keep buffered.
pub const TARGET: Duration = Duration::from_secs(5);
/// Hard cap on the buffered audio, in bytes of interleaved `f32`.
///
/// Five seconds of stereo DSD1024, if it were buffered as raw bytes, is about 56 MB, and
/// thirty seconds is hundreds of megabytes. The cap wins when the time target would be
/// larger than this. One read may pass the cap by a single chunk, so the reader does not
/// split a frame.
pub const BYTE_CAP: usize = 32 * 1024 * 1024;

/// Which filesystem a path sits on, from the operating system's mount table.
///
/// This is the filesystem of the path itself. A sacdfs mount that sits on an SMB share is
/// reported as sacdfs: the player reads that filesystem, and it does not look through it
/// at the transport underneath.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum MountKind {
    /// A local disk, or a filesystem this build does not name.
    #[default]
    Local,
    /// SMB or CIFS.
    Smb,
    /// NFS.
    Nfs,
    /// A sacdfs FUSE mount.
    Sacdfs,
    /// Some other remote or FUSE filesystem.
    Other,
}

/// The read-ahead limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Audio to keep buffered, before the byte cap.
    pub target: Duration,
    /// Most bytes of interleaved `f32` to keep.
    pub byte_cap: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { target: TARGET, byte_cap: BYTE_CAP }
    }
}

/// What a front end can show about the current read-ahead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FeedReport {
    /// Filesystem of the path.
    pub mount: MountKind,
    /// Times the consumer waited on an empty buffer.
    pub stalls: u64,
    /// Time spent in those waits.
    pub stall_wait: Duration,
    /// Bytes in the buffer now.
    pub buffered_bytes: u64,
    /// The time target.
    pub target: Duration,
    /// The byte cap.
    pub byte_cap: u64,
}

impl FeedReport {
    /// Limits with nothing buffered and no stalls. `mount` is [`MountKind::Local`] until a
    /// file is opened.
    pub fn idle() -> FeedReport {
        FeedReport {
            mount: MountKind::Local,
            stalls: 0,
            stall_wait: Duration::ZERO,
            buffered_bytes: 0,
            target: TARGET,
            byte_cap: BYTE_CAP as u64,
        }
    }
}

/// Shared counters. The reader and the consumer update them without taking the buffer lock
/// for the whole read.
#[derive(Debug)]
pub struct FeedStats {
    mount: MountKind,
    target: Duration,
    byte_cap: u64,
    stalls: AtomicU64,
    stall_ns: AtomicU64,
    buffered: AtomicU64,
}

impl FeedStats {
    fn new(mount: MountKind, limits: Limits) -> FeedStats {
        FeedStats {
            mount,
            target: limits.target,
            byte_cap: limits.byte_cap as u64,
            stalls: AtomicU64::new(0),
            stall_ns: AtomicU64::new(0),
            buffered: AtomicU64::new(0),
        }
    }

    /// A copy of the counters.
    pub fn report(&self) -> FeedReport {
        FeedReport {
            mount: self.mount,
            stalls: self.stalls.load(Ordering::Relaxed),
            stall_wait: Duration::from_nanos(self.stall_ns.load(Ordering::Relaxed)),
            buffered_bytes: self.buffered.load(Ordering::Relaxed),
            target: self.target,
            byte_cap: self.byte_cap,
        }
    }

    fn add_stall(&self, waited: Duration) {
        self.stalls.fetch_add(1, Ordering::Relaxed);
        self.stall_ns.fetch_add(waited.as_nanos() as u64, Ordering::Relaxed);
    }

    fn set_buffered(&self, bytes: usize) {
        self.buffered.store(bytes as u64, Ordering::Relaxed);
    }
}

/// Opens `path` and reads it ahead on a `dsdamp-read` thread.
pub fn open_buffered(path: &Path) -> Result<Box<dyn Source>> {
    let inner = crate::source::open(path)?;
    Ok(Box::new(ReadAhead::start(inner, mount_kind(path), Limits::default())?))
}

/// The filesystem of `path`, from `/proc/self/mounts` on Linux. Elsewhere this is
/// [`MountKind::Local`]: the file is whatever that operating system opened.
pub fn mount_kind(path: &Path) -> MountKind {
    #[cfg(target_os = "linux")]
    {
        let Ok(table) = std::fs::read_to_string("/proc/self/mounts") else {
            return MountKind::Local;
        };
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        classify_mount(&abs, &table)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        MountKind::Local
    }
}

/// Longest mount point in `table` (`/proc/mounts` text) that contains `path`.
pub fn classify_mount(path: &Path, table: &str) -> MountKind {
    let mut best: Option<(usize, MountKind)> = None;
    for line in table.lines() {
        let Some((mount, fstype, spec)) = mount_fields(line) else {
            continue;
        };
        let mount_path = Path::new(&mount);
        if path.strip_prefix(mount_path).is_err() {
            continue;
        }
        let len = mount_path.components().count();
        if best.as_ref().is_none_or(|best| len > best.0) {
            best = Some((len, kind_of(&fstype, &spec)));
        }
    }
    best.map(|(_, kind)| kind).unwrap_or(MountKind::Local)
}

fn kind_of(fstype: &str, spec: &str) -> MountKind {
    let fstype = fstype.to_ascii_lowercase();
    let spec = spec.to_ascii_lowercase();
    if matches!(fstype.as_str(), "cifs" | "smb3" | "smb2" | "smbfs") {
        MountKind::Smb
    } else if matches!(fstype.as_str(), "nfs" | "nfs4") {
        MountKind::Nfs
    } else if fstype.contains("sacdfs") || spec.contains("sacdfs") {
        MountKind::Sacdfs
    } else if fstype.starts_with("fuse") {
        MountKind::Other
    } else {
        MountKind::Local
    }
}

/// `spec`, `mountpoint` and `fstype` from one `/proc/mounts` line. Octal escapes are undone.
fn mount_fields(line: &str) -> Option<(String, String, String)> {
    let fields = split_mount_fields(line);
    if fields.len() < 3 {
        return None;
    }
    Some((fields[1].clone(), fields[2].clone(), fields[0].clone()))
}

fn split_mount_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
            let oct = std::str::from_utf8(&bytes[i + 1..i + 4]).unwrap_or("040");
            let code = u8::from_str_radix(oct, 8).unwrap_or(b' ');
            cur.push(char::from(code));
            i += 4;
            continue;
        }
        if bytes[i].is_ascii_whitespace() {
            if !cur.is_empty() {
                fields.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        }
        cur.push(char::from(bytes[i]));
        i += 1;
    }
    if !cur.is_empty() {
        fields.push(cur);
    }
    fields
}

/// Frames of `channels` that fit in `limits` at `rate` frames per second.
pub(crate) fn frame_limit(rate: u32, channels: u16, limits: Limits) -> u64 {
    let channels = u64::from(channels.max(1));
    let sample_bytes = channels.saturating_mul(4);
    let by_bytes = (limits.byte_cap as u64 / sample_bytes).max(1);
    let by_time = (limits.target.as_secs_f64() * f64::from(rate.max(1))) as u64;
    by_time.max(1).min(by_bytes)
}

struct Chunk {
    samples: Vec<f32>,
    frames: usize,
}

struct Seek {
    frame: u64,
    ack: Sender<Result<u64>>,
}

struct Slot {
    chunks: VecDeque<Chunk>,
    bytes: usize,
    frames: u64,
    eof: bool,
    failed: Option<String>,
    seek: Option<Seek>,
    stop: bool,
}

/// A [`Source`] filled by a reader thread.
pub struct ReadAhead {
    info: TrackInfo,
    shared: Arc<Mutex<Slot>>,
    cv: Arc<Condvar>,
    stats: Arc<FeedStats>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ReadAhead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadAhead")
            .field("info", &self.info)
            .field("feed", &self.stats.report())
            .finish_non_exhaustive()
    }
}

impl ReadAhead {
    /// Starts reading `inner` ahead. `mount` is recorded for telemetry; it does not change
    /// how the file is read.
    pub fn start(inner: Box<dyn Source>, mount: MountKind, limits: Limits) -> Result<ReadAhead> {
        let info = inner.info().clone();
        let limit_frames = frame_limit(info.rate, info.channels, limits);
        let shared = Arc::new(Mutex::new(Slot {
            chunks: VecDeque::new(),
            bytes: 0,
            frames: 0,
            eof: false,
            failed: None,
            seek: None,
            stop: false,
        }));
        let cv = Arc::new(Condvar::new());
        let stats = Arc::new(FeedStats::new(mount, limits));
        let shared_thread = Arc::clone(&shared);
        let cv_thread = Arc::clone(&cv);
        let stats_thread = Arc::clone(&stats);
        let thread = std::thread::Builder::new()
            .name("dsdamp-read".to_owned())
            .spawn(move || reader_loop(inner, shared_thread, cv_thread, stats_thread, limit_frames))
            .map_err(Error::from)?;
        Ok(ReadAhead { info, shared, cv, stats, thread: Some(thread) })
    }

    fn fail_if_dead(&self) -> Result<()> {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            Err(Error::Feed("the reader stopped".to_owned()))
        } else {
            Ok(())
        }
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        {
            let mut slot = lock(&self.shared);
            slot.stop = true;
        }
        self.cv.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Source for ReadAhead {
    fn info(&self) -> &TrackInfo {
        &self.info
    }

    fn feed(&self) -> Option<Arc<FeedStats>> {
        Some(Arc::clone(&self.stats))
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<usize> {
        let mut slot = lock(&self.shared);
        loop {
            if let Some(err) = slot.failed.clone() {
                return Err(Error::Feed(err));
            }
            if let Some(chunk) = slot.chunks.pop_front() {
                slot.bytes = slot.bytes.saturating_sub(chunk.samples.len().saturating_mul(4));
                slot.frames = slot.frames.saturating_sub(chunk.frames as u64);
                self.stats.set_buffered(slot.bytes);
                drop(slot);
                self.cv.notify_all();
                out.extend_from_slice(&chunk.samples);
                return Ok(chunk.frames);
            }
            if slot.eof {
                return Ok(0);
            }
            self.fail_if_dead()?;
            let started = Instant::now();
            let (next, _) =
                self.cv.wait_timeout(slot, Duration::from_secs(30)).unwrap_or_else(PoisonError::into_inner);
            // The buffer was empty, so this wait is a stall even when the read then succeeds.
            self.stats.add_stall(started.elapsed());
            slot = next;
        }
    }

    fn seek(&mut self, frame: u64) -> Result<u64> {
        let (tx, rx) = mpsc::channel();
        {
            let mut slot = lock(&self.shared);
            slot.chunks.clear();
            slot.bytes = 0;
            slot.frames = 0;
            slot.eof = false;
            slot.failed = None;
            slot.seek = Some(Seek { frame, ack: tx });
            self.stats.set_buffered(0);
        }
        self.cv.notify_all();
        rx.recv().map_err(|_| Error::Feed("the reader stopped during a seek".to_owned()))?
    }
}

fn lock(mutex: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn reader_loop(
    mut inner: Box<dyn Source>,
    shared: Arc<Mutex<Slot>>,
    cv: Arc<Condvar>,
    stats: Arc<FeedStats>,
    limit_frames: u64,
) {
    let mut tmp = Vec::new();
    loop {
        let seek = {
            let slot = lock(&shared);
            if slot.stop {
                return;
            }
            if slot.seek.is_some() {
                None
            } else if slot.eof || slot.frames >= limit_frames {
                let (slot, _) =
                    cv.wait_timeout(slot, Duration::from_millis(200)).unwrap_or_else(PoisonError::into_inner);
                drop(slot);
                continue;
            } else {
                Some(())
            }
        };
        if seek.is_none() {
            apply_seek(&mut inner, &shared, &cv, &stats);
            continue;
        }
        tmp.clear();
        let read = inner.read(&mut tmp);
        if !commit_read(&mut tmp, read, &shared, &cv, &stats) {
            return;
        }
    }
}

/// Applies a pending seek. The samples read before it are not committed.
fn apply_seek(inner: &mut Box<dyn Source>, shared: &Mutex<Slot>, cv: &Condvar, stats: &FeedStats) {
    let seek = lock(shared).seek.take();
    let Some(seek) = seek else {
        return;
    };
    let landed = inner.seek(seek.frame);
    {
        let mut slot = lock(shared);
        slot.chunks.clear();
        slot.bytes = 0;
        slot.frames = 0;
        slot.eof = false;
        if let Err(e) = &landed {
            slot.failed = Some(e.to_string());
        }
        stats.set_buffered(0);
    }
    let _ = seek.ack.send(landed);
    cv.notify_all();
}

/// Stores one read, or returns false when the reader should stop. A seek that arrived
/// during the read drops the samples: they belong to the old position.
fn commit_read(
    tmp: &mut Vec<f32>,
    read: Result<usize>,
    shared: &Mutex<Slot>,
    cv: &Condvar,
    stats: &FeedStats,
) -> bool {
    let mut slot = lock(shared);
    if slot.stop {
        return false;
    }
    if slot.seek.is_some() {
        return true;
    }
    match read {
        Err(e) => slot.failed = Some(e.to_string()),
        Ok(0) => slot.eof = true,
        Ok(frames) => {
            let samples = std::mem::take(tmp);
            slot.bytes = slot.bytes.saturating_add(samples.len().saturating_mul(4));
            slot.frames = slot.frames.saturating_add(frames as u64);
            stats.set_buffered(slot.bytes);
            slot.chunks.push_back(Chunk { samples, frames });
        }
    }
    drop(slot);
    cv.notify_all();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Container, Encoding, TrackInfo};
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    fn info(frames: u64) -> TrackInfo {
        TrackInfo {
            path: PathBuf::from("memory.wav"),
            title: "memory".to_owned(),
            artist: None,
            container: Container::Wav,
            encoding: Encoding::Pcm { rate: 44_100 },
            channels: 2,
            rate: 44_100,
            frames,
            converted: false,
            bit_depth: Some(16),
            bit_rate_bps: Some(1_411_200),
        }
    }

    /// Samples are the frame index, on both channels.
    struct Memory {
        info: TrackInfo,
        pos: u64,
        delay: Duration,
        chunk: usize,
    }

    impl std::fmt::Debug for Memory {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Memory").field("pos", &self.pos).finish_non_exhaustive()
        }
    }

    impl Source for Memory {
        fn info(&self) -> &TrackInfo {
            &self.info
        }

        fn read(&mut self, out: &mut Vec<f32>) -> Result<usize> {
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            let left = self.info.frames.saturating_sub(self.pos);
            if left == 0 {
                return Ok(0);
            }
            let n = (left as usize).min(self.chunk);
            for i in 0..n {
                let frame = (self.pos + i as u64) as f32;
                out.push(frame);
                out.push(frame);
            }
            self.pos += n as u64;
            Ok(n)
        }

        fn seek(&mut self, frame: u64) -> Result<u64> {
            self.pos = frame.min(self.info.frames);
            Ok(self.pos)
        }
    }

    fn read_all(src: &mut dyn Source) -> Vec<f32> {
        let mut out = Vec::new();
        let mut chunk = Vec::new();
        loop {
            chunk.clear();
            let n = src.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk);
        }
        out
    }

    #[test]
    fn buffered_read_matches_the_source_and_a_seek() {
        let frames = 50u64;
        let mut raw = Memory { info: info(frames), pos: 0, delay: Duration::ZERO, chunk: 7 };
        let direct = read_all(&mut raw);
        let inner = Memory { info: info(frames), pos: 0, delay: Duration::ZERO, chunk: 7 };
        let mut ahead = ReadAhead::start(Box::new(inner), MountKind::Local, Limits::default()).unwrap();
        let got = read_all(&mut ahead);
        assert_eq!(got, direct);
        assert_eq!(ahead.seek(20).unwrap(), 20);
        let mut rest = Vec::new();
        let _ = ahead.read(&mut rest).unwrap();
        assert_eq!(rest[0], 20.0);
        assert_eq!(rest[1], 20.0);
    }

    /// Stands in for a soak from a slow mount into a DAC. The clock is a sleep in the
    /// source, and the output is this buffer, not a device. A real NAS and a real DAC are
    /// not this test.
    #[test]
    fn a_primed_buffer_hides_a_slow_source() {
        let frames = 40u64;
        let inner = Memory { info: info(frames), pos: 0, delay: Duration::from_millis(5), chunk: 8 };
        let limits = Limits { target: Duration::from_secs(5), byte_cap: BYTE_CAP };
        let mut ahead = ReadAhead::start(Box::new(inner), MountKind::Smb, limits).unwrap();
        let stats = ahead.feed().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.report().buffered_bytes < frames * 2 * 4 {
            assert!(Instant::now() < deadline, "the reader did not fill the buffer");
            thread::sleep(Duration::from_millis(5));
        }
        let mut out = Vec::new();
        let n = ahead.read(&mut out).unwrap();
        assert!(n > 0);
        assert_eq!(stats.report().stalls, 0, "a full buffer must not stall");
        assert_eq!(stats.report().mount, MountKind::Smb);
    }

    /// Stands in for a mount that cannot keep up. The stall counter is the point.
    #[test]
    fn an_empty_buffer_counts_a_stall() {
        let inner = Memory { info: info(30), pos: 0, delay: Duration::from_millis(40), chunk: 1 };
        let limits = Limits { target: Duration::from_millis(1), byte_cap: 16 };
        let mut ahead = ReadAhead::start(Box::new(inner), MountKind::Nfs, limits).unwrap();
        let stats = ahead.feed().unwrap();
        let mut out = Vec::new();
        let n = ahead.read(&mut out).unwrap();
        assert_eq!(n, 1);
        assert!(stats.report().stalls >= 1);
        assert!(stats.report().stall_wait > Duration::ZERO);
    }

    #[test]
    fn the_byte_cap_wins_over_a_long_target_at_a_high_rate() {
        let limits = Limits { target: Duration::from_secs(5), byte_cap: BYTE_CAP };
        let frames = frame_limit(384_000, 6, limits);
        let bytes = frames * 6 * 4;
        assert!(bytes <= BYTE_CAP as u64);
        assert!(frames < 384_000 * 5);
    }

    #[test]
    fn mount_table_names_smb_nfs_and_sacdfs_and_does_not_open_them() {
        let table = "\
/dev/sda1 / ext4 rw 0 0
//nas/music /mnt/music cifs rw 0 0
nas:/export /mnt/nfs nfs4 rw 0 0
sacdfs /mnt/my\\040discs fuse.sacdfs rw 0 0
sshfs /mnt/other fuse.sshfs rw 0 0
";
        assert_eq!(classify_mount(Path::new("/home/tracks/a.wav"), table), MountKind::Local);
        assert_eq!(classify_mount(Path::new("/mnt/music/a.dsf"), table), MountKind::Smb);
        assert_eq!(classify_mount(Path::new("/mnt/music-extra/a.dsf"), table), MountKind::Local);
        assert_eq!(classify_mount(Path::new("/mnt/nfs/a.dff"), table), MountKind::Nfs);
        assert_eq!(classify_mount(Path::new("/mnt/my discs/a.iso"), table), MountKind::Sacdfs);
        assert_eq!(classify_mount(Path::new("/mnt/other/a.flac"), table), MountKind::Other);
    }
}
