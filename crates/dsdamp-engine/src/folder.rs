//! Folders: read recursively into the playable files they hold, with limits.
//!
//! The order is the same on every run and every system: the files of a folder first, then its
//! subfolders, each in natural order (`2.flac` before `10.flac`, upper and lower case alike).
//! Only names with a playable extension count ([`EXTENSIONS`]). Names that start with a dot are
//! left out: they are hidden files and the `._` companions macOS writes to network shares.
//! Playlists inside a folder are left out too, because they list files the folder already
//! holds. Symbolic links are followed, and a folder is read once however many links lead to it,
//! so a loop ends.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as Atomic};

use crate::error::{Error, Result};

/// The extensions of the files the engine plays, in lower case.
pub const EXTENSIONS: [&str; 5] = ["dsf", "dff", "wav", "flac", "iso"];

/// Limits for [`read`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Most files kept, the same as a playlist's.
    pub files: usize,
    /// Most levels of subfolders below the folder.
    pub depth: usize,
    /// Most directory entries looked at, playable or not.
    pub visited: usize,
    /// Most entries in [`Folder::problems`].
    pub problems: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { files: 10_000, depth: 32, visited: 200_000, problems: 20 }
    }
}

/// A folder read into files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Folder {
    /// The playable files, in order.
    pub files: Vec<PathBuf>,
    /// What was left out and why: subfolders that can't be read, and limits reached. The
    /// files are still good.
    pub problems: Vec<(PathBuf, String)>,
}

/// Whether `path` has a playable extension (any ASCII case).
pub fn is_playable(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|known| e.eq_ignore_ascii_case(known)))
}

/// Reads the folder at `path` and its subfolders. `cancel` is checked between directory
/// entries.
///
/// # Errors
///
/// When the folder itself can't be read, when it holds nothing playable, or when `cancel` was
/// set ([`Error::Cancelled`]).
pub fn read(path: &Path, limits: Limits, cancel: &AtomicBool) -> Result<Folder> {
    let mut walk =
        Walk { limits, cancel, seen: HashSet::new(), visited: 0, unlisted: 0, out: Folder::default() };
    walk.seen.insert(path.canonicalize()?);
    // Folders still to read, the next one last.
    let mut pending = vec![(path.to_path_buf(), 0)];
    while let Some((dir, depth)) = pending.pop() {
        match walk.list(&dir) {
            Ok(subfolders) => pending.extend(subfolders.into_iter().rev().map(|d| (d, depth + 1))),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // The folder itself.
            Err(e) if depth == 0 => return Err(e),
            Err(e) => walk.problem(dir, e.to_string()),
        }
        if walk.out.files.len() > limits.files {
            walk.out.files.truncate(limits.files);
            walk.stopped(path, format!("only its first {} files are used", limits.files));
            break;
        }
        if walk.visited > limits.visited {
            walk.stopped(path, format!("too large: only {} entries were looked at", limits.visited));
            break;
        }
        while pending.last().is_some_and(|(_, d)| *d > limits.depth) {
            if let Some((deep, _)) = pending.pop() {
                walk.problem(deep, format!("more than {} folders deep", limits.depth));
            }
        }
    }
    if walk.unlisted > 0 {
        let more = format!("{} more of its subfolders were left out", walk.unlisted);
        walk.out.problems.push((path.to_path_buf(), more));
    }
    if walk.out.files.is_empty() && walk.out.problems.is_empty() {
        return Err(Error::Unsupported("no playable files in this folder".to_owned()));
    }
    Ok(walk.out)
}

struct Walk<'a> {
    limits: Limits,
    cancel: &'a AtomicBool,
    /// Real paths of the folders read or waiting to be read.
    seen: HashSet<PathBuf>,
    visited: usize,
    /// Problems past the limit.
    unlisted: usize,
    out: Folder,
}

