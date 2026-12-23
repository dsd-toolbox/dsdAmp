//! One saved file: versioned JSON, read with a size limit and written whole.

use dsdamp_engine::config;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read as _};
use std::path::{Path, PathBuf};

/// How many unreadable files are kept aside. After that nothing is saved until one is removed.
const ASIDE_MAX: usize = 20;

/// What a file holds: a JSON object, with a `version` beside the fields of this type.
///
/// A field the file lacks takes its default (`#[serde(default)]`), so a new field needs no new
/// version. A field that changes meaning does.
pub trait Document: Serialize + DeserializeOwned + Default + Clone + PartialEq + Send {
    /// The version written, and the highest one read.
    const VERSION: u64;
    /// The most bytes read, and written.
    const MAX_BYTES: usize;

    /// Brings every value into its range. Runs on what was read and on what will be written,
    /// so what is written reads back unchanged.
    fn sanitise(&mut self);

    /// Leaves out what makes the file longer than [`Document::MAX_BYTES`]. `false` when there
    /// is nothing to leave out.
    fn shrink(&mut self) -> bool {
        false
    }
}

/// Why bytes are not a usable document.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Unusable {
    /// Not JSON, or not of this shape.
    #[error("damaged ({0})")]
    Damaged(String),
    /// Written by a newer dsdamp.
    #[error("from a newer dsdamp (version {0})")]
    Newer(u64),
    /// Longer than any file dsdamp writes.
    #[error("too large")]
    TooLarge,
}

#[derive(Deserialize)]
struct Header {
    version: u64,
}

#[derive(Serialize)]
struct Versioned<'a, T> {
    version: u64,
    #[serde(flatten)]
    document: &'a T,
}

/// Reads a document from the bytes of its file.
pub fn decode<T: Document>(bytes: &[u8]) -> Result<T, Unusable> {
    if bytes.len() > T::MAX_BYTES {
        return Err(Unusable::TooLarge);
    }
    let damaged = |e: serde_json::Error| Unusable::Damaged(e.to_string());
    // The version first: a newer file may have fields this one can't read.
    let header: Header = serde_json::from_slice(bytes).map_err(damaged)?;
    match header.version {
        0 => return Err(Unusable::Damaged("version 0".to_owned())),
        v if v > T::VERSION => return Err(Unusable::Newer(v)),
        _ => {}
    }
    let mut document: T = serde_json::from_slice(bytes).map_err(damaged)?;
    document.sanitise();
    Ok(document)
}

/// The bytes of `document`'s file, and whether [`Document::shrink`] had to leave something out.
pub fn encode<T: Document>(document: &T) -> io::Result<(Vec<u8>, bool)> {
    let write = |document: &T| -> io::Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(&Versioned { version: T::VERSION, document })?;
        bytes.push(b'\n');
        Ok(bytes)
    };
    let mut document = document.clone();
    document.sanitise();
    let bytes = write(&document)?;
    if bytes.len() <= T::MAX_BYTES {
        return Ok((bytes, false));
    }
    if document.shrink() {
        let bytes = write(&document)?;
        if bytes.len() <= T::MAX_BYTES {
            return Ok((bytes, true));
        }
    }
    Err(io::Error::other("too large to save"))
}

/// What [`Store::load`] found.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Loaded<T> {
    /// The saved values, or the defaults.
    pub document: T,
    /// What to tell the user, once: the file could not be used, and where it is now.
    pub problem: Option<String>,
    /// Whether the file may be written. `false` when it exists, could not be read and could
    /// not be moved aside: writing would destroy it.
    pub writable: bool,
}

/// Where a document is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    /// The file at `path`. Tests use this, so they never touch the user's own files.
    pub fn at(path: impl Into<PathBuf>) -> Store {
        Store { path: path.into() }
    }

    /// `name` in dsdamp's folder in the platform's config folder. `None` when the environment
    /// names no such folder.
    pub fn in_config_dir(name: &str) -> Option<Store> {
        config::config_dir().map(|dir| Store::at(dir.join(name)))
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file. This never fails: a missing file gives the defaults silently, and one
    /// that can't be used is moved aside, so nothing is lost and it is reported once.
    pub fn load<T: Document>(&self) -> Loaded<T> {
        let fresh = |problem, writable| Loaded { document: T::default(), problem, writable };
        let shown = self.path.display();
        let bytes = match self.read(T::MAX_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return fresh(None, true),
            Err(e) => {
                return fresh(Some(format!("can't read {shown} ({e}): nothing is saved this time")), false);
            }
        };
        let why = match decode(&bytes) {
            Ok(document) => return Loaded { document, problem: None, writable: true },
            Err(why) => why,
        };
        match self.set_aside(&why) {
            Ok(aside) => {
                let kept = aside.display();
                fresh(Some(format!("{shown} is {why}: kept as {kept}, starting with the defaults")), true)
            }
            Err(e) => fresh(
                Some(format!("{shown} is {why} and can't be moved aside ({e}): nothing is saved this time")),
                false,
            ),
        }
    }

    /// Writes the file whole, readable by its owner only. `Ok(true)` when it was too long and
    /// something was left out.
    pub fn save<T: Document>(&self, document: &T) -> io::Result<bool> {
        let (bytes, short) = encode(document)?;
        config::write_private(&self.path, &bytes)?;
        Ok(short)
    }

    /// The bytes, at most one more than `max`. `None` when there is no file.
    fn read(&self, max: usize) -> io::Result<Option<Vec<u8>>> {
        // Asked before opening: opening a pipe would wait for its writer.
        match fs::metadata(&self.path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(io::Error::other("not a file")),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        let mut bytes = Vec::new();
        File::open(&self.path)?.take(max as u64 + 1).read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    fn set_aside(&self, why: &Unusable) -> io::Result<PathBuf> {
        let kind = if matches!(why, Unusable::Newer(_)) { "newer" } else { "damaged" };
        for n in 1..=ASIDE_MAX {
            let mut name = self.path.clone().into_os_string();
            name.push(if n == 1 { format!(".{kind}") } else { format!(".{kind}-{n}") });
            let aside = PathBuf::from(name);
            if fs::symlink_metadata(&aside).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
                fs::rename(&self.path, &aside)?;
                return Ok(aside);
            }
        }
        Err(io::Error::other(format!("{ASIDE_MAX} files are kept already")))
    }
}
