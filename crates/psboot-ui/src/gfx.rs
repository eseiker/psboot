//! Drawing the menu into memory: filled and rounded boxes, icons, the mouse arrow, text in Inter.
use crate::icons::Sprite;
use crate::turn::Turn;
use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;

/// Whole pixels of a canvas or a screen: a box from (x, y), `w` by `h`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// A box on the picture, from (x, y), `w` by `h`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// 0x00RRGGBB, as XRGB8888 wants it.
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

fn mix(dst: u32, src: u32, a: f32) -> u32 {
    let ch = |sh: u32| {
        let (d, s) = (((dst >> sh) & 0xff) as f32, ((src >> sh) & 0xff) as f32);
        ((d + (s - d) * a).round() as u32) << sh
    };
    ch(16) | ch(8) | ch(0)
}

/// The lines the menu is laid out for; it is scaled to the mode's.
pub const LINES: f32 = 1080.0;

/// How much bigger than at [`LINES`] things are on a picture `h` high.
pub fn scale(h: f32) -> f32 {
    h / LINES
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, px: vec![0; w * h] }
    }

    pub fn scale(&self) -> f32 {
        scale(self.h as f32)
    }

    pub fn all(&self) -> Area {
        Area { x: 0, y: 0, w: self.w, h: self.h }
    }

    /// Copies `a` of it, turned, to a screen's XRGB8888 memory, a row every `pitch` bytes; the screen's area
    /// that took.
    pub fn show(&self, turn: Turn, a: Area, out: &mut [u8], pitch: usize) -> Area {
        if a.w == 0 || a.h == 0 {
            return a;
        }
        let (w, h) = turn.size(self.w, self.h);
        let (p, q) = (turn.place(a.x, a.y, self.w, self.h), turn.place(a.x + a.w - 1, a.y + a.h - 1, self.w, self.h));
        let to = Area { x: p.0.min(q.0), y: p.1.min(q.1), w: p.0.abs_diff(q.0) + 1, h: p.1.abs_diff(q.1) + 1 };
        let from = |x: usize, y: usize| {
            let (x, y) = turn.back().place(x, y, w, h);
            (y * self.w + x) as isize
        };
        for y in to.y..to.y + to.h {
            // Along a row of the screen the picture's pixels are a step apart, whatever the turn.
            let (mut at, step) = (from(to.x, y), from((to.x + 1).min(w - 1), y) - from(to.x, y));
            for d in out[y * pitch + to.x * 4..][..to.w * 4].chunks_exact_mut(4) {
                d.copy_from_slice(&self.px[at as usize].to_le_bytes());
                at += step;
            }
        }
        to
    }

    /// The pixels of `a`, for [`Canvas::restore`].
    pub fn grab(&self, a: Area) -> Vec<u32> {
        (a.y..a.y + a.h).flat_map(|y| &self.px[y * self.w + a.x..][..a.w]).copied().collect()
    }

    /// Puts back the pixels of `a` that were drawn over.
    pub fn restore(&mut self, a: Area, px: &[u32]) {
        for (y, row) in (a.y..).zip(px.chunks_exact(a.w.max(1))) {
            self.px[y * self.w + a.x..][..a.w].copy_from_slice(row);
        }
    }

    fn blend(&mut self, x: i64, y: i64, color: u32, a: f32) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h || a <= 0.0 {
            return;
        }
        let p = &mut self.px[y as usize * self.w + x as usize];
        *p = if a >= 1.0 { color } else { mix(*p, color, a) };
    }

    /// A box with round corners of radius `r`, edges smoothed.
    pub fn rounded(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32, alpha: f32) {
        self.boxed(x, y, w, h, r, None, color, alpha);
    }

    /// The same box's edge, `line` px wide, inside it.
    pub fn outline(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, line: f32, color: u32, alpha: f32) {
        self.boxed(x, y, w, h, r, Some(line), color, alpha);
    }

    fn boxed(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, line: Option<f32>, color: u32, alpha: f32) {
        let r = r.min(w / 2.0).min(h / 2.0);
        for py in y.floor() as i64..(y + h).ceil() as i64 {
            for px in x.floor() as i64..(x + w).ceil() as i64 {
                // Distance outside the box, its corners rounded; 0.5 px of smoothing.
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let dx = (x + r - cx).max(cx - (x + w - r)).max(0.0);
                let dy = (y + r - cy).max(cy - (y + h - r)).max(0.0);
                let edge = (dx * dx + dy * dy).sqrt() - r;
                let inside = (x - cx).max(cx - x - w).max(y - cy).max(cy - y - h);
                let d = edge.max(inside);
                let d = line.map_or(d, |l| (d + l / 2.0).abs() - l / 2.0);
                self.blend(px, py, color, (0.5 - d).clamp(0.0, 1.0) * alpha);
            }
        }
    }

    /// Part of a ring round (cx, cy) of radius `r` and `line` px, from the top clockwise, `part` of the way round.
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, line: f32, part: f32, color: u32, alpha: f32) {
        let o = r + line;
        for py in (cy - o).floor() as i64..(cy + o).ceil() as i64 {
            for px in (cx - o).floor() as i64..(cx + o).ceil() as i64 {
                let (dx, dy) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
                let turn = (dx.atan2(-dy) / std::f32::consts::TAU).rem_euclid(1.0);
                if turn <= part {
                    let d = ((dx * dx + dy * dy).sqrt() - r).abs() - line / 2.0;
                    self.blend(px, py, color, (0.5 - d).clamp(0.0, 1.0) * alpha);
                }
            }
        }
    }

    /// A gradient from `top` to `bottom`, darker towards the corners by `vignette`.
    pub fn gradient(&mut self, top: u32, bottom: u32, vignette: f32) {
        let (w, h) = (self.w as f32, self.h as f32);
        for y in 0..self.h {
            let row = mix(top, bottom, y as f32 / h.max(1.0));
            let ny = (y as f32 + 0.5) / h * 2.0 - 1.0;
            for x in 0..self.w {
                let nx = (x as f32 + 0.5) / w * 2.0 - 1.0;
                let dark = (vignette * (nx * nx + ny * ny) * 0.5).min(1.0);
                self.px[y * self.w + x] = mix(row, 0, dark);
            }
        }
    }
}

