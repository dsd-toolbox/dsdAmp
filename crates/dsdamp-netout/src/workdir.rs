//! A private directory for the FLAC files a speaker pulls.
//!
//! The directory is new on every run: made with a name nobody can predict, with mode 0700 on
//! Unix, and never reused (creation fails if the name exists). It is under
//! `$XDG_RUNTIME_DIR` when that is set (a per-user directory), else in the system temporary
//! directory. Files in it are created with `create_new` and mode 0600, so a planted file or
//! symbolic link is never opened or followed. No dependency is added for this: the `tempfile`
//! crate does the same, but this is a few lines over the standard library.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// A directory only this run can use; it and its contents are removed on drop.
#[derive(Debug)]
pub(crate) struct WorkDir {
    path: PathBuf,
}

/// How many names are tried before giving up.
const TRIES: usize = 16;

impl WorkDir {
    /// A new directory for `kind` (for example `sonos`) in `$XDG_RUNTIME_DIR` or the system
    /// temporary directory.
    pub(crate) fn create(kind: &str) -> io::Result<WorkDir> {
        let runtime =
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute() && p.is_dir());
        WorkDir::create_in(&runtime.unwrap_or_else(std::env::temp_dir), kind)
    }

    /// A new directory for `kind` inside `base`, under a name made of random bits.
    pub(crate) fn create_in(base: &Path, kind: &str) -> io::Result<WorkDir> {
        for _ in 0..TRIES {
            let name = format!("dsdamp-{kind}-{}-{:016x}", std::process::id(), crate::http::random_u64());
            match WorkDir::create_named(base, &name) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                other => return other,
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "no unused directory name"))
    }

    /// Makes `base/name`, which must not exist (a directory, file or link already there is an
    /// [`io::ErrorKind::AlreadyExists`] error, never reused).
    pub(crate) fn create_named(base: &Path, name: &str) -> io::Result<WorkDir> {
        let path = base.join(name);
        let mut b = DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&path)?;
        Ok(WorkDir { path })
    }

    /// The directory.
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Creates the new file `name` in the directory (it must not exist), owner-only.
    pub(crate) fn create_file(&self, name: &str) -> io::Result<(File, PathBuf)> {
        let path = self.path.join(name);
        let mut o = OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        Ok((o.open(&path)?, path))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        // Ours alone (made new, mode 0700), so removing everything in it is safe.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> PathBuf {
        std::env::temp_dir().join(format!("dsdamp-netout-workdir-{}", crate::http::random_u64()))
    }

    #[cfg(unix)]
    #[test]
    fn the_directory_and_its_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let b = base();
        std::fs::create_dir_all(&b).unwrap();
        let d = WorkDir::create_in(&b, "test").unwrap();
        assert_eq!(std::fs::metadata(d.path()).unwrap().permissions().mode() & 0o777, 0o700);
        let (_, f) = d.create_file("track-1.flac").unwrap();
        assert_eq!(std::fs::metadata(f).unwrap().permissions().mode() & 0o777, 0o600);
        drop(d);
        let _ = std::fs::remove_dir_all(b);
    }

    #[test]
    fn an_existing_directory_is_never_reused() {
        let b = base();
        std::fs::create_dir_all(&b).unwrap();
        // Planted by someone else before us: a directory with a file in it.
        let planted = b.join("dsdamp-x-1");
        std::fs::create_dir(&planted).unwrap();
        std::fs::write(planted.join("keep"), b"theirs").unwrap();
        let e = WorkDir::create_named(&b, "dsdamp-x-1").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(planted.join("keep")).unwrap(), b"theirs");
        // A symbolic link in the way is not followed either.
        #[cfg(unix)]
        {
            let target = b.join("victim");
            std::fs::create_dir(&target).unwrap();
            std::os::unix::fs::symlink(&target, b.join("dsdamp-x-2")).unwrap();
            let e = WorkDir::create_named(&b, "dsdamp-x-2").unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        }
        // Each run gets its own, and it is gone when dropped.
        let (one, two) = (WorkDir::create_in(&b, "x").unwrap(), WorkDir::create_in(&b, "x").unwrap());
        assert_ne!(one.path(), two.path());
        let gone = one.path().to_owned();
        drop(one);
        assert!(!gone.exists());
        drop(two);
        let _ = std::fs::remove_dir_all(b);
    }

    #[test]
    fn files_are_never_reused_or_followed() {
        let b = base();
        std::fs::create_dir_all(&b).unwrap();
        let d = WorkDir::create_in(&b, "test").unwrap();
        d.create_file("track-1.flac").unwrap();
        assert_eq!(d.create_file("track-1.flac").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        #[cfg(unix)]
        {
            let victim = b.join("victim");
            std::fs::write(&victim, b"important").unwrap();
            std::os::unix::fs::symlink(&victim, d.path().join("track-2.flac")).unwrap();
            assert!(d.create_file("track-2.flac").is_err());
            assert_eq!(std::fs::read(&victim).unwrap(), b"important");
        }
        drop(d);
        let _ = std::fs::remove_dir_all(b);
    }
}
