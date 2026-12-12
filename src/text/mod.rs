//! Pixel fonts in the textual `.font` format, text measuring, word wrapping and drawing.
//!
//! Format:
//! ```text
//! # comment
//! name: Gaukler 7
//! cell-height: 10
//! baseline: 8
//! x-height: 5
//! line-height: 10
//! letter-spacing: 1
//! space-width: 3
//!
//! glyph A          (a single character, or U+00C4)
//! .##.
//! #..#
//! ...              exactly cell-height rows of '#' and '.', all of equal width
//! ```

use crate::gfx::{Bitmap, Rect, blend};
use ab_glyph::{Font as AbFont, FontArc, GlyphId, PxScale, ScaleFont, point};
use anyhow::{Result, anyhow, bail};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Glyph {
    pub w: i32,
    /// One bit mask per row; bit `x` set = pixel at column `x`.
    pub rows: Vec<u32>,
}

#[derive(Clone)]
struct CachedGlyph {
    left: i32,
    top: i32,
    w: i32,
    h: i32,
    alpha: Vec<u8>,
}

#[derive(Default)]
struct VectorCache {
    glyphs: HashMap<(GlyphId, i32), CachedGlyph>,
    outlines: HashMap<(GlyphId, i32, i32), CachedGlyph>,
}

#[derive(Clone)]
struct VectorFont {
    face: FontArc,
    /// Total height (ascent - descent) in logical pixels.
    px_height: f32,
    /// Baseline offset from top of line box, in logical pixels.
    baseline: f32,
    /// If set, each character advances by this many logical pixels (for monospaced dev font).
    mono_advance: Option<f32>,
    cache: Arc<Mutex<VectorCache>>,
}

impl std::fmt::Debug for VectorFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VectorFont")
            .field("px_height", &self.px_height)
            .field("baseline", &self.baseline)
            .field("mono_advance", &self.mono_advance)
            .finish()
    }
}

impl VectorFont {
    fn from_bytes(bytes: Vec<u8>, px_height: f32, baseline: f32, mono_advance: Option<f32>) -> Result<Self> {
        let face =
            FontArc::try_from_vec(bytes).map_err(|e| anyhow!("invalid TrueType/OpenType font: {e}"))?;
        Ok(VectorFont {
            face,
            px_height,
            baseline,
            mono_advance,
            cache: Arc::new(Mutex::new(VectorCache::default())),
        })
    }

    fn glyph_id(&self, c: char) -> GlyphId {
        let id = self.face.glyph_id(c);
        if id.0 != 0 {
            return id;
        }
        if let Some(fb) = fallback_char(c) {
            let fid = self.face.glyph_id(fb);
            if fid.0 != 0 {
                return fid;
            }
        }
        id
    }

    fn width(&self, s: &str) -> i32 {
        if let Some(adv) = self.mono_advance {
            let n = s.chars().count() as i32;
            if n == 0 {
                return 0;
            }
            return (n as f32 * adv).round() as i32 - 1;
        }
        let scaled = self.face.as_scaled(PxScale::from(self.px_height));
        let mut w = 0.0f32;
        let mut prev: Option<GlyphId> = None;
        for c in s.chars() {
            let id = self.glyph_id(c);
            if let Some(p) = prev {
                w += scaled.kern(p, id);
            }
            w += scaled.h_advance(id);
            prev = Some(id);
        }
        w.ceil() as i32
    }

    fn char_width(&self, c: char) -> i32 {
        if let Some(adv) = self.mono_advance {
            return (adv.round() as i32 - 1).max(1);
        }
        let scaled = self.face.as_scaled(PxScale::from(self.px_height));
        scaled.h_advance(self.glyph_id(c)).ceil() as i32
    }

