//! Classic Winamp 2 skins (`.wsz`, a zip of bitmaps and text files).
//!
//! A skin is a set of sprite sheets (MAIN.BMP, CBUTTONS.BMP, TEXT.BMP...)
//! plus colours (PLEDIT.TXT, VISCOLOR.TXT) and window shapes (REGION.TXT).
//! Sprites are named the way Webamp names them (`MAIN_PLAY_BUTTON`...);
//! their rectangles are the Winamp 2 skin format, in `sprites.json`
//! (taken from Webamp, MIT licence). Anything a skin leaves out comes from
//! the built-in skin, as Winamp did with its base skin.
//!
//! Skins come from the internet, so loading one is bounded: the archive, every file read
//! from it, the sum of those files and every bitmap's size have limits ([`Limits`]), only
//! the files a skin uses are unpacked, and nothing in a skin can make loading panic.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::OnceLock;

use image::RgbaImage;
use serde::Deserialize;

use crate::archive::{Archive, ArchiveError};
use crate::region;

/// How much a skin may use. The defaults are far above any real skin (the format's sheets
/// are a few hundred pixels across and skins a few hundred kilobytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The `.wsz` file itself.
    pub archive_bytes: u64,
    /// Entries in the archive's directory.
    pub entries: usize,
    /// One unpacked file.
    pub file_bytes: u64,
    /// All unpacked files together.
    pub total_bytes: u64,
    /// A bitmap's width and height, in pixels.
    pub image_side: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            archive_bytes: 16 << 20,
            entries: 1024,
            file_bytes: 4 << 20,
            total_bytes: 32 << 20,
            image_side: 2048,
        }
    }
}

/// Why a skin could not be loaded. A damaged sheet or text file inside a readable archive
/// is not an error: it is skipped, its part comes from the base skin and it is listed in
/// [`Skin::problems`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The `.wsz` file is larger than [`Limits::archive_bytes`].
    #[error("the skin file is {size} bytes, over the limit of {limit}")]
    ArchiveTooLarge {
        /// The file's size.
        size: u64,
        /// The limit.
        limit: u64,
    },
    /// The archive lists more files than [`Limits::entries`].
    #[error("the skin lists {count} files, over the limit of {limit}")]
    TooManyEntries {
        /// Entries in the archive.
        count: usize,
        /// The limit.
        limit: usize,
    },
    /// A file in the skin unpacks to more than [`Limits::file_bytes`].
    #[error("{name} in the skin unpacks to over {limit} bytes")]
    FileTooLarge {
        /// The file's name in the archive.
        name: String,
        /// The limit.
        limit: u64,
    },
    /// The files read from the skin unpack to more than [`Limits::total_bytes`].
    #[error("the skin unpacks to over {limit} bytes")]
    TotalTooLarge {
        /// The limit.
        limit: u64,
    },
    /// Not a zip archive, or one whose directory is damaged or unsupported.
    #[error("not a readable skin archive: {0}")]
    Archive(#[from] ArchiveError),
}

/// A sprite's place on its sheet.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

#[derive(Deserialize)]
struct SpriteDef {
    name: String,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
struct Table {
    sprites: HashMap<String, Vec<SpriteDef>>,
    font: HashMap<String, [u32; 2]>,
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        #[expect(clippy::expect_used, reason = "the table is compiled in; a unit test parses it")]
        serde_json::from_str(include_str!("sprites.json")).expect("sprites.json parses")
    })
}

/// TEXT.BMP's characters: each character and its cell (row, column) of 5x6 pixels.
pub(crate) fn font_table() -> Vec<(char, u32, u32)> {
    let mut v: Vec<(char, u32, u32)> =
        table().font.iter().filter_map(|(ch, [row, col])| Some((ch.chars().next()?, *row, *col))).collect();
    v.sort_unstable();
    v
}

