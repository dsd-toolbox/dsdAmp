//! TrueType text for the playlist and the other text windows, with a glyph cache.
//!
//! The crate carries no font file. The program installs one: its own ([`install`]) or the
//! system's ([`install_system`], Liberation Sans or Arial, which share metrics, then DejaVu
//! Sans). Until a font is installed, text measures 0 and draws nothing, so rendering stays
//! the same on every machine (the golden screenshots depend on it). Letters the installed
//! font lacks (Japanese, Chinese, Korean...) come from a font the system already has, read
//! glyph by glyph (ab_glyph), so the 20+ MB font costs no more memory than its file.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use ab_glyph_rasterizer::{Rasterizer, point};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider as _};

use crate::frame::Frame;

/// A font file (or one font of a collection) kept in memory.
struct Face {
    data: Vec<u8>,
    index: u32,
}

/// A glyph larger than this many pixels is not drawn (no real text size comes near it).
const MAX_GLYPH_PIXELS: usize = 1 << 20;

impl Face {
    /// The font, if `data` holds one at `index`.
    fn new(data: Vec<u8>, index: u32) -> Option<Face> {
        let face = Face { data, index };
        let font = face.font()?;
        // A font without a character map can't draw text.
        font.charmap().map('A')?;
        Some(face)
    }

    fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(&self.data, self.index).ok()
    }

    fn has(&self, c: char) -> bool {
        self.font().and_then(|f| f.charmap().map(c)).is_some_and(|g| g.to_u32() != 0)
    }

    /// The advance of `c` at `px` (em size).
    fn advance(&self, c: char, px: f32) -> f32 {
        let Some(font) = self.font() else { return 0.0 };
        let Some(gid) = font.charmap().map(c) else { return 0.0 };
        font.glyph_metrics(Size::new(px), LocationRef::default()).advance_width(gid).unwrap_or(0.0)
    }

    /// `c` drawn at `px` (em size): its metrics and coverage, a row at a time.
    fn glyph(&self, c: char, px: f32) -> Glyph {
        let mut m = Metrics { advance_width: self.advance(c, px), ..Default::default() };
        let Some(font) = self.font() else { return (m, Vec::new()) };
        let Some(outline) = font.charmap().map(c).and_then(|gid| font.outline_glyphs().get(gid)) else {
            return (m, Vec::new());
        };
        let mut pen = Path::default();
        if outline.draw(DrawSettings::unhinted(Size::new(px), LocationRef::default()), &mut pen).is_err() {
            return (m, Vec::new());
        }
        let Some([x0, y0, x1, y1]) = pen.bounds() else { return (m, Vec::new()) };
        let (left, bottom, right, top) = (x0.floor(), y0.floor(), x1.ceil(), y1.ceil());
        let (w, h) = ((right - left) as usize, (top - bottom) as usize);
        if w == 0 || h == 0 || w.saturating_mul(h) > MAX_GLYPH_PIXELS {
            return (m, Vec::new());
        }
        (m.width, m.height, m.xmin, m.ymin) = (w, h, left as i32, bottom as i32);
        // Font units point up; bitmap rows go down.
        let at = |x: f32, y: f32| point(x - left, top - y);
        let mut r = Rasterizer::new(w, h);
        let mut from = (0.0, 0.0);
        for seg in &pen.segments {
            match *seg {
                Seg::Move(x, y) => from = (x, y),
                Seg::Line(x, y) => {
                    r.draw_line(at(from.0, from.1), at(x, y));
                    from = (x, y);
                }
                Seg::Quad(cx, cy, x, y) => {
                    r.draw_quad(at(from.0, from.1), at(cx, cy), at(x, y));
                    from = (x, y);
                }
                Seg::Cubic(c0x, c0y, c1x, c1y, x, y) => {
                    r.draw_cubic(at(from.0, from.1), at(c0x, c0y), at(c1x, c1y), at(x, y));
                    from = (x, y);
                }
            }
        }
        let mut bitmap = vec![0u8; w * h];
        r.for_each_pixel(|i, cov| {
            if let Some(p) = bitmap.get_mut(i) {
                *p = (cov.clamp(0.0, 1.0) * 255.0) as u8;
            }
        });
        (m, bitmap)
    }
}

