//! Encoding a track on a worker thread while the media server already serves it.
//!
//! The speaker gets the URL once a short head start is on disk; the media server streams the
//! file as it grows ([`Growth`]) and serves it normally once it is complete.

use crate::encode::{Encoded, encode_counted, plan};
use crate::error::{Error, Result};
use dsdamp_engine::source::Source;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long the media server and the renderer wait between looks at a growing file.
pub(crate) const STEP: Duration = Duration::from_millis(10);

/// How far a file being written has got, shared between its writer and the media server.
#[derive(Debug, Default)]
pub struct Growth {
    /// Bytes on disk from offset 0 that a reader may send. Only grows.
    written: AtomicU64,
    /// The writer has stopped: complete, or failed.
    ended: AtomicBool,
    /// The writer failed or was cancelled; the file is cut short and is going away.
    failed: AtomicBool,
}

impl Growth {
    /// A file that is about to be written.
    pub fn new() -> Growth {
        Growth::default()
    }

    /// Bytes a reader may send.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// True once the file is complete and its length final.
    pub fn complete(&self) -> bool {
        self.ended.load(Ordering::Acquire) && !self.failed.load(Ordering::Acquire)
    }

    /// True if the writer failed or was cancelled.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// True once the writer has stopped, either way.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// Marks `bytes` from offset 0 as on disk.
    pub fn advance(&self, bytes: u64) {
        self.written.fetch_max(bytes, Ordering::AcqRel);
    }

    /// Marks the file complete.
    pub fn finish(&self) {
        self.ended.store(true, Ordering::Release);
    }

    /// Marks the file failed: readers stop.
    pub fn fail(&self) {
        self.failed.store(true, Ordering::Release);
        self.ended.store(true, Ordering::Release);
    }
}

/// A file writer that reports every byte that reaches the file to a [`Growth`].
#[derive(Debug)]
struct Tracked {
    file: File,
    pos: u64,
    growth: Arc<Growth>,
}

impl Write for Tracked {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(buf)?;
        self.pos += n as u64;
        self.growth.advance(self.pos);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl Seek for Tracked {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.pos = self.file.seek(to)?;
        Ok(self.pos)
    }
}

/// A track being encoded to a file on a worker thread.
#[derive(Debug)]
pub(crate) struct Encoding {
    /// The format being written, known up front.
    pub(crate) format: Encoded,
    growth: Arc<Growth>,
    frames: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    error: Arc<Mutex<Option<Error>>>,
    thread: Option<JoinHandle<()>>,
}

impl Encoding {
    /// Starts encoding `source` into `file` at a rate up to `max_rate`.
    pub(crate) fn start(mut source: Box<dyn Source>, max_rate: u32, file: File) -> Result<Encoding> {
        let format = plan(source.info(), max_rate);
        let growth = Arc::new(Growth::new());
        let frames = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let thread = {
            let (growth, frames, cancel, error) =
                (Arc::clone(&growth), Arc::clone(&frames), Arc::clone(&cancel), Arc::clone(&error));
            std::thread::Builder::new().name("dsdamp-netout-encode".to_owned()).spawn(move || {
                let out = BufWriter::new(Tracked { file, pos: 0, growth: Arc::clone(&growth) });
                let result = encode_counted(source.as_mut(), max_rate, out, &cancel, &frames)
                    .and_then(|(_, out)| out.into_inner().map_err(|e| Error::Io(e.into_error())))
                    .and_then(|t| t.file.sync_data().map_err(Error::Io));
                match result {
                    Ok(()) => growth.finish(),
                    Err(e) => {
                        growth.fail();
                        *error.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                    }
                }
            })?
        };
        Ok(Encoding { format, growth, frames, cancel, error, thread: Some(thread) })
    }

    /// What the media server needs to serve the file while it grows.
    pub(crate) fn growth(&self) -> Arc<Growth> {
        Arc::clone(&self.growth)
    }

    /// Waits until `head` of audio is encoded, or the encode has ended. An encode that
    /// failed by then returns its error.
    pub(crate) fn wait_head(&self, head: Duration) -> Result<()> {
        let want = (head.as_secs_f64() * f64::from(self.format.rate)) as u64;
        while !self.growth.ended() && self.frames.load(Ordering::Relaxed) < want {
            std::thread::sleep(STEP);
        }
        self.check()
    }

    /// The encode's error, if it has failed (cancelling is not a failure).
    pub(crate) fn check(&self) -> Result<()> {
        match self.error.lock().unwrap_or_else(PoisonError::into_inner).take() {
            None | Some(Error::Cancelled) => Ok(()),
            Some(e) => Err(e),
        }
    }
}