/// Sprite name to (sheet, rectangle).
pub fn sprite_table() -> &'static HashMap<String, (&'static str, Rect)> {
    static T: OnceLock<HashMap<String, (&'static str, Rect)>> = OnceLock::new();
    T.get_or_init(|| {
        let t = table();
        let mut out = HashMap::new();
        for (sheet, list) in &t.sprites {
            let Some(sheet) = SHEETS.iter().map(|(s, _)| *s).find(|s| s == sheet) else { continue };
            for s in list {
                out.insert(
                    s.name.clone(),
                    (sheet, Rect { x: s.x, y: s.y, width: s.width, height: s.height }),
                );
            }
        }
        // TEXT.BMP characters: 5x6 cells.
        for (c, row, col) in font_table() {
            let rect = Rect { x: col * 5, y: row * 6, width: 5, height: 6 };
            // Letters are stored lower case; look them up in either case.
            for c in [c, c.to_ascii_uppercase()] {
                out.entry(format!("CHARACTER_{}", c as u32)).or_insert(("TEXT", rect));
            }
        }
        out
    })
}

/// The sheets a skin can have, and their file names.
pub const SHEETS: &[(&str, &str)] = &[
    ("MAIN", "main"),
    ("CBUTTONS", "cbuttons"),
    ("TITLEBAR", "titlebar"),
    ("TEXT", "text"),
    ("NUMBERS", "numbers"),
    ("NUMS_EX", "nums_ex"),
    ("PLAYPAUS", "playpaus"),
    ("MONOSTER", "monoster"),
    ("POSBAR", "posbar"),
    ("VOLUME", "volume"),
    ("BALANCE", "balance"),
    ("SHUFREP", "shufrep"),
    ("EQMAIN", "eqmain"),
    ("EQ_EX", "eq_ex"),
    ("PLEDIT", "pledit"),
    ("GEN", "gen"),
];

/// The text files a skin can have.
const TEXTS: &[&str] = &["pledit.txt", "viscolor.txt", "region.txt"];

/// The playlist's colours and font, from PLEDIT.TXT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistStyle {
    /// Entry text.
    pub normal: [u8; 3],
    /// The playing entry's text.
    pub current: [u8; 3],
    /// Background.
    pub normal_bg: [u8; 3],
    /// Selected entries' background.
    pub selected_bg: [u8; 3],
    /// The font the skin asks for.
    pub font: String,
}

impl Default for PlaylistStyle {
    fn default() -> Self {
        PlaylistStyle {
            normal: [0, 255, 0],
            current: [255, 255, 255],
            normal_bg: [0, 0, 0],
            selected_bg: [0, 0, 198],
            font: "Arial".into(),
        }
    }
}

/// A loaded skin.
#[derive(Debug)]
pub struct Skin {
    /// The skin's name, for menus (empty until the caller sets it, usually from the file name).
    pub name: String,
    sheets: HashMap<&'static str, RgbaImage>,
    /// The playlist's colours.
    pub playlist: PlaylistStyle,
    /// 24 colours: background, dots, 16 analyzer bar shades (top to
    /// bottom), 5 oscilloscope shades, peak dots.
    pub viscolors: Vec<[u8; 3]>,
    /// Window shapes.
    pub regions: region::Regions,
    /// Parts of the skin that could not be read and came from the base skin instead.
    pub problems: Vec<String>,
}

fn parse_color(v: &str) -> Option<[u8; 3]> {
    let h = v.trim().trim_start_matches('#');
    let n = u32::from_str_radix(h.get(..6)?, 16).ok()?;
    let [_, r, g, b] = n.to_be_bytes();
    Some([r, g, b])
}

/// PLEDIT.TXT: `key=#rrggbb` lines.
pub fn parse_pledit(text: &str) -> PlaylistStyle {
    let mut s = PlaylistStyle::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "normal" => s.normal = parse_color(v).unwrap_or(s.normal),
            "current" => s.current = parse_color(v).unwrap_or(s.current),
            "normalbg" => s.normal_bg = parse_color(v).unwrap_or(s.normal_bg),
            "selectedbg" => s.selected_bg = parse_color(v).unwrap_or(s.selected_bg),
            // A font name, not a path: kept short and printable.
            "font" => s.font = v.trim().chars().filter(|c| !c.is_control()).take(64).collect(),
            _ => {}
        }
    }
    s
}

/// VISCOLOR.TXT: one "r,g,b" per line, comments after.
pub fn parse_viscolor(text: &str) -> Vec<[u8; 3]> {
    text.lines()
        .filter_map(|l| {
            let mut nums = l
                .split(|c: char| !c.is_ascii_digit())
                .filter(|p| !p.is_empty())
                .take(3)
                .filter_map(|p| p.parse::<u32>().ok())
                .map(|n| u8::try_from(n).unwrap_or(u8::MAX));
            Some([nums.next()?, nums.next()?, nums.next()?])
        })
        .take(24)
        .collect()
}