/// One piece of a glyph's outline, in pixels, y up.
#[derive(Clone, Copy)]
enum Seg {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
}

/// A glyph's outline, closed contours as lines back to their start.
#[derive(Default)]
struct Path {
    segments: Vec<Seg>,
    start: (f32, f32),
    at: (f32, f32),
}

impl Path {
    /// The box around every point (control points too), `[left, bottom, right, top]`.
    fn bounds(&self) -> Option<[f32; 4]> {
        let mut b: Option<[f32; 4]> = None;
        let mut add = |x: f32, y: f32| {
            if !x.is_finite() || !y.is_finite() {
                return;
            }
            let v = b.get_or_insert([x, y, x, y]);
            *v = [v[0].min(x), v[1].min(y), v[2].max(x), v[3].max(y)];
        };
        for seg in &self.segments {
            match *seg {
                Seg::Move(x, y) | Seg::Line(x, y) => add(x, y),
                Seg::Quad(a, b, x, y) => {
                    add(a, b);
                    add(x, y);
                }
                Seg::Cubic(a, b, c, d, x, y) => {
                    add(a, b);
                    add(c, d);
                    add(x, y);
                }
            }
        }
        b
    }
}

impl OutlinePen for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.segments.push(Seg::Move(x, y));
        (self.start, self.at) = ((x, y), (x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.segments.push(Seg::Line(x, y));
        self.at = (x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.segments.push(Seg::Quad(cx0, cy0, x, y));
        self.at = (x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.segments.push(Seg::Cubic(cx0, cy0, cx1, cy1, x, y));
        self.at = (x, y);
    }

    fn close(&mut self) {
        if self.at != self.start {
            self.segments.push(Seg::Line(self.start.0, self.start.1));
            self.at = self.start;
        }
    }
}

static FONTS: OnceLock<[Face; 2]> = OnceLock::new();

/// Installs the regular and bold faces (TrueType or OpenType bytes). Only the first
/// successful call counts; returns whether this one did.
pub fn install(regular: &[u8], bold: &[u8]) -> bool {
    let (Some(r), Some(b)) = (Face::new(regular.to_vec(), 0), Face::new(bold.to_vec(), 0)) else {
        return false;
    };
    FONTS.set([r, b]).is_ok()
}

/// Installs the first of the system's sans-serif fonts it finds. Returns whether a font is
/// installed afterwards.
pub fn install_system() -> bool {
    const PAIRS: &[(&str, &str)] = &[
        (
            "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Bold.ttf",
        ),
        (
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        ),
        (
            "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation/LiberationSans-Bold.ttf",
        ),
        ("C:\\Windows\\Fonts\\arial.ttf", "C:\\Windows\\Fonts\\arialbd.ttf"),
        ("/System/Library/Fonts/Supplemental/Arial.ttf", "/System/Library/Fonts/Supplemental/Arial Bold.ttf"),
        ("/Library/Fonts/Arial.ttf", "/Library/Fonts/Arial Bold.ttf"),
        (
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf",
        ),
        (
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        ),
    ];
    if FONTS.get().is_some() {
        return true;
    }
    for (regular, bold) in PAIRS {
        if let (Ok(r), Ok(b)) = (std::fs::read(regular), std::fs::read(bold)) {
            if install(&r, &b) || FONTS.get().is_some() {
                return true;
            }
        }
    }
    false
}

fn fonts() -> Option<&'static [Face; 2]> {
    FONTS.get()
}

fn face(bold: bool) -> Option<&'static Face> {
    fonts().map(|f| &f[usize::from(bold)])
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The system's font for the letters Liberation Sans lacks, if it has one.
fn fallback() -> Option<&'static Face> {
    static F: OnceLock<Option<Face>> = OnceLock::new();
    F.get_or_init(|| {
        const PATHS: &[&str] = &[
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "C:\\Windows\\Fonts\\msyh.ttc",
            "C:\\Windows\\Fonts\\YuGothM.ttc",
            "C:\\Windows\\Fonts\\msgothic.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
        ];
        PATHS.iter().find_map(|p| Face::new(std::fs::read(p).ok()?, 0))
    })
    .as_ref()
}

