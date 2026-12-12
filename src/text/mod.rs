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

use crate::gfx::{Bitmap, Rect};
use anyhow::{Result, bail};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct Glyph {
    pub w: i32,
    /// One bit mask per row; bit `x` set = pixel at column `x`.
    pub rows: Vec<u32>,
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

/// The engine's built-in font.
pub const BUILTIN_FONT: &str = include_str!("../../engine/fonts/gaukler7.font");
/// The dev tools' font: monospaced, 4×6 px glyphs, 5 px per character.
pub const DEV_FONT: &str = include_str!("../../engine/fonts/gaukler4.font");

impl Font {
    pub fn builtin() -> Font {
        Font::parse(BUILTIN_FONT).expect("built-in font must parse")
    }

    pub fn dev() -> Font {
        Font::parse(DEV_FONT).expect("dev font must parse")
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
        if c == ' ' { self.space_w } else { self.glyph(c).w }
    }

    /// Width of a single line of text in pixels (no trailing spacing).
    pub fn width(&self, s: &str) -> i32 {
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

    /// Like [`Font::wrap`], but with lines of about equal width: the narrowest width that needs no
    /// more lines than wrapping to `max_w` does.
    pub fn wrap_balanced(&self, text: &str, max_w: i32) -> Vec<String> {
        let lines = self.wrap(text, max_w);
        if lines.len() < 2 {
            return lines;
        }
        // greedy wrapping uses the fewest lines for a width, so the count only grows as the width
        // shrinks: search the narrowest width that keeps it
        let widest = lines.iter().map(|l| self.width(l)).max().unwrap_or(0);
        let (mut lo, mut hi) = (1, widest);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.wrap(text, mid).len() <= lines.len() {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        self.wrap(text, hi)
    }

    /// Draws one line with its line box's top-left at (x, y).
    pub fn draw(&self, c: &mut Bitmap, x: i32, y: i32, s: &str, color: u32) {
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
    fn wraps_balanced() {
        let f = Font::parse(TINY).unwrap();
        // greedy: "aa aa aa" (21 px) + "aa"; balanced: two lines of "aa aa"
        assert_eq!(f.wrap("aa aa aa aa", 24), vec!["aa aa aa", "aa"]);
        assert_eq!(f.wrap_balanced("aa aa aa aa", 24), vec!["aa aa", "aa aa"]);
        // one line stays as it is, forced breaks stay
        assert_eq!(f.wrap_balanced("aa aa", 100), vec!["aa aa"]);
        assert_eq!(f.wrap_balanced("aa aa\naa", 100), vec!["aa aa", "aa"]);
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
}
