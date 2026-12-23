//! M3U, M3U8 and PLS playlists: read into a list of files, with limits on hostile input.
//!
//! Relative entries resolve against the playlist's folder. `file://` URLs are decoded. Network
//! URLs (`http://` and the like) are counted as skipped: no network source exists yet. A
//! `.m3u` that is not valid UTF-8 is read as Windows-1252, the encoding older players wrote.

use crate::error::{Error, Result};
use std::path::{Path, PathBuf};

/// Limits for [`parse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Largest playlist file, in bytes.
    pub bytes: usize,
    /// Most entries kept; the rest are counted as skipped.
    pub entries: usize,
    /// Longest entry, in bytes; longer ones are skipped.
    pub line: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { bytes: 1 << 20, entries: 10_000, line: 4096 }
    }
}

/// A playlist read into files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlaylistFile {
    /// The files, in playlist order.
    pub entries: Vec<PathBuf>,
    /// Entries left out: network URLs, over-long lines, empty `file://` URLs, or past the
    /// entry limit.
    pub skipped: usize,
}

/// The playlist kinds [`parse`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    /// `.m3u`: UTF-8, or Windows-1252 when not valid UTF-8.
    M3u,
    /// `.m3u8`: UTF-8.
    M3u8,
    /// `.pls`: `FileN=` keys under `[playlist]`.
    Pls,
}

impl Kind {
    /// The kind for a file name, by extension (any case).
    pub fn from_path(path: &Path) -> Option<Kind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "m3u" => Some(Kind::M3u),
            "m3u8" => Some(Kind::M3u8),
            "pls" => Some(Kind::Pls),
            _ => None,
        }
    }
}

/// Whether `path` names a playlist [`read`] can open.
pub fn is_playlist(path: &Path) -> bool {
    Kind::from_path(path).is_some()
}

/// Reads the playlist at `path`; relative entries resolve against its folder.
pub fn read(path: &Path, limits: Limits) -> Result<PlaylistFile> {
    let kind = Kind::from_path(path)
        .ok_or_else(|| Error::Unsupported(format!("not a playlist: {}", path.display())))?;
    crate::regular::check(path)?;
    let len = std::fs::metadata(path)?.len();
    if len > limits.bytes as u64 {
        return Err(Error::Unsupported(format!("playlist larger than {} bytes", limits.bytes)));
    }
    let bytes = std::fs::read(path)?;
    let base = path.parent().unwrap_or_else(|| Path::new(""));
    parse(&bytes, kind, base, limits)
}

/// Reads playlist `bytes` of `kind`; relative entries resolve against `base`.
pub fn parse(bytes: &[u8], kind: Kind, base: &Path, limits: Limits) -> Result<PlaylistFile> {
    if bytes.len() > limits.bytes {
        return Err(Error::Unsupported(format!("playlist larger than {} bytes", limits.bytes)));
    }
    let text = decode(bytes, kind);
    let raw: Vec<&str> = match kind {
        Kind::M3u | Kind::M3u8 => {
            text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect()
        }
        Kind::Pls => pls_entries(&text),
    };
    let mut out = PlaylistFile::default();
    for entry in raw {
        if out.entries.len() >= limits.entries || entry.len() > limits.line {
            out.skipped += 1;
            continue;
        }
        match resolve(entry, base) {
            Some(p) => out.entries.push(p),
            None => out.skipped += 1,
        }
    }
    Ok(out)
}

/// The text of `bytes`, without a byte-order mark.
fn decode(bytes: &[u8], kind: Kind) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) if kind == Kind::M3u8 => String::from_utf8_lossy(bytes).into_owned(),
        Err(_) => bytes.iter().map(|b| windows_1252(*b)).collect(),
    }
}

/// `FileN=` values of a PLS, ordered by N. Duplicate numbers keep the first.
fn pls_entries(text: &str) -> Vec<&str> {
    let mut numbered: Vec<(u64, &str)> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        let key = key.trim();
        let Some(n) = key.get(..4).filter(|k| k.eq_ignore_ascii_case("file")).and(key.get(4..)) else {
            continue;
        };
        let Ok(n) = n.parse::<u64>() else { continue };
        if !numbered.iter().any(|(m, _)| *m == n) {
            numbered.push((n, value.trim()));
        }
    }
    numbered.sort_by_key(|(n, _)| *n);
    numbered.into_iter().map(|(_, v)| v).filter(|v| !v.is_empty()).collect()
}

