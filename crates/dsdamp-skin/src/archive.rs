//! The zip archives skins ship in: a reader for untrusted `.wsz` files and a small writer.
//!
//! Only what skins use: stored and deflated entries in a single-disk archive without zip64 or
//! encryption. Every offset and size is checked against the input, the directory is read from
//! the archive's end record, and inflating stops at the caller's limit, so a hostile archive
//! costs at most the limits it is read with.

/// Why an archive or an entry could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ArchiveError {
    /// No end-of-directory record: not a zip archive.
    #[error("not a zip archive")]
    NotZip,
    /// A record points outside the file, or a signature is wrong.
    #[error("damaged zip archive: {0}")]
    Damaged(&'static str),
    /// Zip64, multi-disk archives or encrypted entries.
    #[error("unsupported zip feature: {0}")]
    Unsupported(&'static str),
    /// More entries than the caller allows.
    #[error("{0} entries, over the limit")]
    TooManyEntries(usize),
    /// An entry unpacks to more than the caller allows.
    #[error("entry unpacks to over the limit")]
    TooLarge,
    /// The unpacked bytes don't match the entry's checksum.
    #[error("checksum mismatch")]
    Checksum,
}

/// One file in an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The entry's path in the archive (lossily decoded).
    pub name: String,
    method: u16,
    flags: u16,
    crc: u32,
    compressed: u32,
    size: u32,
    local_offset: u32,
}

impl Entry {
    /// Whether the entry is a folder.
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/') || self.name.ends_with('\\')
    }

    /// The size the entry claims when unpacked (it can lie; reading never trusts it).
    pub fn size(&self) -> u32 {
        self.size
    }
}

/// A parsed archive: its directory, over the bytes it was read from.
#[derive(Debug)]
pub struct Archive<'a> {
    bytes: &'a [u8],
    entries: Vec<Entry>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

const EOCD: u32 = 0x0605_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;
const DAMAGED_CD: ArchiveError = ArchiveError::Damaged("central directory");

impl<'a> Archive<'a> {
    /// Reads the directory of `bytes`, allowing at most `max_entries` entries.
    ///
    /// # Errors
    ///
    /// When `bytes` is not a zip archive this reader supports, or lists too many entries.
    pub fn parse(bytes: &'a [u8], max_entries: usize) -> Result<Archive<'a>, ArchiveError> {
        // The end record is 22 bytes plus a comment of up to 65535: search backwards.
        let lowest = bytes.len().saturating_sub(22 + 0xFFFF);
        let eocd = (lowest..=bytes.len().saturating_sub(22))
            .rev()
            .find(|&i| u32_at(bytes, i) == Some(EOCD))
            .ok_or(ArchiveError::NotZip)?;
        let field = |off: usize| u16_at(bytes, eocd + off).ok_or(ArchiveError::NotZip);
        let (disk, cd_disk, on_disk, count) = (field(4)?, field(6)?, field(8)?, field(10)?);
        if disk != 0 || cd_disk != 0 || on_disk != count {
            return Err(ArchiveError::Unsupported("multi-disk archive"));
        }
        let cd_size = u32_at(bytes, eocd + 12).ok_or(ArchiveError::NotZip)?;
        let cd_offset = u32_at(bytes, eocd + 16).ok_or(ArchiveError::NotZip)?;
        if count == 0xFFFF || cd_size == u32::MAX || cd_offset == u32::MAX {
            return Err(ArchiveError::Unsupported("zip64"));
        }
        let count = usize::from(count);
        if count > max_entries {
            return Err(ArchiveError::TooManyEntries(count));
        }
        let start = usize::try_from(cd_offset).map_err(|_| DAMAGED_CD)?;
        let end = start.checked_add(usize::try_from(cd_size).map_err(|_| DAMAGED_CD)?).ok_or(DAMAGED_CD)?;
        let cd = bytes.get(start..end.min(eocd)).ok_or(DAMAGED_CD)?;
        let mut entries = Vec::with_capacity(count);
        let mut at = 0usize;
        for _ in 0..count {
            if u32_at(cd, at) != Some(CENTRAL) {
                return Err(DAMAGED_CD);
            }
            let h = |off: usize| u16_at(cd, at + off).ok_or(DAMAGED_CD);
            let w = |off: usize| u32_at(cd, at + off).ok_or(DAMAGED_CD);
            let (name_len, extra_len, comment_len) =
                (usize::from(h(28)?), usize::from(h(30)?), usize::from(h(32)?));
            let name_at = at + 46;
            let name = cd.get(name_at..name_at + name_len).ok_or(DAMAGED_CD)?;
            entries.push(Entry {
                name: String::from_utf8_lossy(name).into_owned(),
                flags: h(8)?,
                method: h(10)?,
                crc: w(16)?,
                compressed: w(20)?,
                size: w(24)?,
                local_offset: w(42)?,
            });
            at = name_at + name_len + extra_len + comment_len;
        }
        Ok(Archive { bytes, entries })
    }

    /// The archive's entries, in directory order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The unpacked bytes of `entry`, at most `limit` of them.
    ///
    /// # Errors
    ///
    /// When the entry is damaged, encrypted, uses another method than stored or deflate, or
    /// unpacks to more than `limit` bytes.
    pub fn read(&self, entry: &Entry, limit: usize) -> Result<Vec<u8>, ArchiveError> {
        const DAMAGED: ArchiveError = ArchiveError::Damaged("local header");
        if entry.flags & 1 != 0 {
            return Err(ArchiveError::Unsupported("encrypted entry"));
        }
        if entry.compressed == u32::MAX || entry.size == u32::MAX {
            return Err(ArchiveError::Unsupported("zip64"));
        }
        let at = usize::try_from(entry.local_offset).map_err(|_| DAMAGED)?;
        if u32_at(self.bytes, at) != Some(LOCAL) {
            return Err(DAMAGED);
        }
        let name_len = usize::from(u16_at(self.bytes, at + 26).ok_or(DAMAGED)?);
        let extra_len = usize::from(u16_at(self.bytes, at + 28).ok_or(DAMAGED)?);
        let start = at + 30 + name_len + extra_len;
        let len = usize::try_from(entry.compressed).map_err(|_| DAMAGED)?;
        let data = self.bytes.get(start..start.checked_add(len).ok_or(DAMAGED)?).ok_or(DAMAGED)?;
        let out = match entry.method {
            0 if data.len() > limit => return Err(ArchiveError::TooLarge),
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, limit).map_err(|e| {
                if e.status == miniz_oxide::inflate::TINFLStatus::HasMoreOutput {
                    ArchiveError::TooLarge
                } else {
                    ArchiveError::Damaged("deflate stream")
                }
            })?,
            _ => return Err(ArchiveError::Unsupported("compression method")),
        };
        if crc32(&out) != entry.crc {
            return Err(ArchiveError::Checksum);
        }
        Ok(out)
    }
}

