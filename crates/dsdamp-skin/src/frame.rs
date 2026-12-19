//! A window's pixels at 1× size (0xAARRGGBB), and drawing from skins.

use crate::skin::Skin;

/// A window's pixels.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
    /// Frame pixels per layout pixel: 1, or more when the window is bigger
    /// than 100% and is drawn at that size rather than stretched to it.
    pub scale: u32,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("scale", &self.scale)
            .finish_non_exhaustive()
    }
}

#[inline]
pub fn argb(c: [u8; 3]) -> u32 {
    0xFF00_0000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Frame {
        Frame { width, height, pixels: vec![0xFF00_0000; (width * height) as usize], scale: 1 }
    }

    /// `width`×`height` layout pixels, at the frame's scale.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.resize_scaled(width, height, self.scale.max(1));
    }

    /// Draws from now on `scale` frame pixels to a layout pixel (cleared).
    pub fn set_scale(&mut self, scale: u32) {
        let (w, h) = self.layout_size();
        self.resize_scaled(w.max(1), h.max(1), scale.max(1));
    }

    /// A blank frame `width`×`height` layout pixels, at `like`'s scale.
    pub fn new_like(like: &Frame, width: u32, height: u32) -> Frame {
        let k = like.scale.max(1);
        let mut f = Frame::new(width * k, height * k);
        f.scale = k;
        f
    }

    /// The pixel at layout pixel (x, y) (its top-left frame pixel).
    pub fn get(&self, x: i32, y: i32) -> u32 {
        let k = self.scale.max(1) as i32;
        let (x, y) = (x * k, y * k);
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return 0;
        }
        self.pixels[(y as u32 * self.width + x as u32) as usize]
    }

    /// `src`'s layout rectangle (sx, sy, w, h) copied to (dx, dy); both
    /// frames at the same scale.
    #[expect(clippy::too_many_arguments, reason = "a source rectangle and a destination point")]
    pub fn copy_from(&mut self, src: &Frame, sx: i32, sy: i32, w: i32, h: i32, dx: i32, dy: i32) {
        let k = self.scale.max(1) as i32;
        debug_assert_eq!(self.scale, src.scale);
        for y in 0..h * k {
            let (ty, fy) = (dy * k + y, sy * k + y);
            if ty < 0 || fy < 0 || ty as u32 >= self.height || fy as u32 >= src.height {
                continue;
            }
            for x in 0..w * k {
                let (tx, fx) = (dx * k + x, sx * k + x);
                if tx < 0 || fx < 0 || tx as u32 >= self.width || fx as u32 >= src.width {
                    continue;
                }
                self.pixels[(ty as u32 * self.width + tx as u32) as usize] =
                    src.pixels[(fy as u32 * src.width + fx as u32) as usize];
            }
        }
    }

    /// `width`×`height` layout pixels, `scale` screen pixels each.
    pub fn resize_scaled(&mut self, width: u32, height: u32, scale: u32) {
        let (w, h) = (width * scale, height * scale);
        if (w, h, scale) != (self.width, self.height, self.scale) {
            *self = Frame::new(w, h);
            self.scale = scale;
        }
    }

    /// The size in layout pixels.
    pub fn layout_size(&self) -> (u32, u32) {
        (self.width / self.scale.max(1), self.height / self.scale.max(1))
    }

    /// Layout pixel (x, y): `scale`×`scale` frame pixels.
    #[inline]
    pub fn put(&mut self, x: i32, y: i32, c: u32) {
        if self.scale > 1 {
            return self.fill(x, y, 1, 1, c);
        }
        if x >= 0 && y >= 0 && (x as u32) < self.width && (y as u32) < self.height {
            self.pixels[(y as u32 * self.width + x as u32) as usize] = c;
        }
    }

    /// A rectangle in layout pixels.
    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let k = self.scale.max(1) as i32;
        let (x, y, w, h) = (x * k, y * k, w * k, h * k);
        for yy in y.max(0)..(y + h).min(self.height as i32) {
            for xx in x.max(0)..(x + w).min(self.width as i32) {
                self.pixels[(yy as u32 * self.width + xx as u32) as usize] = c;
            }
        }
    }

    /// Part of a sprite: `(sx, sy)` inside it, `w`×`h`, drawn at `(dx, dy)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "drawing call: a position, a size and a style, as in g-amp"
    )]
    pub fn sprite_part(
        &mut self,
        skin: &Skin,
        name: &str,
        sx: u32,
        sy: u32,
        w: u32,
        h: u32,
        dx: i32,
        dy: i32,
    ) -> bool {
        let Some((img, r)) = skin.sprite(name) else { return false };
        let w = w.min(r.width.saturating_sub(sx));
        let h = h.min(r.height.saturating_sub(sy));
        if self.scale > 1 {
            // Each skin pixel a square of frame pixels: skins are pixel art.
            for y in 0..h {
                for x in 0..w {
                    let p = img.get_pixel(r.x + sx + x, r.y + sy + y).0;
                    self.fill(dx + x as i32, dy + y as i32, 1, 1, argb([p[0], p[1], p[2]]));
                }
            }
            return true;
        }
        for y in 0..h {
            let ty = dy + y as i32;
            if ty < 0 || ty as u32 >= self.height {
                continue;
            }
            for x in 0..w {
                let tx = dx + x as i32;
                if tx < 0 || tx as u32 >= self.width {
                    continue;
                }
                let p = img.get_pixel(r.x + sx + x, r.y + sy + y).0;
                self.pixels[(ty as u32 * self.width + tx as u32) as usize] = argb([p[0], p[1], p[2]]);
            }
        }
        true
    }

    pub fn sprite(&mut self, skin: &Skin, name: &str, dx: i32, dy: i32) -> bool {
        self.sprite_part(skin, name, 0, 0, u32::MAX, u32::MAX, dx, dy)
    }

    /// A sprite repeated across `w`×`h`.
    pub fn tile(&mut self, skin: &Skin, name: &str, dx: i32, dy: i32, w: i32, h: i32) {
        let Some((_, r)) = skin.sprite(name) else { return };
        let mut y = 0;
        while y < h {
            let mut x = 0;
            while x < w {
                self.sprite_part(skin, name, 0, 0, (w - x) as u32, (h - y) as u32, dx + x, dy + y);
                x += r.width as i32;
            }
            y += r.height as i32;
        }
    }

    /// Text in the skin's TEXT.BMP font (5×6 cells), clipped to `max_w`.
    /// `scroll` shifts it left by that many pixels, wrapping around.
    pub fn text(&mut self, skin: &Skin, text: &str, dx: i32, dy: i32, max_w: i32, scroll: i32) {
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            return;
        }
        let total = chars.len() as i32 * 5;
        let start = if total > 0 { scroll.rem_euclid(total) } else { 0 };
        let mut x = 0;
        while x < max_w {
            let p = (start + x) % total.max(1);
            let ci = (p / 5) as usize;
            let cx = p % 5;
            let ch = chars[ci];
            let w = (5 - cx).min(max_w - x);
            // A letter the skin lacks shows without its accent (É as E).
            let drawn = [ch, plain(ch)].iter().any(|c| {
                self.sprite_part(
                    skin,
                    &format!("CHARACTER_{}", *c as u32),
                    cx as u32,
                    0,
                    w as u32,
                    6,
                    dx + x,
                    dy,
                )
            });
            if !drawn {
                self.sprite_part(skin, "CHARACTER_32", cx as u32, 0, w as u32, 6, dx + x, dy);
            }
            x += w;
            if total <= max_w && x >= total {
                break;
            }
        }
    }

    /// For tests and screenshots.
    pub fn to_image(&self) -> image::RgbaImage {
        image::RgbaImage::from_fn(self.width, self.height, |x, y| {
            let p = self.pixels[(y * self.width + x) as usize];
            image::Rgba([(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8])
        })
    }
}

