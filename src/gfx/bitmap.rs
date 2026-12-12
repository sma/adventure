use super::{Rect, blend};
use anyhow::{Context, Result};
use std::path::Path;

/// A 32-bit ARGB pixel buffer with an optional clip rectangle.
///
/// Logical dimensions are `w × h`. When `scale > 1`, the backing buffer holds
/// `(w * scale) × (h * scale)` physical pixels: logical drawing primitives expand
/// each logical pixel to a `scale × scale` block, while [`plot_hi`](Self::plot_hi)
/// addresses individual physical pixels (used for crisp high-resolution fonts).
#[derive(Clone, Debug)]
pub struct Bitmap {
    pub w: i32,
    pub h: i32,
    pub scale: i32,
    pub px: Vec<u32>,
    clip: Rect,
}

/// Options for [`Bitmap::draw`].
#[derive(Clone, Copy, Debug)]
pub struct BlitOpts {
    /// Source rectangle; `None` means the whole image.
    pub src: Option<Rect>,
    /// Destination size; `None` means the size of the source rectangle.
    pub size: Option<(i32, i32)>,
    pub flip_x: bool,
    /// 0..=255, multiplied with the source alpha.
    pub opacity: u32,
    /// If set, every opaque source pixel is drawn in this color (silhouettes, outlines).
    pub tint: Option<u32>,
}

impl Default for BlitOpts {
    fn default() -> Self {
        BlitOpts { src: None, size: None, flip_x: false, opacity: 255, tint: None }
    }
}

impl Bitmap {
    pub fn new(w: i32, h: i32) -> Self {
        Self::filled_scaled(w, h, 1, 0)
    }

    pub fn new_scaled(w: i32, h: i32, scale: i32) -> Self {
        Self::filled_scaled(w, h, scale, 0)
    }

    pub fn filled(w: i32, h: i32, color: u32) -> Self {
        Self::filled_scaled(w, h, 1, color)
    }

    pub fn filled_scaled(w: i32, h: i32, scale: i32, color: u32) -> Self {
        let w = w.max(0);
        let h = h.max(0);
        let scale = scale.max(1);
        Bitmap { w, h, scale, px: vec![color; (w * scale * h * scale) as usize], clip: Rect::new(0, 0, w, h) }
    }

    pub fn from_pixels(w: i32, h: i32, px: Vec<u32>) -> Self {
        assert_eq!(px.len(), (w * h) as usize);
        Bitmap { w, h, scale: 1, px, clip: Rect::new(0, 0, w, h) }
    }

    #[inline]
    pub fn buf_w(&self) -> i32 {
        self.w * self.scale
    }

    #[inline]
    pub fn buf_h(&self) -> i32 {
        self.h * self.scale
    }

    pub fn rect(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    pub fn clip(&self) -> Rect {
        self.clip
    }

    /// Sets the clip rectangle (intersected with the bitmap bounds) and returns the old one.
    pub fn set_clip(&mut self, r: Rect) -> Rect {
        let old = self.clip;
        self.clip = r.intersect(&self.rect());
        old
    }

    pub fn reset_clip(&mut self) {
        self.clip = self.rect();
    }

    #[inline]
    pub fn get(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            0
        } else {
            let s = self.scale;
            self.px[(y * s * self.w * s + x * s) as usize]
        }
    }

    /// Plots a pixel, blending by its alpha, respecting the clip.
    #[inline]
    pub fn plot(&mut self, x: i32, y: i32, c: u32) {
        if self.clip.contains(x, y) {
            let s = self.scale;
            if s == 1 {
                let i = (y * self.w + x) as usize;
                self.px[i] = blend(self.px[i], c, 255);
            } else {
                let bw = (self.w * s) as usize;
                let bx = (x * s) as usize;
                let by = (y * s) as usize;
                let opaque = (c >> 24) == 255;
                for dy in 0..s as usize {
                    let row = (by + dy) * bw + bx;
                    let slice = &mut self.px[row..row + s as usize];
                    if opaque {
                        slice.fill(c);
                    } else {
                        for p in slice {
                            *p = blend(*p, c, 255);
                        }
                    }
                }
            }
        }
    }

