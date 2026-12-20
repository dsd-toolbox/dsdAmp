//! Library paths. `add` and `lsinfo` stay inside one directory.

use std::path::{Component, Path, PathBuf};

/// The file or directory `uri` names, inside `root`. `root` is already canonical.
pub fn resolve(root: &Path, uri: &str) -> Result<PathBuf, &'static str> {
    if uri.len() > super::proto::MAX_LINE || uri.as_bytes().contains(&0) {
        return Err("bad path");
    }
    let decoded = percent_decode(uri)?;
    if decoded.as_bytes().contains(&0) || decoded.contains('\\') || decoded.starts_with('/') {
        return Err("bad path");
    }
    let mut out = root.to_path_buf();
    if !decoded.is_empty() {
        for part in decoded.split('/') {
            if part.is_empty() || part == "." || part == ".." || part.contains(':') {
                return Err("bad path");
            }
            if Path::new(part).components().any(|c| !matches!(c, Component::Normal(_))) {
                return Err("bad path");
            }
            out.push(part);
        }
    }
    confine(root, &out)
}

/// Canonical `path`, which must be a directory.
pub fn canonical_dir(path: &Path) -> Option<PathBuf> {
    let canon = path.canonicalize().ok()?;
    if canon.is_dir() { Some(canon) } else { None }
}

fn confine(root: &Path, path: &Path) -> Result<PathBuf, &'static str> {
    if path.exists() {
        let canon = path.canonicalize().map_err(|_| "bad path")?;
        if canon.starts_with(root) { Ok(canon) } else { Err("bad path") }
    } else {
        let parent = path.parent().ok_or("bad path")?;
        let name = path.file_name().ok_or("bad path")?;
        let parent = parent.canonicalize().map_err(|_| "bad path")?;
        if !parent.starts_with(root) {
            return Err("bad path");
        }
        Ok(parent.join(name))
    }
}

/// `full` relative to `root`, with `/` separators. `None` when `full` is outside `root`.
pub fn relative(root: &Path, full: &Path) -> Option<String> {
    let rel = full.strip_prefix(root).ok()?;
    let mut out = String::new();
    for c in rel.components() {
        let Component::Normal(part) = c else { return None };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(&part.to_string_lossy());
    }
    Some(out)
}

fn percent_decode(uri: &str) -> Result<String, &'static str> {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("bad path");
            }
            let hi = from_hex(bytes[i + 1]).ok_or("bad path")?;
            let lo = from_hex(bytes[i + 2]).ok_or("bad path")?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "bad path")
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_relative_file_resolves_and_a_parent_segment_does_not() {
        let root = canonical_dir(std::env::temp_dir().as_path()).expect("temp");
        let dir = root.join(format!("dsdamp-mpd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).expect("dir");
        let canon = canonical_dir(&dir).expect("canon");
        fs::write(canon.join("a.wav"), b"x").expect("file");
        let file = resolve(&canon, "a.wav").expect("file");
        assert_eq!(file, canon.join("a.wav"));
        assert_eq!(relative(&canon, &file).as_deref(), Some("a.wav"));
        assert!(resolve(&canon, "../a.wav").is_err());
        assert!(resolve(&canon, "/etc/passwd").is_err());
        assert!(resolve(&canon, "a/%2e%2e/x").is_err());
        assert!(resolve(&canon, "a.wav%00").is_err());
        let _ = fs::remove_dir_all(&canon);
    }
}