/// `c` without its accent, for the skin's A-to-Z font.
pub(crate) fn plain(c: char) -> char {
    const FROM: &str =
        "ÀÁÂÃÄÅàáâãäåÇçÈÉÊËèéêëÌÍÎÏìíîïÑñÒÓÔÕÖòóôõöÙÚÛÜùúûüÝýÿßĄąĆćĘęŁłŃńŚśŹźŻżĞğİıŞşĂăĐđƠơƯưĨĩŨũ";
    const TO: &str =
        "AAAAAAaaaaaaCcEEEEeeeeIIIIiiiiNnOOOOOoooooUUUUuuuuYyysAaCcEeLlNnSsZzZzGgIiSsAaDdOoUuIiUu";
    // Vietnamese: Ạ..ỹ come in upper/lower pairs, A×12, E×8, I×2, O×12, U×7, Y×4.
    if ('\u{1EA0}'..='\u{1EF9}').contains(&c) {
        let i = (c as u32 - 0x1EA0) / 2;
        let base = [(12, 'A'), (20, 'E'), (22, 'I'), (34, 'O'), (41, 'U'), (45, 'Y')]
            .iter()
            .find(|(end, _)| i < *end)
            .map_or('A', |b| b.1);
        return if c as u32 % 2 == 0 { base } else { base.to_ascii_lowercase() };
    }
    FROM.chars().position(|f| f == c).and_then(|i| TO.chars().nth(i)).unwrap_or(c)
}

/// For each of `dst` pixels along one axis, the first of the `src` pixels
/// it covers and how much of each (out of 256, adding up to 256).
fn area_taps(dst: u32, src: u32) -> Vec<(usize, Vec<u32>)> {
    let k = src as f64 / dst as f64;
    (0..dst)
        .map(|j| {
            let (a, b) = (j as f64 * k, (j + 1) as f64 * k);
            let first = (a.floor() as usize).min(src as usize - 1);
            let last = (b.ceil() as usize).max(first + 1).min(src as usize);
            let mut w: Vec<u32> = (first..last)
                .map(|i| (((b.min(i as f64 + 1.0) - a.max(i as f64)).max(0.0) / k) * 256.0).round() as u32)
                .collect();
            // Rounding may leave it a step off 256: the biggest share takes it.
            let sum: u32 = w.iter().sum();
            if let Some(m) = (0..w.len()).max_by_key(|&i| w[i]) {
                w[m] = (w[m] + 256).saturating_sub(sum);
            }
            (first, w)
        })
        .collect()
}