impl Drop for Encoding {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // A reader still streaming the file stops at once.
        if !self.growth.complete() {
            self.growth.fail();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_only_grows_and_ends_once() {
        let g = Growth::new();
        g.advance(10);
        g.advance(4);
        assert_eq!(g.written(), 10);
        assert!(!g.ended() && !g.complete());
        g.finish();
        assert!(g.complete() && !g.failed());
        let g = Growth::new();
        g.fail();
        assert!(g.ended() && g.failed() && !g.complete());
    }

    #[test]
    fn tracked_reports_the_high_water_mark() {
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-tracked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f");
        let growth = Arc::new(Growth::new());
        let mut t = Tracked { file: File::create(&path).unwrap(), pos: 0, growth: Arc::clone(&growth) };
        t.write_all(&[1; 100]).unwrap();
        t.seek(SeekFrom::Start(0)).unwrap();
        t.write_all(&[2; 10]).unwrap();
        assert_eq!(growth.written(), 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use crate::http::{MediaServer, parse_url};
    use dsdamp_engine::source::TrackInfo;
    use std::io::Read as _;
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Instant;

    /// A 16-bit stereo 44.1 kHz WAV of `secs` seconds of a quiet sine.
    fn write_wav(path: &Path, secs: u32) {
        let frames = 44_100 * secs;
        let data = frames * 4;
        let mut b = Vec::with_capacity(44 + data as usize);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&44_100u32.to_le_bytes());
        b.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data.to_le_bytes());
        for n in 0..frames {
            let v = ((f64::from(n) * 0.0627).sin() * 8000.0) as i16;
            b.extend_from_slice(&v.to_le_bytes());
            b.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(path, b).unwrap();
    }

    /// A source that reads slowly, waits at its gate (a frame number and the signal that
    /// opens it), and fails once it is `fail_after` reads in.
    #[derive(Debug)]
    struct Slow {
        inner: Box<dyn Source>,
        delay: Duration,
        reads: usize,
        fail_after: Option<usize>,
        frames: u64,
        gate: Option<(u64, Receiver<()>)>,
    }

    impl Source for Slow {
        fn info(&self) -> &TrackInfo {
            self.inner.info()
        }

        fn read(&mut self, out: &mut Vec<f32>) -> dsdamp_engine::Result<usize> {
            if let Some((_, open)) = self.gate.take_if(|(at, _)| self.frames >= *at) {
                // The limit only ends a test that has already gone wrong.
                let _ = open.recv_timeout(Duration::from_secs(30));
            }
            self.reads += 1;
            if self.fail_after.is_some_and(|n| self.reads > n) {
                return Err(dsdamp_engine::Error::Unsupported("test failure".to_owned()));
            }
            std::thread::sleep(self.delay);
            let n = self.inner.read(out)?;
            self.frames += n as u64;
            Ok(n)
        }
    }

    fn setup(name: &str, secs: u32) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("dsdamp-netout-stream-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("in.wav");
        write_wav(&wav, secs);
        (dir, wav)
    }

    fn slow(wav: &Path, delay: Duration, fail_after: Option<usize>) -> Box<dyn Source> {
        let inner = dsdamp_engine::source::open(wav).unwrap();
        Box::new(Slow { inner, delay, reads: 0, fail_after, frames: 0, gate: None })
    }

    /// A source that stops one second in until the returned sender is used.
    fn gated(wav: &Path, fail_after: Option<usize>) -> (Box<dyn Source>, Sender<()>) {
        let inner = dsdamp_engine::source::open(wav).unwrap();
        let (open, gate) = channel();
        let gate = Some((44_100, gate));
        (Box::new(Slow { inner, delay: Duration::ZERO, reads: 0, fail_after, frames: 0, gate }), open)
    }

    /// Sends `req` (a request line plus headers) and returns the status line, the head and
    /// the body read to the end of the connection.
    fn get(url: &str, extra: &str) -> (String, String, Vec<u8>) {
        get_then(url, extra, || {})
    }

    /// [`get`] that calls `at_body` once the first bytes of the body are here.
    fn get_then(url: &str, extra: &str, at_body: impl FnOnce()) -> (String, String, Vec<u8>) {
        let u = parse_url(url).unwrap();
        let mut c = TcpStream::connect(&u.authority).unwrap();
        write!(c, "GET {} HTTP/1.1\r\nHost: x\r\n{extra}Connection: close\r\n\r\n", u.path).unwrap();
        let mut all = Vec::new();
        let mut chunk = [0u8; 4096];
        while !all.windows(4).position(|w| w == b"\r\n\r\n").is_some_and(|end| all.len() > end + 4) {
            let n = c.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            all.extend_from_slice(&chunk[..n]);
        }
        at_body();
        c.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&all[..end]).into_owned();
        let status = head.lines().next().unwrap().to_owned();
        (status, head, all[end + 4..].to_vec())
    }

    #[test]
    fn a_growing_file_streams_whole_and_ranges_wait_for_the_end() {
        let (dir, wav) = setup("grow", 10);
        let out = dir.join("out.flac");
        let file = File::create(&out).unwrap();
        let (source, open) = gated(&wav, None);
        let enc = Encoding::start(source, 48_000, file).unwrap();
        enc.wait_head(Duration::from_secs(1)).unwrap();
        assert!(!enc.growth().ended(), "the head start came before the end of the encode");
        assert_eq!((enc.format.rate, enc.format.channels, enc.format.frames), (44_100, 2, 441_000));
        let server = MediaServer::bind("127.0.0.1".parse().unwrap()).unwrap();
        let url = server.publish_growing(out.clone(), "audio/flac", "flac", Some(enc.growth()));
        // The encode cannot go on until the device has the start of the stream.
        let (status, head, body) = get_then(&url, "", || {
            assert!(!enc.growth().ended(), "the stream followed the encode");
            open.send(()).unwrap();
        });
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(!head.to_ascii_lowercase().contains("content-length"), "{head}");
        assert!(enc.growth().complete());
        enc.check().unwrap();
        let fin = std::fs::read(&out).unwrap();
        assert_eq!(body.len(), fin.len());
        // Everything after STREAMINFO is final when sent; STREAMINFO's MD5 and frame sizes
        // are filled in at the end.
        assert_eq!(&body[42..], &fin[42..]);
        assert_eq!(&body[..4], b"fLaC");
        let mut reader = dsd2pcm::flac::FlacReader::new(std::io::Cursor::new(body)).unwrap();
        assert_eq!(dsd2pcm::io::PcmRead::info(&reader).frames, 441_000);
        let mut all = 0u64;
        let mut buf = vec![Vec::new(), Vec::new()];
        loop {
            buf.iter_mut().for_each(Vec::clear);
            let n = dsd2pcm::io::PcmRead::read_frames(&mut reader, 4096, &mut buf).unwrap();
            if n == 0 {
                break;
            }
            all += n as u64;
        }
        assert_eq!(all, 441_000);
        // Complete now: a range gets its usual answer.
        let (status, _, part) = get(&url, "Range: bytes=10-19\r\n");
        assert_eq!((status.as_str(), part.as_slice()), ("HTTP/1.1 206 Partial Content", &fin[10..20]));
        drop(enc);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_range_request_waits_until_the_file_is_complete() {
        let (dir, wav) = setup("range", 6);
        let out = dir.join("out.flac");
        let enc =
            Encoding::start(slow(&wav, Duration::from_millis(10), None), 48_000, File::create(&out).unwrap())
                .unwrap();
        enc.wait_head(Duration::from_secs(1)).unwrap();
        let server = MediaServer::bind("127.0.0.1".parse().unwrap()).unwrap();
        let url = server.publish_growing(out.clone(), "audio/flac", "flac", Some(enc.growth()));
        let (status, head, part) = get(&url, "Range: bytes=100-\r\n");
        assert!(enc.growth().complete());
        let fin = std::fs::read(&out).unwrap();
        assert_eq!(status, "HTTP/1.1 206 Partial Content");
        assert!(
            head.contains(&format!("Content-Range: bytes 100-{}/{}", fin.len() - 1, fin.len())),
            "{head}"
        );
        assert_eq!(part, &fin[100..]);
        drop(enc);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failure_after_the_head_start_is_reported_and_cuts_the_stream() {
        let (dir, wav) = setup("fail", 10);
        let out = dir.join("out.flac");
        let file = File::create(&out).unwrap();
        // The 60th read is well after the gate, so the failure comes while the device reads.
        let (source, open) = gated(&wav, Some(60));
        let enc = Encoding::start(source, 48_000, file).unwrap();
        enc.wait_head(Duration::from_millis(200)).unwrap();
        let server = MediaServer::bind("127.0.0.1".parse().unwrap()).unwrap();
        let url = server.publish_growing(out.clone(), "audio/flac", "flac", Some(enc.growth()));
        let (status, _, body) = get_then(&url, "", || {
            assert!(!enc.growth().ended(), "the encode failed before the device had read anything");
            open.send(()).unwrap();
        });
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(enc.growth().failed());
        assert!(!body.is_empty());
        assert!(enc.check().is_err());
        // Once failed, the file is not offered any more.
        let (status, _, _) = get(&url, "");
        assert_eq!(status, "HTTP/1.1 503 Service Unavailable");
        drop(enc);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_an_encode_cancels_it_promptly() {
        let (dir, wav) = setup("cancel", 10);
        let out = dir.join("out.flac");
        let enc =
            Encoding::start(slow(&wav, Duration::from_millis(50), None), 48_000, File::create(&out).unwrap())
                .unwrap();
        let growth = enc.growth();
        let t = Instant::now();
        drop(enc);
        assert!(t.elapsed() < Duration::from_secs(2));
        assert!(growth.failed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