/// The files of a skin this crate uses, by lower-case base name, read within `limits`. A file
/// that can't be unpacked is left out and noted in `problems`.
fn unpack(
    bytes: &[u8],
    limits: &Limits,
    problems: &mut Vec<String>,
) -> Result<HashMap<String, Vec<u8>>, Error> {
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if size > limits.archive_bytes {
        return Err(Error::ArchiveTooLarge { size, limit: limits.archive_bytes });
    }
    let zip = Archive::parse(bytes, limits.entries).map_err(|e| match e {
        ArchiveError::TooManyEntries(count) => Error::TooManyEntries { count, limit: limits.entries },
        e => Error::Archive(e),
    })?;
    let wanted = |name: &str| {
        TEXTS.contains(&name)
            || name.rsplit_once('.').is_some_and(|(stem, ext)| {
                (ext == "bmp" || ext == "png") && SHEETS.iter().any(|(_, file)| *file == stem)
            })
    };
    let file_limit = usize::try_from(limits.file_bytes).unwrap_or(usize::MAX);
    // Skins nest files in folders and use any case; match on the base name.
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    let mut total: u64 = 0;
    for entry in zip.entries() {
        if entry.is_dir() {
            continue;
        }
        let name = entry.name.rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
        // The first copy wins, so a skin can't swap a file in by repeating it.
        if !wanted(&name) || files.contains_key(&name) {
            continue;
        }
        // The size in the directory can lie; inflating stops at the limit.
        let data = match zip.read(entry, file_limit) {
            Ok(data) => data,
            Err(ArchiveError::TooLarge) => {
                return Err(Error::FileTooLarge { name, limit: limits.file_bytes });
            }
            Err(e) => {
                problems.push(format!("{name}: {e}"));
                continue;
            }
        };
        total += u64::try_from(data.len()).unwrap_or(u64::MAX);
        if total > limits.total_bytes {
            return Err(Error::TotalTooLarge { limit: limits.total_bytes });
        }
        files.insert(name, data);
    }
    Ok(files)
}