    fn rasterize_glyph(&self, id: GlyphId, scale: i32) -> CachedGlyph {
        let phys_h = self.px_height * scale as f32;
        let g = id.with_scale_and_position(PxScale::from(phys_h), point(0.0, 0.0));
        let Some(outlined) = self.face.outline_glyph(g) else {
            return CachedGlyph { left: 0, top: 0, w: 0, h: 0, alpha: Vec::new() };
        };
        let bb = outlined.px_bounds();
        let w = (bb.max.x - bb.min.x).ceil().max(0.0) as i32;
        let h = (bb.max.y - bb.min.y).ceil().max(0.0) as i32;
        let mut alpha = vec![0u8; (w * h) as usize];
        outlined.draw(|gx, gy, cov| {
            let (gx, gy) = (gx as i32, gy as i32);
            if gx >= 0 && gy >= 0 && gx < w && gy < h {
                let a = (cov.clamp(0.0, 1.0) * 255.0).round() as u8;
                let idx = (gy * w + gx) as usize;
                if a > alpha[idx] {
                    alpha[idx] = a;
                }
            }
        });
        CachedGlyph { left: bb.min.x.floor() as i32, top: bb.min.y.floor() as i32, w, h, alpha }
    }

    fn dilate_outline(g: &CachedGlyph, r: i32) -> CachedGlyph {
        if g.w == 0 || g.h == 0 {
            return CachedGlyph { left: 0, top: 0, w: 0, h: 0, alpha: Vec::new() };
        }
        let ow = g.w + 2 * r;
        let oh = g.h + 2 * r;
        let mut out = vec![0u8; (ow * oh) as usize];
        let r2 = r * r + 1;
        let mut offsets = Vec::new();
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r2 {
                    offsets.push((dx, dy));
                }
            }
        }
        for y in 0..g.h {
            for x in 0..g.w {
                let a = g.alpha[(y * g.w + x) as usize];
                if a == 0 {
                    continue;
                }
                let cx = x + r;
                let cy = y + r;
                for &(dx, dy) in &offsets {
                    let idx = ((cy + dy) * ow + (cx + dx)) as usize;
                    if a > out[idx] {
                        out[idx] = a;
                    }
                }
            }
        }
        CachedGlyph { left: g.left - r, top: g.top - r, w: ow, h: oh, alpha: out }
    }

    fn blit_mask(c: &mut Bitmap, mask: &CachedGlyph, ox: i32, oy: i32, color: u32) {
        if mask.w == 0 || mask.h == 0 {
            return;
        }
        let s = c.scale;
        let clip = c.clip();
        let cx0 = clip.x * s;
        let cy0 = clip.y * s;
        let cx1 = clip.right() * s;
        let cy1 = clip.bottom() * s;
        let gx0 = ox + mask.left;
        let gy0 = oy + mask.top;
        let x0 = gx0.max(cx0);
        let y0 = gy0.max(cy0);
        let x1 = (gx0 + mask.w).min(cx1);
        let y1 = (gy0 + mask.h).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let bw = c.buf_w() as usize;
        let base_a = color >> 24;
        if base_a == 0 {
            return;
        }
        let rgb = color & 0x00ff_ffff;
        for py in y0..y1 {
            let my = (py - gy0) as usize;
            let drow = py as usize * bw;
            let mrow = my * mask.w as usize;
            for px in x0..x1 {
                let ma = mask.alpha[mrow + (px - gx0) as usize] as u32;
                if ma == 0 {
                    continue;
                }
                let a = (ma * base_a) / 255;
                let di = drow + px as usize;
                c.px[di] = blend(c.px[di], (a << 24) | rgb, 255);
            }
        }
    }

    fn draw_styled(&self, c: &mut Bitmap, x: i32, y: i32, s: &str, color: u32, style: Style) {
        let scale = c.scale;
        let phys_h = self.px_height * scale as f32;
        let scaled = self.face.as_scaled(PxScale::from(phys_h));
        let base_y = (y as f32 * scale as f32 + self.baseline * scale as f32).round() as i32;
        let mut pen_x = x as f32 * scale as f32;
        let mut prev: Option<GlyphId> = None;

        // Lay out glyph positions once so outline/shadow and fill align identically.
        let mut placed: Vec<(GlyphId, i32)> = Vec::with_capacity(s.len());
        for ch in s.chars() {
            let id = self.glyph_id(ch);
            if let Some(mono_adv) = self.mono_advance {
                let cell_w = mono_adv * scale as f32;
                let adv = scaled.h_advance(id);
                let gx = (pen_x + (cell_w - adv) * 0.5).round() as i32;
                if ch != ' ' {
                    placed.push((id, gx));
                }
                pen_x += cell_w;
            } else {
                if let Some(p) = prev {
                    pen_x += scaled.kern(p, id);
                }
                let gx = pen_x.round() as i32;
                if ch != ' ' {
                    placed.push((id, gx));
                }
                pen_x += scaled.h_advance(id);
                prev = Some(id);
            }
        }

        let mut cache = self.cache.lock().unwrap();
        // Ensure all glyph masks are cached.
        for &(id, _) in &placed {
            cache.glyphs.entry((id, scale)).or_insert_with(|| self.rasterize_glyph(id, scale));
        }

        match style {
            Style::Plain => {}
            Style::Shadow(sh) => {
                let d = (scale as f32 * 0.5).round().max(1.0) as i32;
                for &(id, gx) in &placed {
                    let mask = &cache.glyphs[&(id, scale)];
                    Self::blit_mask(c, mask, gx + d, base_y + d, sh);
                }
            }
            Style::Outline(o) => {
                let r = (scale as f32 * 0.65).round().max(1.0) as i32;
                for &(id, gx) in &placed {
                    if !cache.outlines.contains_key(&(id, scale, r)) {
                        let dilated = Self::dilate_outline(&cache.glyphs[&(id, scale)], r);
                        cache.outlines.insert((id, scale, r), dilated);
                    }
                    let mask = &cache.outlines[&(id, scale, r)];
                    Self::blit_mask(c, mask, gx, base_y, o);
                }
            }
        }
        for &(id, gx) in &placed {
            let mask = &cache.glyphs[&(id, scale)];
            Self::blit_mask(c, mask, gx, base_y, color);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Font {
    pub name: String,
    pub cell_h: i32,
    pub baseline: i32,
    pub x_height: i32,
    pub line_h: i32,
    pub spacing: i32,
    pub space_w: i32,
    pub glyphs: HashMap<char, Glyph>,
    replacement: Glyph,
    vector: Option<VectorFont>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Style {
    #[default]
    Plain,
    /// 1-px outline in all 8 directions.
    Outline(u32),
    /// 1-px drop shadow to the lower right.
    Shadow(u32),
}

/// The engine's built-in pixel font (fallback and `.font` format reference).
pub const BUILTIN_FONT: &str = include_str!("../../engine/fonts/gaukler7.font");
/// The dev tools' pixel font: monospaced, 4×6 px glyphs, 5 px per character.
pub const DEV_FONT: &str = include_str!("../../engine/fonts/gaukler4.font");
/// The engine's built-in smooth TrueType font.
pub const BUILTIN_TTF: &[u8] = include_bytes!("../../engine/fonts/DejaVuSans.ttf");
/// Bold variant of the built-in TrueType font, used for spoken dialogue over the stage.
pub const BUILTIN_BOLD_TTF: &[u8] = include_bytes!("../../engine/fonts/DejaVuSans-Bold.ttf");
/// The dev tools' smooth monospaced TrueType font.
pub const DEV_TTF: &[u8] = include_bytes!("../../engine/fonts/DejaVuSansMono.ttf");

impl Font {
    pub fn builtin() -> Font {
        let mut f = Font::parse(BUILTIN_FONT).expect("built-in font must parse");
        f.vector = Some(
            VectorFont::from_bytes(BUILTIN_TTF.to_vec(), 10.5, 8.2, None)
                .expect("built-in TTF font must parse"),
        );
        f
    }

    pub fn builtin_bold() -> Font {
        let mut f = Font::parse(BUILTIN_FONT).expect("built-in font must parse");
        f.vector = Some(
            VectorFont::from_bytes(BUILTIN_BOLD_TTF.to_vec(), 10.5, 8.2, None)
                .expect("built-in bold TTF font must parse"),
        );
        f
    }

    pub fn dev() -> Font {
        let mut f = Font::parse(DEV_FONT).expect("dev font must parse");
        f.vector = Some(
            VectorFont::from_bytes(DEV_TTF.to_vec(), 7.8, 6.0, Some(5.0)).expect("dev TTF font must parse"),
        );
        f
    }

    /// Loads a TrueType/OpenType font scaled to match the engine's logical line metrics.
    pub fn from_ttf(bytes: Vec<u8>) -> Result<Font> {
        let vf = VectorFont::from_bytes(bytes, 10.5, 8.2, None)?;
        Ok(Font {
            name: String::new(),
            cell_h: 10,
            baseline: 8,
            x_height: 5,
            line_h: 10,
            spacing: 0,
            space_w: vf.char_width(' '),
            glyphs: HashMap::new(),
            replacement: Glyph { w: 0, rows: vec![] },
            vector: Some(vf),
        })
    }

    pub fn parse(src: &str) -> Result<Font> {
        let mut f = Font {
            name: String::new(),
            cell_h: 10,
            baseline: 8,
            x_height: 5,
            line_h: 10,
            spacing: 1,
            space_w: 3,
            glyphs: HashMap::new(),
            replacement: Glyph { w: 0, rows: vec![] },
            vector: None,
        };
        let mut current: Option<(char, usize, Vec<String>)> = None;
        let finish = |f: &mut Font, cur: Option<(char, usize, Vec<String>)>| -> Result<()> {
            if let Some((ch, line, rows)) = cur {
                if rows.len() as i32 != f.cell_h {
                    bail!("line {line}: glyph {ch:?} has {} rows, expected {}", rows.len(), f.cell_h);
                }
                let w = rows[0].chars().count();
                let mut masks = Vec::new();
                for (i, r) in rows.iter().enumerate() {
                    if r.chars().count() != w {
                        bail!("line {}: glyph {ch:?} row {i} has a different width", line + 1 + i);
                    }
                    let mut m = 0u32;
                    for (x, c) in r.chars().enumerate() {
                        match c {
                            '#' => m |= 1 << x,
                            '.' => {}
                            _ => bail!("line {}: glyph {ch:?}: unexpected {c:?}", line + 1 + i),
                        }
                    }
                    masks.push(m);
                }
                if w > 32 {
                    bail!("line {line}: glyph {ch:?} wider than 32");
                }
                f.glyphs.insert(ch, Glyph { w: w as i32, rows: masks });
            }
            Ok(())
        };
        for (n, raw) in src.lines().enumerate() {
            let lineno = n + 1;
            let line = raw.trim_end();
            if let Some(rest) = line.strip_prefix("glyph ") {
                finish(&mut f, current.take())?;
                let id = rest.trim_start_matches(' ');
                let ch =
                    parse_char_id(id).ok_or_else(|| anyhow::anyhow!("line {lineno}: bad glyph id {id:?}"))?;
                current = Some((ch, lineno, Vec::new()));
                continue;
            }
            if let Some((_, _, rows)) = current.as_mut() {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                if t.chars().all(|c| c == '#' || c == '.') {
                    rows.push(t.to_string());
                    continue;
                }
                if t.starts_with('#') && t.chars().nth(1) == Some(' ') {
                    continue; // comment inside glyph block
                }
                bail!("line {lineno}: unexpected text in glyph: {t:?}");
            }
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let Some((k, v)) = t.split_once(':') else {
                bail!("line {lineno}: expected 'key: value'");
            };
            let v = v.split('#').next().unwrap().trim();
            let num = || -> Result<i32> {
                v.parse::<i32>().map_err(|_| anyhow::anyhow!("line {lineno}: {k} needs a number"))
            };
            match k.trim() {
                "name" => f.name = v.to_string(),
                "cell-height" => f.cell_h = num()?,
                "baseline" => f.baseline = num()?,
                "x-height" => f.x_height = num()?,
                "line-height" => f.line_h = num()?,
                "letter-spacing" => f.spacing = num()?,
                "space-width" => f.space_w = num()?,
                other => bail!("line {lineno}: unknown key {other:?}"),
            }
        }
        finish(&mut f, current.take())?;
        f.replacement = f.glyphs.get(&'\u{FFFD}').cloned().unwrap_or_else(|| {
            // hollow box
            let w = 5;
            let mut rows = vec![0u32; f.cell_h as usize];
            let top = (f.baseline - 7).max(0) as usize;
            for (i, r) in rows.iter_mut().enumerate() {
                if i == top || i == f.baseline as usize - 1 {
                    *r = 0b11111;
                } else if i > top && i < f.baseline as usize - 1 {
                    *r = 0b10001;
                }
            }
            Glyph { w, rows }
        });
        Ok(f)
    }

    pub fn glyph(&self, c: char) -> &Glyph {
        self.glyphs
            .get(&c)
            .or_else(|| fallback_char(c).and_then(|f| self.glyphs.get(&f)))
            .unwrap_or(&self.replacement)
    }

    pub fn char_width(&self, c: char) -> i32 {
        if let Some(vf) = &self.vector {
            return vf.char_width(c);
        }
        if c == ' ' { self.space_w } else { self.glyph(c).w }
    }

    /// Width of a single line of text in pixels (no trailing spacing).
    pub fn width(&self, s: &str) -> i32 {
        if let Some(vf) = &self.vector {
            return vf.width(s);
        }
        let mut w = 0;
        let mut n = 0;
        for c in s.chars() {
            w += self.char_width(c);
            n += 1;
        }
        if n > 0 { w + self.spacing * (n - 1) } else { 0 }
    }

    /// Word-wraps text to `max_w` pixels. `\n` forces a break; overlong words are split.
    pub fn wrap(&self, text: &str, max_w: i32) -> Vec<String> {
        let mut out = Vec::new();
        for para in text.split('\n') {
            let mut line = String::new();
            for word in para.split(' ').filter(|w| !w.is_empty()) {
                let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
                if self.width(&candidate) <= max_w {
                    line = candidate;
                    continue;
                }
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                if self.width(word) <= max_w {
                    line = word.to_string();
                } else {
                    // hard-break the word
                    let mut part = String::new();
                    for ch in word.chars() {
                        let mut t = part.clone();
                        t.push(ch);
                        if self.width(&t) > max_w && !part.is_empty() {
                            out.push(std::mem::take(&mut part));
                            part.push(ch);
                        } else {
                            part = t;
                        }
                    }
                    line = part;
                }
            }
            out.push(line);
        }
        out
    }

    /// Draws one line with its line box's top-left at (x, y).
    pub fn draw(&self, c: &mut Bitmap, x: i32, y: i32, s: &str, color: u32) {
        if let Some(vf) = &self.vector {
            vf.draw_styled(c, x, y, s, color, Style::Plain);
            return;
        }
        let mut cx = x;
        for ch in s.chars() {
            if ch != ' ' {
                let g = self.glyph(ch);
                for (row, mask) in g.rows.iter().enumerate() {
                    if *mask == 0 {
                        continue;
                    }
                    for col in 0..g.w {
                        if mask & (1 << col) != 0 {
                            c.plot(cx + col, y + row as i32, color);
                        }
                    }
                }
            }
            cx += self.char_width(ch) + self.spacing;
        }
    }

    pub fn draw_styled(&self, c: &mut Bitmap, x: i32, y: i32, s: &str, color: u32, style: Style) {
        if let Some(vf) = &self.vector {
            vf.draw_styled(c, x, y, s, color, style);
            return;
        }
        match style {
            Style::Plain => {}
            Style::Shadow(sh) => self.draw(c, x + 1, y + 1, s, sh),
            Style::Outline(o) => {
                for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                    self.draw(c, x + dx, y + dy, s, o);
                }
            }
        }
        self.draw(c, x, y, s, color);
    }

    /// Draws already-wrapped lines aligned inside the horizontal span [x, x+w).
    pub fn draw_lines(
        &self,
        c: &mut Bitmap,
        x: i32,
        y: i32,
        w: i32,
        lines: &[String],
        color: u32,
        align: Align,
        style: Style,
    ) {
        for (i, l) in lines.iter().enumerate() {
            let lw = self.width(l);
            let lx = match align {
                Align::Left => x,
                Align::Center => x + (w - lw) / 2,
                Align::Right => x + w - lw,
            };
            self.draw_styled(c, lx, y + i as i32 * self.line_h, l, color, style);
        }
    }

    /// Wraps and draws text in a rectangle (clipped to it). Returns the text height.
    pub fn draw_in(
        &self,
        c: &mut Bitmap,
        r: Rect,
        text: &str,
        color: u32,
        align: Align,
        style: Style,
    ) -> i32 {
        let lines = self.wrap(text, r.w);
        let old = c.set_clip(r.intersect(&c.clip()));
        self.draw_lines(c, r.x, r.y, r.w, &lines, color, align, style);
        c.set_clip(old);
        lines.len() as i32 * self.line_h
    }
}

fn parse_char_id(id: &str) -> Option<char> {
    if let Some(hex) = id.strip_prefix("U+").or_else(|| id.strip_prefix("u+")) {
        return u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
    }
    let mut it = id.chars();
    let c = it.next()?;
    if it.next().is_none() { Some(c) } else { None }
}

/// Reasonable substitutes for characters a font lacks.
fn fallback_char(c: char) -> Option<char> {
    Some(match c {
        '“' | '”' | '„' | '«' | '»' => '"',
        '‘' | '’' | '‚' => '\'',
        '–' | '—' => '-',
        'ä' | 'á' | 'à' | 'â' => 'a',
        'ö' | 'ó' | 'ô' => 'o',
        'ü' | 'ú' | 'û' => 'u',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ï' => 'i',
        'Ä' => 'A',
        'Ö' => 'O',
        'Ü' => 'U',
        'ñ' => 'n',
        'ç' => 'c',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY: &str = "name: tiny\ncell-height: 3\nbaseline: 3\nline-height: 4\nletter-spacing: 1\nspace-width: 2\n\nglyph a\n##\n##\n##\n\nglyph U+0062\n###\n#.#\n###\n";

    #[test]
    fn parse_and_measure() {
        let f = Font::parse(TINY).unwrap();
        assert_eq!(f.char_width('a'), 2);
        assert_eq!(f.char_width('b'), 3);
        assert_eq!(f.width("ab"), 2 + 1 + 3);
        assert_eq!(f.width("a b"), 2 + 1 + 2 + 1 + 3);
    }

    #[test]
    fn wraps_words() {
        let f = Font::parse(TINY).unwrap();
        // "aa" = 5 px, "aa aa" = 13
        assert_eq!(f.wrap("aa aa aa", 14), vec!["aa aa", "aa"]);
        assert_eq!(f.wrap("aa\naa", 100), vec!["aa", "aa"]);
        assert_eq!(f.wrap("aaaa", 5), vec!["aa", "aa"]);
        assert_eq!(f.wrap("", 10), vec![""]);
    }

    #[test]
    fn rejects_bad_rows() {
        assert!(Font::parse("cell-height: 2\nglyph a\n#\n##\n").is_err());
        assert!(Font::parse("cell-height: 2\nglyph a\n#\n").is_err());
    }

    #[test]
    fn builtin_font_parses() {
        let f = Font::builtin();
        assert!(f.glyphs.len() > 10);
    }

    #[test]
    fn dev_font_is_monospaced_and_complete() {
        let f = Font::dev();
        for c in ' '..='~' {
            assert!(c == ' ' || f.glyphs.contains_key(&c), "{c:?} missing");
            assert_eq!(f.char_width(c), 4, "{c:?}");
        }
        assert_eq!(f.width("w/actors"), 8 * 5 - 1);
    }

    #[test]
    fn vector_font_renders_smooth_antialiased_pixels_at_high_scale() {
        let f = Font::builtin();
        let mut b = Bitmap::filled_scaled(60, 16, 3, 0xff00_0000);
        f.draw_styled(&mut b, 2, 2, "Talk", 0xffff_ffff, Style::Outline(0xff20_2020));
        // Anti-aliased rendering should produce intermediate gray values, not only binary pixels.
        let mid_tones =
            b.px.iter()
                .filter(|&&p| {
                    let r = (p >> 16) & 0xff;
                    r > 0x20 && r < 0xff
                })
                .count();
        assert!(mid_tones > 10, "expected anti-aliased edge pixels, got {mid_tones}");
    }
}
