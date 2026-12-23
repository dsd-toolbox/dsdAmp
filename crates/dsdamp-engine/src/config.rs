//! dsdamp's folder for its own files, and the one way they are written: whole, private to the
//! user, and never half there.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The folder for dsdamp's settings: `$XDG_CONFIG_HOME/dsdamp` where that is set, otherwise
/// the platform's own (`~/.config`, `~/Library/Application Support` or `%APPDATA%`). `None`
/// when the environment names no absolute folder. It may not exist yet.
pub fn config_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    if let Some(xdg) = var("XDG_CONFIG_HOME") {
        return Some(xdg.join("dsdamp"));
    }
    #[cfg(target_os = "macos")]
    let base = var("HOME").map(|home| home.join("Library").join("Application Support"));
    #[cfg(target_os = "windows")]
    let base = var("APPDATA");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let base = var("HOME").map(|home| home.join(".config"));
    base.map(|b| b.join("dsdamp"))
}

/// Replaces the file at `path` with `bytes`, readable by its owner only (`0600` on Unix). The
/// bytes go to a new file beside it, which is then renamed over it: a reader, a crash or a
/// second writer sees the old file or the new one, never a mixture. Missing folders are made.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "not a file in a folder");
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(invalid)?;
    fs::create_dir_all(parent)?;
    // The process, a count and the time: `create_new` refuses a name that is taken anyway.
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let mut name = OsString::from(".");
    name.push(path.file_name().ok_or_else(invalid)?);
    name.push(format!(".tmp-{}-{}-{nanos}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    let tmp = parent.join(name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_data());
    drop(file);
    let done = written.and_then(|()| fs::rename(&tmp, path));
    if done.is_err() {
        // The write's own error is the one to report.
        let _ = fs::remove_file(&tmp);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_whole_private_and_without_leftovers() {
        let dir = std::env::temp_dir().join(format!("dsdamp-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("deeper").join("a.json");
        write_private(&path, b"one, longer").unwrap();
        write_private(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // A folder can't be replaced by a file; the new file beside it is cleaned up.
        let folder = dir.join("deeper").join("folder");
        fs::create_dir_all(folder.join("full")).unwrap();
        assert!(write_private(&folder, b"x").is_err());
        assert!(write_private(Path::new("bare"), b"x").is_err());
        assert_eq!(fs::read_dir(dir.join("deeper")).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }
}