/// Resizes pictures of one size to another by area: every new pixel the
/// average of the old ones it covers. Premultiplied pictures stay right
/// through it, and whole-number shrinks are exact. Made once per pair of
/// sizes, used for every frame.
#[derive(Debug)]
pub struct Resampler {
    pub from: (u32, u32),
    pub to: (u32, u32),
    cols: Vec<(usize, Vec<u32>)>,
    rows: Vec<(usize, Vec<u32>)>,
    mid: Vec<u32>,
}

/// `p` times `w` (0-256), two channels at a time (each sum stays under
/// 65536 with the half added for rounding).
#[inline]
fn spread(p: u32, w: u32) -> (u32, u32) {
    ((p & 0x00FF_00FF) * w, ((p >> 8) & 0x00FF_00FF) * w)
}

#[inline]
fn gather(rb: u32, ag: u32) -> u32 {
    ((rb >> 8) & 0x00FF_00FF) | (ag & 0xFF00_FF00)
}

impl Resampler {
    pub fn new(from: (u32, u32), to: (u32, u32)) -> Resampler {
        let (sw, sh) = (from.0.max(1), from.1.max(1));
        let (dw, dh) = (to.0.max(1), to.1.max(1));
        Resampler {
            from: (sw, sh),
            to: (dw, dh),
            cols: area_taps(dw, sw),
            rows: area_taps(dh, sh),
            mid: vec![0; (dw * sh) as usize],
        }
    }

    /// `src` (`from`, 0xAARRGGBB) into `dst` (`to`).
    pub fn run(&mut self, src: &[u32], dst: &mut [u32]) {
        let (sw, sh) = (self.from.0 as usize, self.from.1 as usize);
        let dw = self.to.0 as usize;
        for y in 0..sh {
            let line = &src[y * sw..(y + 1) * sw];
            let out = &mut self.mid[y * dw..(y + 1) * dw];
            for (o, (first, w)) in out.iter_mut().zip(&self.cols) {
                let (mut rb, mut ag) = (0, 0);
                for (i, wt) in w.iter().enumerate() {
                    let (a, b) = spread(line[first + i], *wt);
                    rb += a;
                    ag += b;
                }
                *o = gather(rb + 0x0080_0080, ag + 0x0080_0080);
            }
        }
        for (y, (first, w)) in self.rows.iter().enumerate() {
            let out = &mut dst[y * dw..(y + 1) * dw];
            for (x, o) in out.iter_mut().enumerate() {
                let (mut rb, mut ag) = (0, 0);
                for (i, wt) in w.iter().enumerate() {
                    let (a, b) = spread(self.mid[(first + i) * dw + x], *wt);
                    rb += a;
                    ag += b;
                }
                *o = gather(rb + 0x0080_0080, ag + 0x0080_0080);
            }
        }
    }
}

/// `px` (`sw`×`sh`) resized to `dw`×`dh` (see `Resampler`).
pub fn resample(px: &[u32], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u32> {
    if (sw, sh) == (dw, dh) {
        return px.to_vec();
    }
    let mut out = vec![0; (dw * dh) as usize];
    Resampler::new((sw, sh), (dw, dh)).run(px, &mut out);
    out
}

#[cfg(test)]
mod resample_tests {
    use super::resample;

    #[test]
    fn shrinks_by_area() {
        // 2× to 1×: each pixel the mean of four.
        let px = [0xFF00_0000, 0xFFFF_FFFF, 0xFF00_0000, 0xFFFF_FFFF];
        assert_eq!(resample(&px, 2, 2, 1, 1), vec![0xFF80_8080]);
        // 4× to 3× keeps a 1× pixel's edges where they fall on whole pixels.
        let four: Vec<u32> = (0..8).map(|x| if x < 4 { 0xFF00_0000 } else { 0xFFFF_FFFF }).collect();
        assert_eq!(
            resample(&four, 8, 1, 6, 1),
            vec![0xFF00_0000, 0xFF00_0000, 0xFF00_0000, 0xFFFF_FFFF, 0xFFFF_FFFF, 0xFFFF_FFFF]
        );
    }
}

#[cfg(test)]
mod resample_time {
    /// `cargo test --release -p dsdamp-skin resample_time -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn resample_time() {
        let px: Vec<u32> = (0..1064 * 328).map(|i| i as u32 * 2654435761).collect();
        let t = std::time::Instant::now();
        for _ in 0..20 {
            super::resample(&px, 1064, 328, 798, 246);
        }
        println!("2x to 1.5x: {:?} a frame", t.elapsed() / 20);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn vietnamese_letters_lose_their_marks_for_skin_fonts() {
        let s: String = "Tiếng Việt Đường ƯỚC ỹ Ạ ẠẶ Ẹ Ỉ Ọ Ụ Ỵ".chars().map(super::plain).collect();
        assert_eq!(s, "Tieng Viet Duong UOC y A AA E I O U Y");
    }
}