/// Korean, where the font above has none (Windows keeps it in its own font).
fn hangul() -> Option<&'static Face> {
    static F: OnceLock<Option<Face>> = OnceLock::new();
    F.get_or_init(|| {
        const PATHS: &[&str] = &[
            "C:\\Windows\\Fonts\\malgun.ttf",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
            "/usr/share/fonts/truetype/nanum/NanumGothic.ttf",
        ];
        PATHS.iter().find_map(|p| Face::new(std::fs::read(p).ok()?, 0))
    })
    .as_ref()
}

/// Whether Liberation Sans lacks `c` and the system font has it.
fn borrowed(c: char) -> Option<&'static Face> {
    if c.is_ascii() || face(false).is_none_or(|f| f.has(c)) {
        return None;
    }
    let has = |f: &&Face| f.has(c);
    fallback().filter(has).or_else(|| {
        if ('\u{1100}'..='\u{11ff}').contains(&c)
            || ('\u{3130}'..='\u{318f}').contains(&c)
            || ('\u{ac00}'..='\u{d7a3}').contains(&c)
        {
            hangul().filter(has)
        } else {
            None
        }
    })
}

/// A glyph's advance, its box (left of the pen, bottom above the baseline, width, height).
#[derive(Clone, Copy, Debug, Default)]
struct Metrics {
    advance_width: f32,
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
}

type Glyph = (Metrics, Vec<u8>);

/// A glyph's key: the letter, its size in quarter pixels, and bold.
type Key = (char, u32, bool);

/// Letters asked for, and those not yet handed to the caller.
type Missing = (HashSet<Key>, Vec<(char, f32, bool)>);

fn cache() -> &'static Mutex<HashMap<Key, Glyph>> {
    static C: OnceLock<Mutex<HashMap<Key, Glyph>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Letters no font here has (no system font in a browser): asked for once,
/// for the page to draw with the browser's fonts and hand back (`provide`).
fn missing() -> &'static Mutex<Missing> {
    static M: OnceLock<Mutex<Missing>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// The letters asked for since the last call: (letter, px, bold).
pub fn take_missing() -> Vec<(char, f32, bool)> {
    std::mem::take(&mut lock(missing()).1)
}

/// A letter drawn elsewhere: its advance, its box (left of the pen, bottom
/// above the baseline, width, height) and coverage, a row at a time.
#[expect(clippy::too_many_arguments, reason = "one glyph's metrics, as the caller measured them")]
pub fn provide(
    c: char,
    px: f32,
    bold: bool,
    advance: f32,
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
    coverage: Vec<u8>,
) {
    let m = Metrics { advance_width: advance, xmin, ymin, width, height };
    lock(cache()).insert((c, (px * 4.0) as u32, bold), (m, coverage));
}

/// Whether the installed font lacks `c`.
fn foreign(c: char) -> bool {
    !c.is_ascii() && face(false).is_some_and(|f| !f.has(c))
}

fn glyph(c: char, px: f32, bold: bool) -> Glyph {
    let key = (c, (px * 4.0) as u32, bold);
    let Some(own) = face(bold) else { return Glyph::default() };
    let mut cache = lock(cache());
    if let Some(g) = cache.get(&key) {
        return g.clone();
    }
    let g = match borrowed(c) {
        Some(f) => f.glyph(c, px),
        None if foreign(c) && fallback().is_none() => {
            // Ask for it, and show the empty box meanwhile (not kept: the real one may come).
            let mut m = lock(missing());
            if m.0.insert(key) {
                m.1.push((c, px, bold));
            }
            return own.glyph(c, px);
        }
        None => own.glyph(c, px),
    };
    cache.insert(key, g.clone());
    g
}

