//! Refuses a path that is not a regular file before it is opened.
//!
//! A front end on another machine names the paths. Opening a named pipe waits for a writer that
//! may never come and would hang the player's thread; a device such as `/dev/zero` has no end.

use crate::error::{Error, Result};
use std::path::Path;

/// [`Error::Unsupported`] when `path` is not a regular file. Links are followed.
pub(crate) fn check(path: &Path) -> Result<()> {
    if std::fs::metadata(path)?.is_file() {
        Ok(())
    } else {
        Err(Error::Unsupported("not a regular file".to_owned()))
    }
}

#[cfg(all(test, unix, not(miri)))]
mod tests {
    use super::*;

    #[test]
    fn a_pipe_a_device_and_a_folder_are_refused_without_waiting() {
        let dir = std::env::temp_dir().join(format!("dsdamp-regular-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["pipe.wav", "pipe.iso", "pipe.m3u"] {
            let pipe = dir.join(name);
            assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
            if name.ends_with("m3u") {
                assert!(crate::playlist_file::read(&pipe, Default::default()).is_err());
            } else {
                assert!(crate::source::open(&pipe).is_err(), "{name}");
            }
        }
        assert!(crate::source::open(Path::new("/dev/zero")).is_err());
        assert!(check(&dir).is_err());
        std::fs::write(dir.join("file"), b"x").unwrap();
        assert!(check(&dir.join("file")).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