    /// Plots a single physical pixel at `(px, py)` (in `0..buf_w() × 0..buf_h()`),
    /// blending by its alpha and respecting the clip rectangle.
    #[inline]
    pub fn plot_hi(&mut self, px: i32, py: i32, c: u32) {
        let s = self.scale;
        if px >= self.clip.x * s
            && py >= self.clip.y * s
            && px < self.clip.right() * s
            && py < self.clip.bottom() * s
        {
            let i = (py * self.w * s + px) as usize;
            self.px[i] = blend(self.px[i], c, 255);
        }
    }

    /// Sets a pixel without blending (ignores clip).
    #[inline]
    pub fn set(&mut self, x: i32, y: i32, c: u32) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            let s = self.scale;
            if s == 1 {
                self.px[(y * self.w + x) as usize] = c;
            } else {
                let bw = (self.w * s) as usize;
                let bx = (x * s) as usize;
                let by = (y * s) as usize;
                for dy in 0..s as usize {
                    let row = (by + dy) * bw + bx;
                    self.px[row..row + s as usize].fill(c);
                }
            }
        }
    }

    pub fn clear(&mut self, c: u32) {
        self.px.fill(c);
    }

    pub fn fill_rect(&mut self, r: Rect, c: u32) {
        let r = r.intersect(&self.clip);
        if r.is_empty() {
            return;
        }
        let s = self.scale;
        let bw = (self.w * s) as usize;
        let x0 = (r.x * s) as usize;
        let x1 = (r.right() * s) as usize;
        let y0 = (r.y * s) as usize;
        let y1 = (r.bottom() * s) as usize;
        let opaque = (c >> 24) == 255;
        for y in y0..y1 {
            let row = y * bw;
            let slice = &mut self.px[row + x0..row + x1];
            if opaque {
                slice.fill(c);
            } else {
                for p in slice {
                    *p = blend(*p, c, 255);
                }
            }
        }
    }

    /// Fills a rounded rectangle with anti-aliased corners in physical pixel space.
    pub fn fill_rounded_rect(&mut self, r: Rect, radius: i32, c: u32) {
        let base_a = c >> 24;
        if r.is_empty() || base_a == 0 {
            return;
        }
        let s = self.scale;
        let bw = (self.w * s) as usize;
        let clip = self.clip;
        let rx0 = r.x * s;
        let ry0 = r.y * s;
        let rx1 = r.right() * s;
        let ry1 = r.bottom() * s;
        let x0 = rx0.max(clip.x * s);
        let y0 = ry0.max(clip.y * s);
        let x1 = rx1.min(clip.right() * s);
        let y1 = ry1.min(clip.bottom() * s);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let max_r = ((rx1 - rx0).min(ry1 - ry0) as f32) * 0.5;
        let rad = ((radius.max(0) * s) as f32).min(max_r);
        let rgb = c & 0x00ff_ffff;
        let left_c = rx0 as f32 + rad;
        let right_c = rx1 as f32 - rad;
        let top_c = ry0 as f32 + rad;
        let bot_c = ry1 as f32 - rad;
        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let dy = if fy < top_c {
                top_c - fy
            } else if fy > bot_c {
                fy - bot_c
            } else {
                0.0
            };
            let row = py as usize * bw;
            for px in x0..x1 {
                let fx = px as f32 + 0.5;
                let dx = if fx < left_c {
                    left_c - fx
                } else if fx > right_c {
                    fx - right_c
                } else {
                    0.0
                };
                let cov = if dx > 0.0 && dy > 0.0 {
                    (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if cov <= 0.0 {
                    continue;
                }
                let a = (cov * base_a as f32).round() as u32;
                if a == 0 {
                    continue;
                }
                let di = row + px as usize;
                self.px[di] = blend(self.px[di], (a << 24) | rgb, 255);
            }
        }
    }

    pub fn hline(&mut self, x0: i32, x1: i32, y: i32, c: u32) {
        let (a, b) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
        self.fill_rect(Rect::new(a, y, b - a + 1, 1), c);
    }

    pub fn vline(&mut self, x: i32, y0: i32, y1: i32, c: u32) {
        let (a, b) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
        self.fill_rect(Rect::new(x, a, 1, b - a + 1), c);
    }

    pub fn stroke_rect(&mut self, r: Rect, c: u32) {
        if r.is_empty() {
            return;
        }
        self.hline(r.x, r.right() - 1, r.y, c);
        self.hline(r.x, r.right() - 1, r.bottom() - 1, c);
        self.vline(r.x, r.y + 1, r.bottom() - 2, c);
        self.vline(r.right() - 1, r.y + 1, r.bottom() - 2, c);
    }

    /// Bresenham line.
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: u32) {
        self.line_pattern(x0, y0, x1, y1, c, u32::MAX);
    }

    /// Line with a 32-step on/off pattern (bit set = draw), for dashed overlays.
    pub fn line_pattern(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, c: u32, pattern: u32) {
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut step = 0u32;
        loop {
            if pattern & (1 << (step % 32)) != 0 {
                self.plot(x0, y0, c);
            }
            step += 1;
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }

    /// Fills a polygon (even-odd rule) given as integer points.
    pub fn fill_polygon(&mut self, pts: &[(i32, i32)], c: u32) {
        if pts.len() < 3 {
            return;
        }
        let ymin = pts.iter().map(|p| p.1).min().unwrap().max(self.clip.y);
        let ymax = pts.iter().map(|p| p.1).max().unwrap().min(self.clip.bottom() - 1);
        let mut xs: Vec<i32> = Vec::new();
        for y in ymin..=ymax {
            xs.clear();
            let fy = y as f32 + 0.5;
            for i in 0..pts.len() {
                let (ax, ay) = pts[i];
                let (bx, by) = pts[(i + 1) % pts.len()];
                let (ay, by) = (ay as f32, by as f32);
                if (ay <= fy && by > fy) || (by <= fy && ay > fy) {
                    let t = (fy - ay) / (by - ay);
                    xs.push((ax as f32 + t * (bx - ax) as f32).round() as i32);
                }
            }
            xs.sort_unstable();
            for pair in xs.chunks(2) {
                if let [a, b] = pair
                    && b > a
                {
                    self.fill_rect(Rect::new(*a, y, b - a, 1), c);
                }
            }
        }
    }

    pub fn stroke_polygon(&mut self, pts: &[(i32, i32)], c: u32, closed: bool) {
        for i in 0..pts.len() {
            if i + 1 == pts.len() && !closed {
                break;
            }
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            self.line(a.0, a.1, b.0, b.1, c);
        }
    }

    /// Draws `src` at (x, y) with alpha.
    pub fn blit(&mut self, src: &Bitmap, x: i32, y: i32) {
        self.draw(src, x, y, BlitOpts::default());
    }

    /// General blit: source rect, nearest-neighbour scaling, horizontal flip, opacity, tint.
    pub fn draw(&mut self, src: &Bitmap, x: i32, y: i32, o: BlitOpts) {
        let sr = o.src.unwrap_or(src.rect()).intersect(&src.rect());
        if sr.is_empty() || o.opacity == 0 {
            return;
        }
        let (dw, dh) = o.size.unwrap_or((sr.w, sr.h));
        if dw <= 0 || dh <= 0 {
            return;
        }
        let dst = Rect::new(x, y, dw, dh).intersect(&self.clip);
        if dst.is_empty() {
            return;
        }
        let unscaled = dw == sr.w && dh == sr.h;
        let ds = self.scale;
        let ss = src.scale;
        // Fast 1:1 physical copy/blend when source and destination share the same scale (e.g. menu backdrop).
        if unscaled && ss == ds && !o.flip_x && o.tint.is_none() {
            let dbw = (self.w * ds) as usize;
            let sbw = (src.w * ss) as usize;
            let py0 = (dst.y * ds) as usize;
            let py1 = (dst.bottom() * ds) as usize;
            let px0 = (dst.x * ds) as usize;
            let px1 = (dst.right() * ds) as usize;
            let sx_off = ((sr.x - x) * ss) as isize;
            let sy_off = ((sr.y - y) * ss) as isize;
            for py in py0..py1 {
                let srow = (py as isize + sy_off) as usize * sbw;
                let drow = py * dbw;
                for px in px0..px1 {
                    let c = src.px[srow + (px as isize + sx_off) as usize];
                    let a = c >> 24;
                    if a == 0 {
                        continue;
                    }
                    let di = drow + px;
                    if a == 255 && o.opacity == 255 {
                        self.px[di] = c;
                    } else {
                        self.px[di] = blend(self.px[di], c, o.opacity);
                    }
                }
            }
            return;
        }
        let dbw = (self.w * ds) as usize;
        let sbw = (src.w * ss) as usize;
        for dy in dst.y..dst.bottom() {
            let ly = dy - y;
            let sy = if unscaled { sr.y + ly } else { sr.y + (ly * sr.h) / dh };
            let srow = (sy * ss) as usize * sbw;
            if ds == 1 {
                let drow = dy as usize * dbw;
                for dx in dst.x..dst.right() {
                    let mut lx = dx - x;
                    if o.flip_x {
                        lx = dw - 1 - lx;
                    }
                    let sx = if unscaled { sr.x + lx } else { sr.x + (lx * sr.w) / dw };
                    let mut c = src.px[srow + (sx * ss) as usize];
                    let a = c >> 24;
                    if a == 0 {
                        continue;
                    }
                    if let Some(t) = o.tint {
                        c = (c & 0xff00_0000) | (t & 0x00ff_ffff);
                    }
                    let di = drow + dx as usize;
                    if a == 255 && o.opacity == 255 {
                        self.px[di] = c;
                    } else {
                        self.px[di] = blend(self.px[di], c, o.opacity);
                    }
                }
            } else {
                let dsu = ds as usize;
                let by = (dy * ds) as usize;
                for dx in dst.x..dst.right() {
                    let mut lx = dx - x;
                    if o.flip_x {
                        lx = dw - 1 - lx;
                    }
                    let sx = if unscaled { sr.x + lx } else { sr.x + (lx * sr.w) / dw };
                    let mut c = src.px[srow + (sx * ss) as usize];
                    let a = c >> 24;
                    if a == 0 {
                        continue;
                    }
                    if let Some(t) = o.tint {
                        c = (c & 0xff00_0000) | (t & 0x00ff_ffff);
                    }
                    let bx = (dx * ds) as usize;
                    if a == 255 && o.opacity == 255 {
                        for oy in 0..dsu {
                            let row = (by + oy) * dbw + bx;
                            self.px[row..row + dsu].fill(c);
                        }
                    } else {
                        for oy in 0..dsu {
                            let row = (by + oy) * dbw + bx;
                            for p in &mut self.px[row..row + dsu] {
                                *p = blend(*p, c, o.opacity);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Copies a sub-rectangle into a new bitmap.
    pub fn crop(&self, r: Rect) -> Bitmap {
        let r = r.intersect(&self.rect());
        let s = self.scale;
        let mut out = Bitmap::new_scaled(r.w, r.h, s);
        let sbw = (self.w * s) as usize;
        let dbw = (r.w * s) as usize;
        for py in 0..(r.h * s) as usize {
            let src_i = ((r.y * s) as usize + py) * sbw + (r.x * s) as usize;
            let dst_i = py * dbw;
            out.px[dst_i..dst_i + dbw].copy_from_slice(&self.px[src_i..src_i + dbw]);
        }
        out
    }

    /// Bounding box of all non-transparent pixels.
    pub fn opaque_bounds(&self) -> Option<Rect> {
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, -1, -1);
        let s = self.scale;
        let bw = self.buf_w();
        let bh = self.buf_h();
        for py in 0..bh {
            for px in 0..bw {
                if self.px[(py * bw + px) as usize] >> 24 != 0 {
                    let (x, y) = (px / s, py / s);
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
            }
        }
        (x1 >= 0).then(|| Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1))
    }

    /// Number of distinct RGB values among non-transparent pixels.
    pub fn count_colors(&self) -> usize {
        let mut v: Vec<u32> = self.px.iter().filter(|c| **c >> 24 != 0).map(|c| c & 0xff_ffff).collect();
        v.sort_unstable();
        v.dedup();
        v.len()
    }

    pub fn load_png(path: &Path) -> Result<Bitmap> {
        let bytes = crate::vfs::read(path).with_context(|| format!("loading {}", path.display()))?;
        let img = image::load_from_memory(&bytes)
            .with_context(|| format!("loading {}", path.display()))?
            .to_rgba8();
        Ok(Self::from_rgba(img.width() as i32, img.height() as i32, img.as_raw()))
    }

    pub fn from_rgba(w: i32, h: i32, raw: &[u8]) -> Bitmap {
        let px = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| ((p[3] as u32) << 24) | ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32)
            .collect();
        Bitmap::from_pixels(w, h, px)
    }

    pub fn to_rgba(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity(self.px.len() * 4);
        for &c in &self.px {
            raw.extend_from_slice(&[(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8]);
        }
        raw
    }

    pub fn save_png(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        image::save_buffer(
            path,
            &self.to_rgba(),
            self.buf_w() as u32,
            self.buf_h() as u32,
            image::ExtendedColorType::Rgba8,
        )
        .with_context(|| format!("writing {}", path.display()))
    }

    /// The bitmap as PNG file bytes.
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        use image::ImageEncoder;
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out).write_image(
            &self.to_rgba(),
            self.buf_w() as u32,
            self.buf_h() as u32,
            image::ExtendedColorType::Rgba8,
        )?;
        Ok(out)
    }

    /// Makes all pixels fully opaque (for screenshots of canvases).
    pub fn opaque(mut self) -> Self {
        for p in &mut self.px {
            *p |= 0xff00_0000;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::rgb;

    #[test]
    fn blit_respects_alpha_and_clip() {
        let mut dst = Bitmap::filled(4, 4, rgb(0, 0, 0));
        let mut src = Bitmap::new(2, 2);
        src.set(0, 0, rgb(255, 0, 0));
        dst.set_clip(Rect::new(0, 0, 3, 3));
        dst.blit(&src, 2, 2);
        assert_eq!(dst.get(2, 2), rgb(255, 0, 0));
        assert_eq!(dst.get(3, 3), rgb(0, 0, 0));
        dst.blit(&src, 0, 0);
        assert_eq!(dst.get(1, 1), rgb(0, 0, 0)); // transparent pixel
    }

    #[test]
    fn scaled_and_flipped_blit() {
        let mut src = Bitmap::new(2, 1);
        src.set(0, 0, rgb(255, 0, 0));
        src.set(1, 0, rgb(0, 255, 0));
        let mut dst = Bitmap::filled(4, 2, 0);
        dst.draw(&src, 0, 0, BlitOpts { size: Some((4, 2)), flip_x: true, ..Default::default() });
        assert_eq!(dst.get(0, 0), rgb(0, 255, 0));
        assert_eq!(dst.get(3, 1), rgb(255, 0, 0));
    }

    #[test]
    fn png_roundtrip() {
        let mut b = Bitmap::new(3, 2);
        b.set(1, 1, rgb(10, 20, 30));
        let p = std::env::temp_dir().join("gaukler_png_roundtrip.png");
        b.save_png(&p).unwrap();
        let c = Bitmap::load_png(&p).unwrap();
        assert_eq!(c.get(1, 1), rgb(10, 20, 30));
        assert_eq!(c.get(0, 0) >> 24, 0);
        assert_eq!(c.count_colors(), 1);
    }

    #[test]
    fn polygon_fill() {
        let mut b = Bitmap::filled(10, 10, 0);
        b.fill_polygon(&[(0, 0), (10, 0), (10, 10), (0, 10)], rgb(1, 2, 3));
        assert_eq!(b.get(5, 5), rgb(1, 2, 3));
        assert_eq!(b.get(9, 9), rgb(1, 2, 3));
    }

    #[test]
    fn scaled_bitmap_expands_logical_and_supports_hi_res_pixels() {
        let mut b = Bitmap::new_scaled(4, 3, 2);
        assert_eq!((b.w, b.h, b.buf_w(), b.buf_h()), (4, 3, 8, 6));
        b.fill_rect(Rect::new(1, 1, 1, 1), rgb(10, 20, 30));
        // Logical pixel (1, 1) occupies physical pixels (2..4, 2..4).
        assert_eq!(b.px[2 * 8 + 2], rgb(10, 20, 30));
        assert_eq!(b.px[3 * 8 + 3], rgb(10, 20, 30));
        // Single physical pixel write only affects that sub-pixel.
        b.plot_hi(2, 2, rgb(255, 0, 0));
        assert_eq!(b.px[2 * 8 + 2], rgb(255, 0, 0));
        assert_eq!(b.px[3 * 8 + 3], rgb(10, 20, 30));
    }
}