impl Walk<'_> {
    /// Adds the files of `dir` and returns its subfolders, both in natural order.
    fn list(&mut self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        let mut folders = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            if self.cancel.load(Atomic::Relaxed) {
                return Err(Error::Cancelled);
            }
            self.visited += 1;
            if self.visited > self.limits.visited {
                break;
            }
            // A share that goes away part-way: keep what was listed.
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    self.problem(dir.to_path_buf(), e.to_string());
                    break;
                }
            };
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let path = entry.path();
            let kind = match entry.file_type() {
                // A link that leads nowhere is left out.
                Ok(kind) if kind.is_symlink() => match std::fs::metadata(&path) {
                    Ok(target) => target.file_type(),
                    Err(_) => continue,
                },
                Ok(kind) => kind,
                Err(_) => continue,
            };
            if kind.is_dir() {
                folders.push(name);
            } else if kind.is_file() && is_playable(&path) {
                files.push(name);
            }
        }
        self.out.files.extend(in_order(files).into_iter().map(|name| dir.join(name)));
        let mut subfolders = Vec::with_capacity(folders.len());
        for folder in in_order(folders).into_iter().map(|name| dir.join(name)) {
            if self.cancel.load(Atomic::Relaxed) {
                return Err(Error::Cancelled);
            }
            match folder.canonicalize() {
                Ok(real) => {
                    if self.seen.insert(real) {
                        subfolders.push(folder);
                    }
                }
                Err(e) => self.problem(folder, e.to_string()),
            }
        }
        Ok(subfolders)
    }

    fn problem(&mut self, path: PathBuf, why: String) {
        if self.out.problems.len() < self.limits.problems {
            self.out.problems.push((path, why));
        } else {
            self.unlisted += 1;
        }
    }

    /// A limit ended the walk. Always listed.
    fn stopped(&mut self, path: &Path, why: String) {
        self.out.problems.push((path.to_path_buf(), why));
    }
}

/// `names` in natural order. Names that differ only in case or in leading zeros are ordered by
/// their bytes, so the order never depends on the file system.
fn in_order(names: Vec<OsString>) -> Vec<OsString> {
    let mut keyed: Vec<(String, OsString)> =
        names.into_iter().map(|n| (n.to_string_lossy().to_lowercase(), n)).collect();
    keyed.sort_by(|(a, x), (b, y)| natural(a, b).then_with(|| x.cmp(y)));
    keyed.into_iter().map(|(_, name)| name).collect()
}

/// Compares two names with each run of ASCII digits as one number, of any length.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let (m, n) = (number(&mut a), number(&mut b));
            // Without leading zeros, the longer number is the larger one.
            let order = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
            if order != Ordering::Equal {
                return order;
            }
        } else {
            if x != y {
                return x.cmp(&y);
            }
            a = &a[x.len_utf8()..];
            b = &b[y.len_utf8()..];
        }
    }
}