impl Canvas {
    /// A premultiplied picture with its top left at (x, y).
    pub fn sprite(&mut self, s: &Sprite, x: i64, y: i64) {
        for sy in 0..s.h {
            let py = y + sy as i64;
            if py < 0 || py as usize >= self.h {
                continue;
            }
            for sx in 0..s.w {
                let px = x + sx as i64;
                let p = s.px[sy * s.w + sx];
                let a = p >> 24;
                if px < 0 || px as usize >= self.w || a == 0 {
                    continue;
                }
                let d = &mut self.px[py as usize * self.w + px as usize];
                let ch = |sh: u32| ((p >> sh) & 0xff) + (((*d >> sh) & 0xff) * (255 - a) + 127) / 255;
                *d = ch(16).min(255) << 16 | ch(8).min(255) << 8 | ch(0).min(255);
            }
        }
    }

    /// The mouse arrow: white, outlined, its tip at (x, y), 20 units of `k` px high. Returns where it is and
    /// what was there, for [`Canvas::restore`].
    pub fn arrow(&mut self, x: f32, y: f32, k: f32) -> (Area, Vec<u32>) {
        const P: [(f32, f32); 7] =
            [(0.0, 0.0), (0.0, 17.0), (4.0, 13.5), (7.0, 20.0), (9.5, 19.0), (6.5, 12.5), (12.0, 12.5)];
        let pts: Vec<(f32, f32)> = P.iter().map(|&(px, py)| (x + px * k, y + py * k)).collect();
        let edges: Vec<_> = pts.iter().zip(pts.iter().cycle().skip(1)).collect();
        let line = 1.2 * k;
        let (x0, y0) = ((x - 2.0).max(0.0) as usize, (y - 2.0).max(0.0) as usize);
        let (x1, y1) = (((x + 13.0 * k + 2.0) as usize).min(self.w), ((y + 21.0 * k + 2.0) as usize).min(self.h));
        let a = Area { x: x0, y: y0, w: x1.saturating_sub(x0), h: y1.saturating_sub(y0) };
        let under = self.grab(a);
        for py in y0 as i64..y1 as i64 {
            for px in x0 as i64..x1 as i64 {
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let mut inside = false;
                let mut dist = f32::MAX;
                for &(&(ax, ay), &(bx, by)) in &edges {
                    if (ay > cy) != (by > cy) && cx < ax + (cy - ay) * (bx - ax) / (by - ay) {
                        inside = !inside;
                    }
                    let (dx, dy) = (bx - ax, by - ay);
                    let t = (((cx - ax) * dx + (cy - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                    dist = dist.min((cx - ax - t * dx).hypot(cy - ay - t * dy));
                }
                if inside {
                    let white = (dist - line + 0.5).clamp(0.0, 1.0);
                    self.blend(px, py, 0x000000, 1.0);
                    self.blend(px, py, 0xffffff, white);
                } else {
                    self.blend(px, py, 0x000000, 0.5 - dist);
                }
            }
        }
        (a, under)
    }
}

const REGULAR: &[u8] = include_bytes!("../fonts/Inter-Regular.otf");
const SEMIBOLD: &[u8] = include_bytes!("../fonts/Inter-SemiBold.otf");

pub struct Fonts {
    fonts: [Font; 2],
    glyphs: HashMap<(bool, char, u32), (Metrics, Vec<u8>)>,
}

impl Fonts {
    pub fn new() -> Fonts {
        let load = |b: &[u8]| Font::from_bytes(b, FontSettings::default()).expect("built-in font");
        Fonts { fonts: [load(REGULAR), load(SEMIBOLD)], glyphs: HashMap::new() }
    }

    /// A theme's, else the built-in ones.
    pub fn with(own: Option<&(Vec<u8>, Vec<u8>)>) -> Fonts {
        let load = |b: &[u8]| Font::from_bytes(b, FontSettings::default());
        match own.map(|(r, b)| (load(r), load(b))) {
            Some((Ok(r), Ok(b))) => Fonts { fonts: [r, b], glyphs: HashMap::new() },
            _ => Fonts::new(),
        }
    }

    fn glyph(&mut self, bold: bool, c: char, size: f32) -> &(Metrics, Vec<u8>) {
        let font = &self.fonts[bold as usize];
        self.glyphs.entry((bold, c, size.to_bits())).or_insert_with(|| font.rasterize(c, size))
    }

    pub fn width(&mut self, bold: bool, size: f32, s: &str) -> f32 {
        s.chars().map(|c| self.glyph(bold, c, size).0.advance_width).sum()
    }

    /// `s`, cut with an ellipsis to fit `max`.
    pub fn fit(&mut self, bold: bool, size: f32, s: &str, max: f32) -> String {
        if self.width(bold, size, s) <= max {
            return s.to_string();
        }
        let room = max - self.width(bold, size, "…");
        let (mut w, mut out) = (0.0, String::new());
        for c in s.chars() {
            w += self.glyph(bold, c, size).0.advance_width;
            if w > room {
                break;
            }
            out.push(c);
        }
        out.trim_end().to_string() + "…"
    }

    /// Draws `s` with its baseline at `y`; returns its width.
    pub fn text(&mut self, c: &mut Canvas, bold: bool, size: f32, x: f32, y: f32, color: u32, s: &str) -> f32 {
        let mut pen = x;
        for ch in s.chars() {
            let (m, bitmap) = self.glyph(bold, ch, size);
            let (gx, gy) = (pen.round() as i64 + m.xmin as i64, y.round() as i64 - m.height as i64 - m.ymin as i64);
            for (i, a) in bitmap.iter().enumerate() {
                if *a > 0 {
                    c.blend(gx + (i % m.width) as i64, gy + (i / m.width) as i64, color, *a as f32 / 255.0);
                }
            }
            pen += m.advance_width;
        }
        pen - x
    }
}

impl Default for Fonts {
    fn default() -> Fonts {
        Fonts::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned() {
        let mut c = Canvas::new(5, 3);
        c.px.iter_mut().enumerate().for_each(|(i, p)| *p = 0x10_0000 + i as u32);
        for t in [0, 90, 180, 270].map(|d| Turn::degrees(d).unwrap()) {
            // A screen with rows longer than its pixels.
            let ((w, h), pitch) = (t.size(c.w, c.h), 28);
            let mut out = vec![0xee; h * pitch];
            assert_eq!(c.show(t, c.all(), &mut out, pitch), Area { x: 0, y: 0, w, h });
            for (x, y) in (0..c.h).flat_map(|y| (0..c.w).map(move |x| (x, y))) {
                let (px, py) = t.place(x, y, c.w, c.h);
                let at = py * pitch + px * 4;
                assert_eq!(out[at..at + 4], c.px[y * c.w + x].to_le_bytes(), "{t:?} {x} {y}");
            }
            assert!(out.chunks(pitch).all(|row| row[w * 4..].iter().all(|&b| b == 0xee)));
            // A part of it changes that part of the screen and no more.
            let (part, mut some) = (Area { x: 3, y: 1, w: 2, h: 2 }, vec![0xee; h * pitch]);
            let to = c.show(t, part, &mut some, pitch);
            assert_eq!((to.w, to.h), t.size(part.w, part.h));
            for (px, py) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
                let at = py * pitch + px * 4;
                let inside = (to.x..to.x + to.w).contains(&px) && (to.y..to.y + to.h).contains(&py);
                let want = if inside { &out[at..at + 4] } else { &[0xee; 4][..] };
                assert_eq!(&some[at..at + 4], want, "{t:?} {px} {py}");
            }
        }
    }

    #[test]
    fn arrow() {
        let mut c = Canvas::new(40, 30);
        c.px.iter_mut().enumerate().for_each(|(i, p)| *p = i as u32);
        let before = c.px.clone();
        // At the edge, part of it is outside.
        for (x, y) in [(10.0, 5.0), (39.0, 29.0), (0.0, 0.0)] {
            let (a, under) = c.arrow(x, y, 1.0);
            assert!(a.x + a.w <= c.w && a.y + a.h <= c.h && under.len() == a.w * a.h);
            let changed = |c: &Canvas, i: usize| c.px[i] != before[i];
            let inside = |i: usize| (a.x..a.x + a.w).contains(&(i % c.w)) && (a.y..a.y + a.h).contains(&(i / c.w));
            assert!((0..c.px.len()).any(|i| changed(&c, i)) && (0..c.px.len()).all(|i| !changed(&c, i) || inside(i)));
            c.restore(a, &under);
            assert!(c.px == before);
        }
    }
}