/// A file path for one entry, or `None` for a network URL or an empty `file://`.
fn resolve(entry: &str, base: &Path) -> Option<PathBuf> {
    let lower = entry.get(..7).map(str::to_ascii_lowercase);
    if lower.as_deref() == Some("file://") {
        let rest = &entry[7..];
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        let decoded = percent_decode(rest)?;
        // file:///C:/Music on Windows: drop the slash before the drive letter.
        let decoded = match decoded.as_bytes() {
            [b'/', d, b':', ..] if d.is_ascii_alphabetic() && cfg!(windows) => decoded[1..].to_owned(),
            _ => decoded,
        };
        return (!decoded.is_empty()).then(|| PathBuf::from(decoded));
    }
    if let Some((scheme, _)) = entry.split_once("://") {
        if !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
            return None;
        }
    }
    let native = if cfg!(windows) { entry.to_owned() } else { entry.replace('\\', "/") };
    let path = PathBuf::from(native);
    Some(if path.is_absolute() || looks_like_drive(entry) { path } else { base.join(path) })
}

/// `C:\` or `C:/`: absolute on Windows, and not to be joined to a folder elsewhere either.
fn looks_like_drive(entry: &str) -> bool {
    let b = entry.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// `%XX` decoding into UTF-8 text; `None` for invalid escapes or bytes.
fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// One Windows-1252 byte as a character.
fn windows_1252(b: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
        '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
    ];
    match b {
        0x80..=0x9F => HIGH[usize::from(b - 0x80)],
        _ => char::from(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m3u(text: &[u8]) -> PlaylistFile {
        parse(text, Kind::M3u, Path::new("/music/lists"), Limits::default()).unwrap()
    }

    #[test]
    fn m3u_resolves_relative_entries_and_skips_comments_and_urls() {
        let list = m3u(
            b"\xEF\xBB\xBF#EXTM3U\n#EXTINF:123,A - B\n01 - One.flac\r\n\n../Two.dsf\n/abs/Three.wav\nhttp://radio.example/stream\n",
        );
        assert_eq!(
            list.entries,
            vec![
                PathBuf::from("/music/lists/01 - One.flac"),
                PathBuf::from("/music/lists/../Two.dsf"),
                PathBuf::from("/abs/Three.wav"),
            ]
        );
        assert_eq!(list.skipped, 1);
    }

    #[test]
    fn file_urls_are_decoded() {
        let list = m3u(b"file:///music/Caf%C3%A9%20Song.flac\nfile://localhost/x/y.dsf\nfile://\n");
        assert_eq!(list.entries, vec![PathBuf::from("/music/Café Song.flac"), PathBuf::from("/x/y.dsf")]);
        assert_eq!(list.skipped, 1);
    }

    #[test]
    fn m3u_falls_back_to_windows_1252() {
        let list = m3u(b"Caf\xE9 \x96 \x80.flac\n");
        assert_eq!(list.entries, vec![PathBuf::from("/music/lists/Café – €.flac")]);
    }

    #[cfg(not(windows))]
    #[test]
    fn windows_separators_and_drives() {
        let list = m3u(b"Album\\01.flac\nC:\\Music\\02.flac\n");
        assert_eq!(
            list.entries,
            vec![PathBuf::from("/music/lists/Album/01.flac"), PathBuf::from("C:/Music/02.flac")]
        );
    }

    #[test]
    fn pls_orders_by_number() {
        let text = b"[playlist]\nFile2=b.flac\nTitle1=One\nfile1=a.flac\nFile10=c.flac\nNumberOfEntries=3\nFile1=dup.flac\n";
        let list = parse(text, Kind::Pls, Path::new("/p"), Limits::default()).unwrap();
        assert_eq!(
            list.entries,
            vec![PathBuf::from("/p/a.flac"), PathBuf::from("/p/b.flac"), PathBuf::from("/p/c.flac")]
        );
    }

    #[test]
    fn limits_hold() {
        let limits = Limits { bytes: 64, entries: 2, line: 8 };
        let list =
            parse(b"a.flac\nb.flac\nc.flac\nlong-name.flac\n", Kind::M3u8, Path::new(""), limits).unwrap();
        assert_eq!(list.entries.len(), 2);
        assert_eq!(list.skipped, 2);
        assert!(parse(&[b'a'; 65], Kind::M3u, Path::new(""), limits).is_err());
    }

    #[test]
    fn kind_by_extension() {
        assert_eq!(Kind::from_path(Path::new("x.M3U8")), Some(Kind::M3u8));
        assert!(is_playlist(Path::new("a/b.pls")));
        assert!(!is_playlist(Path::new("a/b.flac")));
    }
}