/// Takes the digits at the start of `s`, and returns them without leading zeros.
fn number<'a>(s: &mut &'a str) -> &'a str {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (digits, rest) = s.split_at(end);
    *s = rest;
    digits.trim_start_matches('0')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A folder for one test, removed at the end.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str, files: &[&str]) -> Scratch {
            let dir = std::env::temp_dir().join(format!("dsdamp-folder-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            for f in files {
                let path = dir.join(f);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, b"").unwrap();
            }
            Scratch(dir)
        }

        fn read(&self, limits: Limits) -> Result<Folder> {
            read(&self.0, limits, &AtomicBool::new(false))
        }

        /// The files of `folder`, relative to the scratch folder, with `/`.
        fn names(&self, folder: &Folder) -> Vec<String> {
            let rel = |p: &PathBuf| p.strip_prefix(&self.0).unwrap().to_string_lossy().replace('\\', "/");
            folder.files.iter().map(rel).collect()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn files_come_before_subfolders_in_natural_order() {
        let dir = Scratch::new(
            "order",
            &[
                "10 - Ten.flac",
                "2 - Two.dsf",
                "01 - One.WAV",
                "CD10/1.dff",
                "cd2/b.flac",
                "cd2/A.flac",
                "cd2/extra/x.iso",
                "cover.jpg",
                "list.m3u",
                "noext",
                "._2 - Two.dsf",
                ".hidden/h.flac",
            ],
        );
        let folder = dir.read(Limits::default()).unwrap();
        assert_eq!(
            dir.names(&folder),
            [
                "01 - One.WAV",
                "2 - Two.dsf",
                "10 - Ten.flac",
                "cd2/A.flac",
                "cd2/b.flac",
                "cd2/extra/x.iso",
                "CD10/1.dff",
            ]
        );
        assert!(folder.problems.is_empty());
        assert_eq!(folder, dir.read(Limits::default()).unwrap());
    }

    #[test]
    fn a_folder_named_like_a_track_is_a_folder() {
        let dir = Scratch::new("dirname", &["album.flac/1.flac"]);
        let folder = dir.read(Limits::default()).unwrap();
        assert_eq!(dir.names(&folder), ["album.flac/1.flac"]);
    }

    #[test]
    fn empty_and_missing_folders_are_errors() {
        let dir = Scratch::new("empty", &["notes.txt", "sub/cover.png"]);
        assert!(dir.read(Limits::default()).unwrap_err().to_string().contains("no playable files"));
        assert!(matches!(
            read(&dir.0.join("gone"), Limits::default(), &AtomicBool::new(false)),
            Err(Error::Io(_))
        ));
    }

    #[test]
    fn limits_hold_and_are_reported() {
        let dir = Scratch::new("limits", &["1.flac", "2.flac", "3.flac", "a/4.flac", "a/b/5.flac"]);
        let few = dir.read(Limits { files: 2, ..Limits::default() }).unwrap();
        assert_eq!(dir.names(&few), ["1.flac", "2.flac"]);
        assert_eq!(few.problems.len(), 1);
        // Exactly at the limit nothing is left out.
        let all = dir.read(Limits { files: 5, ..Limits::default() }).unwrap();
        assert_eq!((all.files.len(), all.problems.len()), (5, 0));
        let shallow = dir.read(Limits { depth: 1, ..Limits::default() }).unwrap();
        assert_eq!(dir.names(&shallow), ["1.flac", "2.flac", "3.flac", "a/4.flac"]);
        assert_eq!(shallow.problems[0].0, dir.0.join("a").join("b"));
        let short = dir.read(Limits { visited: 2, ..Limits::default() }).unwrap();
        assert!(short.files.len() <= 2);
        assert_eq!(short.problems.len(), 1);
    }

    #[test]
    fn many_problems_are_summed_up() {
        let dir = Scratch::new("problems", &["a/1.flac", "b/1.flac", "c/1.flac", "0.flac"]);
        let folder = dir.read(Limits { depth: 0, problems: 1, ..Limits::default() }).unwrap();
        assert_eq!(dir.names(&folder), ["0.flac"]);
        assert_eq!(folder.problems.len(), 2);
        assert!(folder.problems[1].1.contains("2 more"), "{:?}", folder.problems);
    }

    #[test]
    fn cancel_stops_the_walk() {
        let dir = Scratch::new("cancel", &["1.flac"]);
        assert!(matches!(read(&dir.0, Limits::default(), &AtomicBool::new(true)), Err(Error::Cancelled)));
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_once_and_loops_end() {
        use std::os::unix::fs::symlink;
        let dir = Scratch::new("links", &["a/1.flac", "b/2.flac"]);
        symlink(&dir.0, dir.0.join("a").join("up")).unwrap();
        symlink(dir.0.join("a"), dir.0.join("b").join("again")).unwrap();
        symlink(dir.0.join("b").join("2.flac"), dir.0.join("linked.flac")).unwrap();
        symlink(dir.0.join("gone.flac"), dir.0.join("broken.flac")).unwrap();
        symlink("self.flac", dir.0.join("self.flac")).unwrap();
        let folder = dir.read(Limits::default()).unwrap();
        assert_eq!(dir.names(&folder), ["linked.flac", "a/1.flac", "b/2.flac"]);
        assert!(folder.problems.is_empty(), "{:?}", folder.problems);
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_named_like_a_track_is_left_out() {
        let dir = Scratch::new("pipe", &["1.flac"]);
        let made = std::process::Command::new("mkfifo").arg(dir.0.join("0.flac")).status();
        if made.is_ok_and(|s| s.success()) {
            assert_eq!(dir.names(&dir.read(Limits::default()).unwrap()), ["1.flac"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_subfolder_is_reported_and_the_rest_is_kept() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = Scratch::new("denied", &["a/1.flac", "b/2.flac"]);
        let locked = dir.0.join("a");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = fs::read_dir(&locked).is_err();
        let folder = dir.read(Limits::default());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        // Root reads everything, so there is nothing to check then.
        if denied {
            let folder = folder.unwrap();
            assert_eq!(dir.names(&folder), ["b/2.flac"]);
            assert_eq!(folder.problems.len(), 1);
            assert_eq!(folder.problems[0].0, locked);
        }
    }

    #[test]
    fn natural_order() {
        let sorted = ["", "1", "1a", "2", "9", "10", "010b", "a", "a1", "a02", "a10", "b", "é"];
        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                assert_eq!(natural(a, b), i.cmp(&j), "{a:?} {b:?}");
            }
        }
        assert_eq!(natural("track 007", "track 7"), Ordering::Equal);
        assert_eq!(natural("99999999999999999999999998", "99999999999999999999999999"), Ordering::Less);
        // Equal by number: the bytes decide.
        let names = ["7.flac", "07.flac", "A.flac", "a.flac"].map(OsString::from).to_vec();
        assert_eq!(in_order(names), ["07.flac", "7.flac", "A.flac", "a.flac"]);
    }
}