/// CRC-32 (IEEE), as zip uses.
fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !data.iter().fold(u32::MAX, |c, &b| TABLE[usize::from((c as u8) ^ b)] ^ (c >> 8))
}

/// A zip archive of `files` (path, bytes), stored without compression: for exporting a skin
/// and for tests. Files over 4 GiB or more than 65535 files are left out (zip without zip64).
pub fn write_stored(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut count: u16 = 0;
    for (name, data) in files {
        let (Ok(size), Ok(name_len), Ok(offset)) =
            (u32::try_from(data.len()), u16::try_from(name.len()), u32::try_from(out.len()))
        else {
            continue;
        };
        if count == u16::MAX {
            break;
        }
        let crc = crc32(data);
        // version 2.0, UTF-8 names (flag bit 11), stored, no time.
        let common = |v: &mut Vec<u8>| {
            v.extend_from_slice(&20u16.to_le_bytes());
            v.extend_from_slice(&0x0800u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&[0, 0, 0x21, 0]);
            v.extend_from_slice(&crc.to_le_bytes());
            v.extend_from_slice(&size.to_le_bytes());
            v.extend_from_slice(&size.to_le_bytes());
            v.extend_from_slice(&name_len.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
        };
        out.extend_from_slice(&LOCAL.to_le_bytes());
        common(&mut out);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&CENTRAL.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        common(&mut central);
        // No comment, disk 0, no attributes.
        central.extend_from_slice(&[0; 10]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
        count += 1;
    }
    let (Ok(cd_offset), Ok(cd_size)) = (u32::try_from(out.len()), u32::try_from(central.len())) else {
        return Vec::new();
    };
    out.extend_from_slice(&central);
    out.extend_from_slice(&EOCD.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let z = write_stored(&[("a/MAIN.BMP", b"hello"), ("dir/", b""), ("b.txt", b"world!")]);
        let a = Archive::parse(&z, 10).unwrap();
        let names: Vec<_> = a.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a/MAIN.BMP", "dir/", "b.txt"]);
        assert!(a.entries()[1].is_dir());
        assert_eq!(a.read(&a.entries()[0], 5).unwrap(), b"hello");
        assert_eq!(a.read(&a.entries()[2], 5), Err(ArchiveError::TooLarge));
        assert_eq!(Archive::parse(&z, 2).unwrap_err(), ArchiveError::TooManyEntries(3));
    }

    #[test]
    fn crc_matches_the_standard() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn deflated_entries_and_their_limit() {
        // "hello hello hello" deflated (raw), as a zip writer stores it.
        let text = b"hello hello hello hello hello";
        let packed = miniz_oxide::deflate::compress_to_vec(text, 6);
        let mut z = write_stored(&[("x.txt", &packed)]);
        // Turn the stored entry into a deflated one: method 8, sizes and CRC of the text.
        let cd = u32_at(&z, z.len() - 6).unwrap() as usize;
        for at in [0usize, cd] {
            let base = if at == 0 { 8 } else { at + 10 };
            z[base..base + 2].copy_from_slice(&8u16.to_le_bytes());
            z[base + 6..base + 10].copy_from_slice(&crc32(text).to_le_bytes());
            z[base + 14..base + 18].copy_from_slice(&(text.len() as u32).to_le_bytes());
        }
        let a = Archive::parse(&z, 10).unwrap();
        assert_eq!(a.read(&a.entries()[0], 100).unwrap(), text);
        assert_eq!(a.read(&a.entries()[0], 10), Err(ArchiveError::TooLarge));
    }

    #[test]
    fn damage_is_an_error_not_a_panic() {
        let z = write_stored(&[("a", b"hello")]);
        assert_eq!(Archive::parse(b"", 10).unwrap_err(), ArchiveError::NotZip);
        for cut in 0..z.len() {
            let mut bad = z.clone();
            bad[cut] ^= 0xFF;
            for bytes in [&z[..cut], &bad[..]] {
                if let Ok(a) = Archive::parse(bytes, 10) {
                    a.entries().iter().for_each(|e| drop(a.read(e, 100)));
                }
            }
        }
    }
}
// ci measurement