/// Width of `text` at `px` pixels.
pub fn measure(text: &str, px: f32, bold: bool) -> i32 {
    text.chars()
        .map(|c| match foreign(c) {
            true => glyph(c, px, bold).0.advance_width,
            false => face(bold).map_or(0.0, |f| f.advance(c, px)),
        })
        .sum::<f32>()
        .round() as i32
}

#[inline]
fn blend(dst: u32, color: [u8; 3], a: u8) -> u32 {
    let a = a as u32;
    let mix = |d: u32, c: u8| (d * (255 - a) + c as u32 * a) / 255;
    let (r, g, b) = ((dst >> 16) & 0xFF, (dst >> 8) & 0xFF, dst & 0xFF);
    0xFF00_0000 | mix(r, color[0]) << 16 | mix(g, color[1]) << 8 | mix(b, color[2])
}

/// Draws `text` with its baseline at `y`, clipped to `[x, x + max_w)`.
/// Returns the width drawn.
/// All in layout pixels; on a frame of scale `k` the letters are drawn
/// `k`× as big from the outlines, not enlarged.
#[expect(clippy::too_many_arguments, reason = "drawing call: a position, a size and a style, as in g-amp")]
pub fn draw(
    frame: &mut Frame,
    x: i32,
    y: i32,
    text: &str,
    px: f32,
    color: [u8; 3],
    max_w: i32,
    bold: bool,
) -> i32 {
    let k = frame.scale.max(1) as i32;
    let (x, y, max_w, px) = (x * k, y * k, max_w * k, px * k as f32);
    let mut pen = x as f32;
    let limit = x + max_w;
    for c in text.chars() {
        let (m, bitmap) = glyph(c, px, bold);
        let gx = pen.round() as i32 + m.xmin;
        let gy = y - m.height as i32 - m.ymin;
        if gx + m.width as i32 > limit {
            break;
        }
        for row in 0..m.height {
            for col in 0..m.width {
                let a = bitmap[row * m.width + col];
                if a == 0 {
                    continue;
                }
                let (px_, py) = (gx + col as i32, gy + row as i32);
                if px_ < x
                    || px_ >= limit
                    || px_ < 0
                    || py < 0
                    || px_ as u32 >= frame.width
                    || py as u32 >= frame.height
                {
                    continue;
                }
                let i = (py as u32 * frame.width + px_ as u32) as usize;
                frame.pixels[i] = blend(frame.pixels[i], color, a);
            }
        }
        pen += m.advance_width;
    }
    ((pen - x as f32) / k as f32).round() as i32
}

/// `text` shortened with "…" to fit `max_w`.
pub fn ellipsize(text: &str, px: f32, max_w: i32, bold: bool) -> String {
    if measure(text, px, bold) <= max_w {
        return text.to_owned();
    }
    let mut s: String = text.to_owned();
    while !s.is_empty() && measure(&format!("{s}…"), px, bold) > max_w {
        s.pop();
    }
    format!("{s}…")
}

#[cfg(test)]
mod tests {
    /// Polish, Turkish and Dutch are written with Liberation Sans, when the system has it.
    /// The font is not installed: the golden screenshots in the same test run draw no text.
    #[test]
    fn liberation_sans_has_the_latin_languages_letters() {
        let Ok(bytes) = std::fs::read("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf")
            .or_else(|_| std::fs::read("/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf"))
        else {
            return;
        };
        let f = super::Face::new(bytes, 0).unwrap();
        for c in "ĄąĆćĘęŁłŃńÓóŚśŹźŻżÇçĞğİıÖöŞşÜüËëÏï".chars() {
            assert!(f.has(c), "{c}");
        }
        // A letter draws: some ink, inside its box, and an advance.
        let (m, cov) = f.glyph('g', 24.0);
        assert!(m.advance_width > 5.0 && m.width > 5 && m.height > 5 && m.ymin < 0, "{m:?}");
        assert_eq!(cov.len(), m.width * m.height);
        assert!(cov.iter().filter(|&&a| a > 128).count() > 20);
    }
}