/// A BMP or PNG sheet, within `limits`.
fn decode(data: &[u8], limits: &Limits) -> Result<RgbaImage, String> {
    let mut reader =
        image::ImageReader::new(Cursor::new(data)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut l = image::Limits::default();
    l.max_image_width = Some(limits.image_side);
    l.max_image_height = Some(limits.image_side);
    l.max_alloc = Some(u64::from(limits.image_side) * u64::from(limits.image_side) * 8);
    reader.limits(l);
    reader.decode().map(|img| img.to_rgba8()).map_err(|e| e.to_string())
}

impl Skin {
    /// The built-in skin, drawn from code.
    pub fn default_skin() -> Skin {
        let (sheets, pledit, viscolor) = crate::default_skin::build();
        Skin {
            name: String::new(),
            sheets: sheets.into_iter().collect(),
            playlist: parse_pledit(pledit),
            viscolors: parse_viscolor(&viscolor),
            regions: region::Regions::new(),
            problems: Vec::new(),
        }
    }

    /// A `.wsz` (or `.zip`) skin, within the default [`Limits`]; what it lacks comes from
    /// `base`.
    ///
    /// # Errors
    ///
    /// When the file is not a readable zip archive or goes over a limit.
    pub fn from_wsz(bytes: &[u8], base: &Skin) -> Result<Skin, Error> {
        Skin::from_wsz_with_limits(bytes, base, &Limits::default())
    }

    /// [`Skin::from_wsz`] with the caller's limits.
    ///
    /// # Errors
    ///
    /// When the file is not a readable zip archive or goes over a limit.
    pub fn from_wsz_with_limits(bytes: &[u8], base: &Skin, limits: &Limits) -> Result<Skin, Error> {
        let mut problems = Vec::new();
        let files = unpack(bytes, limits, &mut problems)?;
        let mut sheets = HashMap::new();
        for (sheet, file) in SHEETS {
            let found = ["bmp", "png"].iter().find_map(|ext| files.get(&format!("{file}.{ext}")));
            if let Some(data) = found {
                match decode(data, limits) {
                    Ok(img) => {
                        sheets.insert(*sheet, img);
                    }
                    Err(e) => problems.push(format!("{file}: {e}")),
                }
            }
        }
        // Winamp's own fallbacks inside a skin.
        if !sheets.contains_key("BALANCE") {
            if let Some(v) = sheets.get("VOLUME").cloned() {
                sheets.insert("BALANCE", v);
            }
        }
        let own_digits = sheets.contains_key("NUMBERS");
        for (sheet, img) in &base.sheets {
            // The optional second set of digits would hide the skin's own.
            if *sheet == "NUMS_EX" && own_digits {
                continue;
            }
            sheets.entry(sheet).or_insert_with(|| img.clone());
        }
        let text = |name: &str| files.get(name).map(|b| String::from_utf8_lossy(b).into_owned());
        let playlist = text("pledit.txt").map_or_else(|| base.playlist.clone(), |t| parse_pledit(&t));
        let mut viscolors = text("viscolor.txt").map(|t| parse_viscolor(&t)).unwrap_or_default();
        if viscolors.len() < 24 {
            let fallback =
                if base.viscolors.len() >= 24 { base.viscolors.clone() } else { default_viscolors() };
            viscolors.extend_from_slice(fallback.get(viscolors.len()..).unwrap_or_default());
        }
        let regions = text("region.txt").map(|t| region::parse(&t)).unwrap_or_default();
        Ok(Skin { name: String::new(), sheets, playlist, viscolors, regions, problems })
    }

    /// The generic windows' title letters (GEN.BMP rows 88 and 96): each
    /// letter's rectangle, found the way Winamp does, by the background
    /// colour columns between letters. `active` picks the focused row.
    pub fn gen_letter(&self, c: char, active: bool) -> Option<(&RgbaImage, Rect)> {
        let img = self.sheets.get("GEN")?;
        let y = if active { 88 } else { 96 };
        if img.height() < y + 7 {
            return None;
        }
        let index = (c.to_ascii_uppercase() as u32).checked_sub('A' as u32).filter(|i| *i < 26)?;
        let bg = img.get_pixel_checked(0, y)?;
        let mut x = 1;
        for i in 0..=index {
            let mut end = x;
            while end < img.width() && img.get_pixel(end, y) != bg {
                end += 1;
            }
            if i == index {
                return (end > x).then_some((img, Rect { x, y, width: end - x, height: 7 }));
            }
            x = end + 1;
        }
        None
    }

    /// Whether the skin has `sheet` (its own or from the base skin).
    pub fn has(&self, sheet: &str) -> bool {
        self.sheets.contains_key(sheet)
    }

    /// A sheet by name (`MAIN`, `CBUTTONS`...).
    pub fn sheet(&self, sheet: &str) -> Option<&RgbaImage> {
        self.sheets.get(sheet)
    }

    /// A sprite's sheet and rectangle, if this skin has it (some skins'
    /// sheets are smaller than the format allows).
    pub fn sprite(&self, name: &str) -> Option<(&RgbaImage, Rect)> {
        let (sheet, rect) = sprite_table().get(name)?;
        let img = self.sheets.get(sheet)?;
        (rect.x.saturating_add(rect.width) <= img.width()
            && rect.y.saturating_add(rect.height) <= img.height())
        .then_some((img, *rect))
    }
}

/// Winamp's classic analyzer colours.
pub fn default_viscolors() -> Vec<[u8; 3]> {
    let mut v = vec![[0, 0, 0], [24, 33, 41]];
    let bars: [[u8; 3]; 16] = [
        [239, 49, 16],
        [206, 41, 16],
        [214, 90, 0],
        [214, 102, 0],
        [214, 115, 0],
        [198, 123, 8],
        [222, 165, 24],
        [214, 181, 33],
        [189, 222, 41],
        [148, 222, 33],
        [41, 206, 16],
        [50, 190, 16],
        [57, 181, 16],
        [49, 156, 8],
        [41, 148, 0],
        [24, 132, 8],
    ];
    v.extend_from_slice(&bars);
    v.extend_from_slice(&[
        [255, 255, 255],
        [214, 214, 222],
        [181, 189, 189],
        [160, 170, 175],
        [148, 156, 165],
        [150, 150, 150],
    ]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_the_main_sprites() {
        let t = sprite_table();
        let (sheet, r) = t["MAIN_PLAY_BUTTON"];
        assert_eq!(sheet, "CBUTTONS");
        assert_eq!((r.width, r.height), (23, 18));
        assert_eq!(t["MAIN_WINDOW_BACKGROUND"].1.width, 275);
        assert_eq!(t["CHARACTER_65"].1.width, 5); // "A"
        assert!(t.len() > 300);
    }

    #[test]
    fn reads_pledit_and_viscolor() {
        let p = parse_pledit(
            "[Text]\nNormal=#00FF00\nCurrent=#FFFFFF\nNormalBG=#000000\nSelectedBG=#0000FF\nFont=Arial",
        );
        assert_eq!(p.selected_bg, [0, 0, 255]);
        assert_eq!(p.font, "Arial");
        let v = parse_viscolor("0,0,0, // color 0 = black\n24,33,41 // grid\n");
        assert_eq!(v, vec![[0, 0, 0], [24, 33, 41]]);
    }

    #[test]
    fn the_default_skin_is_complete() {
        let s = Skin::default_skin();
        for (sheet, _) in SHEETS {
            assert!(s.has(sheet), "missing {sheet}");
        }
        assert_eq!(s.viscolors.len(), 24);
        let (_, a) = s.gen_letter('A', true).expect("GEN letters");
        assert_eq!((a.x, a.y, a.height), (1, 88, 7));
        assert!(s.gen_letter('Z', false).is_some());
        for name in [
            "MAIN_WINDOW_BACKGROUND",
            "MAIN_PLAY_BUTTON",
            "MAIN_VOLUME_THUMB",
            "EQ_WINDOW_BACKGROUND",
            "PLAYLIST_TOP_TILE",
            "GEN_TOP_LEFT",
            "CHARACTER_65",
            "DIGIT_0",
        ] {
            assert!(s.sprite(name).is_some(), "missing sprite {name}");
        }
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        crate::archive::write_stored(files)
    }

    #[test]
    fn limits_are_kept() {
        let base = Skin::default_skin();
        let big = vec![0u8; 4096];
        let wsz = zip_of(&[("main.bmp", &big)]);
        let tight = |f: fn(&mut Limits)| {
            let mut l = Limits::default();
            f(&mut l);
            Skin::from_wsz_with_limits(&wsz, &base, &l).unwrap_err()
        };
        assert!(matches!(tight(|l| l.archive_bytes = 10), Error::ArchiveTooLarge { .. }));
        assert!(matches!(tight(|l| l.file_bytes = 100), Error::FileTooLarge { .. }));
        assert!(matches!(tight(|l| l.total_bytes = 100), Error::TotalTooLarge { .. }));
        assert!(matches!(tight(|l| l.entries = 0), Error::TooManyEntries { .. }));
        // Files the skin does not use are not unpacked at all.
        let other = zip_of(&[("huge.dat", &big)]);
        let l = Limits { file_bytes: 100, ..Limits::default() };
        assert!(Skin::from_wsz_with_limits(&other, &base, &l).is_ok());
    }

    #[test]
    fn a_huge_bitmap_is_skipped_not_decoded() {
        let mut png = std::io::Cursor::new(Vec::new());
        RgbaImage::new(3000, 1).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let skin =
            Skin::from_wsz(&zip_of(&[("Skin/MAIN.PNG", png.get_ref())]), &Skin::default_skin()).unwrap();
        assert_eq!(skin.problems.len(), 1, "{:?}", skin.problems);
        assert_eq!(skin.sheet("MAIN").map(RgbaImage::width), Some(275));
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(matches!(Skin::from_wsz(b"not a zip", &Skin::default_skin()), Err(Error::Archive(_))));
    }

    #[test]
    fn a_skin_shows_its_own_digits() {
        let skin = |file: &str| {
            let mut bmp = std::io::Cursor::new(Vec::new());
            RgbaImage::new(99, 13).write_to(&mut bmp, image::ImageFormat::Png).unwrap();
            Skin::from_wsz(&zip_of(&[(file, bmp.get_ref())]), &Skin::default_skin()).unwrap()
        };
        // The default skin's second set must not hide them.
        assert!(!skin("numbers.png").has("NUMS_EX"));
        assert!(skin("other.png").has("NUMS_EX"));
    }
}
