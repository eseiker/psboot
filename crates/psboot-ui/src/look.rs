//! The menu as a picture: icons in rows, laid out for 1080 lines, scaled to the mode.
use crate::Item;
use crate::gfx::{Canvas, Fonts};
use crate::icons::{self, Sprite};

const BG: u32 = 0x0f1216;
const TEXT: u32 = 0xf2f4f7;
const DIM: u32 = 0x8a94a3;
const SEL: u32 = 0x2f6fed;
const SEL_DIM: u32 = 0xd6e2ff;

/// Where the entries are: a box for each one on the screen.
#[derive(Default)]
pub struct Layout {
    pub cells: Vec<Option<(f32, f32, f32, f32)>>,
    icon: usize,
}

impl Layout {
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.cells.iter().position(|c| c.is_some_and(|(cx, cy, w, h)| x >= cx && x < cx + w && y >= cy && y < cy + h))
    }

    /// The entry above or below `sel`, by the boxes' places.
    pub fn step(&self, sel: usize, down: bool) -> usize {
        let Some((x, y, ..)) = self.cells.get(sel).copied().flatten() else { return sel };
        let row = |c: &Option<(f32, f32, f32, f32)>| c.map(|(_, cy, ..)| cy);
        let next = self.cells.iter().filter_map(row).filter(|&cy| if down { cy > y } else { cy < y });
        let Some(ny) = (if down { next.reduce(f32::min) } else { next.reduce(f32::max) }) else {
            return if down { (sel + 1).min(self.cells.len() - 1) } else { sel.saturating_sub(1) };
        };
        (0..self.cells.len())
            .filter(|&i| row(&self.cells[i]) == Some(ny))
            .min_by(|&a, &b| {
                let d = |i: usize| (self.cells[i].unwrap().0 - x).abs();
                d(a).total_cmp(&d(b))
            })
            .unwrap_or(sel)
    }
}

/// Icon pictures made for one size, kept between frames.
#[derive(Default)]
pub struct Icons {
    size: usize,
    got: Vec<Option<Option<Sprite>>>,
}

impl Icons {
    fn get(&mut self, i: usize, it: &Item, size: usize) -> Option<&Sprite> {
        if self.size != size || self.got.len() <= i {
            if self.size != size {
                self.got.clear();
            }
            self.size = size;
            self.got.resize_with(self.got.len().max(i + 1), || None);
        }
        self.got[i].get_or_insert_with(|| it.look.icon.as_deref().and_then(|b| icons::decode(b, size))).as_ref()
    }
}

/// A letter on the OS's colour, for an entry without an icon.
fn letter(c: &mut Canvas, f: &mut Fonts, it: &Item, x: f32, y: f32, size: f32) {
    let name = if it.look.name.is_empty() { &it.title } else { &it.look.name };
    let ch = name.chars().find(|c| c.is_alphanumeric()).map_or('?', |c| c.to_ascii_uppercase());
    let color = it.look.color.unwrap_or_else(|| {
        const SOFT: [u32; 6] = [0x3b6fd4, 0x8a4fd1, 0x2f9e8f, 0xc0603a, 0x5a7a2e, 0xb8457a];
        SOFT[name.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)) % SOFT.len()]
    });
    let m = size * 0.1;
    c.rounded(x + m, y + m, size - 2.0 * m, size - 2.0 * m, size * 0.22, color, 1.0);
    let t = ch.to_string();
    let fs = size * 0.46;
    let w = f.width(true, fs, &t);
    f.text(c, true, fs, x + (size - w) / 2.0, y + size / 2.0 + fs * 0.36, TEXT, &t);
}

/// `s` centred on `cx`.
fn centre(c: &mut Canvas, f: &mut Fonts, bold: bool, size: f32, cx: f32, y: f32, color: u32, s: &str, max: f32) {
    let s = f.fit(bold, size, s, max);
    let w = f.width(bold, size, &s);
    f.text(c, bold, size, cx - w / 2.0, y, color, &s);
}

pub fn frame(
    c: &mut Canvas,
    f: &mut Fonts,
    icons: &mut Icons,
    title: &str,
    items: &[Item],
    sel: usize,
    left: Option<u64>,
    notes: &[String],
) -> Layout {
    let s = c.h as f32 / 1080.0;
    let (x, w) = (120.0 * s, c.w as f32 - 240.0 * s);
    c.fill(BG);
    f.text(c, true, 44.0 * s, x, 110.0 * s, TEXT, title);

    let foot = c.h as f32 - 60.0 * s;
    let count = foot - 60.0 * s;
    let mut bottom = count - 50.0 * s;
    for n in notes.iter().rev() {
        let n = f.fit(false, 24.0 * s, n, w);
        f.text(c, false, 24.0 * s, x, bottom, DIM, &n);
        bottom -= 36.0 * s;
    }

    // The highlighted entry in full, under the icons.
    let detail = bottom - 30.0 * s;
    if let Some(it) = items.get(sel) {
        let size = 32.0 * s;
        let t = f.fit(true, size, &it.title, w * 0.7);
        let root = if it.root.is_empty() { String::new() } else { format!("   {}", it.root) };
        let room = w - f.width(true, size, &t);
        let root = f.fit(false, 26.0 * s, &root, room);
        let tw = f.width(true, size, &t) + f.width(false, 26.0 * s, &root);
        let tx = c.w as f32 / 2.0 - tw / 2.0;
        let tx = tx + f.text(c, true, size, tx, detail, TEXT, &t);
        f.text(c, false, 26.0 * s, tx, detail, DIM, &root);
    }

    let l = layout(c.w as f32, s, items.len(), 160.0 * s, detail - 70.0 * s, sel);
    for (i, (it, cell)) in items.iter().zip(&l.cells).enumerate() {
        let Some((cx, cy, cw, ch)) = *cell else { continue };
        let k = cw / (300.0 * s);
        let on = i == sel;
        if on {
            c.rounded(cx, cy, cw, ch, 24.0 * k * s, SEL, 1.0);
        }
        let size = l.icon as f32;
        let (ix, iy) = (cx + (cw - size) / 2.0, cy + 20.0 * k * s);
        match icons.get(i, it, l.icon) {
            Some(sp) => {
                let (sx, sy) = (ix + (size - sp.w as f32) / 2.0, iy + (size - sp.h as f32) / 2.0);
                c.sprite(sp, sx.round() as i64, sy.round() as i64);
            }
            None => letter(c, f, it, ix, iy, size),
        }
        let base = iy + size + 48.0 * k * s;
        let mid = cx + cw / 2.0;
        centre(c, f, on, 28.0 * k * s, mid, base, TEXT, &it.title, cw - 24.0 * k * s);
        let root_color = if on { SEL_DIM } else { DIM };
        centre(c, f, false, 24.0 * k * s, mid, base + 34.0 * k * s, root_color, &it.root, cw - 24.0 * k * s);
    }

    if let Some(left) = left {
        f.text(c, false, 28.0 * s, x, count, TEXT, &format!("Booting the highlighted entry in {left} s"));
    }
    let keys = "← →  choose      Click, Cross or Enter  boot      C  shell";
    f.text(c, false, 24.0 * s, x, foot, DIM, keys);
    l
}

/// Rows of boxes centred between `top` and `bottom`, smaller when many;
/// when even the smallest do not fit, the rows around `sel`.
fn layout(width: f32, s: f32, n: usize, top: f32, bottom: f32, sel: usize) -> Layout {
    let room = (width - 160.0 * s, (bottom - top).max(1.0));
    let mut fit = (1.0, 1, 1, 1);
    for k in [1.0, 0.85, 0.7, 0.6, 0.5] {
        let (cw, ch) = (300.0 * k * s, 300.0 * k * s);
        let cols = ((room.0 / cw) as usize).clamp(1, n.max(1));
        let rows = n.div_ceil(cols);
        let shown = ((room.1 / ch) as usize).max(1).min(rows);
        fit = (k, cols, rows, shown);
        if shown == rows {
            break;
        }
    }
    let (k, cols, rows, shown) = fit;
    let (cw, ch) = (300.0 * k * s, 300.0 * k * s);
    let first = (sel / cols).saturating_sub(shown - 1).min(rows - shown);
    let y0 = top + (room.1 - shown as f32 * ch) / 2.0;
    let cells = (0..n)
        .map(|i| {
            let (r, col) = (i / cols, i % cols);
            if r < first || r >= first + shown {
                return None;
            }
            let in_row = (n - r * cols).min(cols);
            let x0 = (width - in_row as f32 * cw) / 2.0;
            Some((
                x0 + col as f32 * cw + 10.0 * k * s,
                y0 + (r - first) as f32 * ch,
                cw - 20.0 * k * s,
                ch - 10.0 * k * s,
            ))
        })
        .collect();
    Layout { cells, icon: (180.0 * k * s).round() as usize }
}

/// A passphrase being typed, one * per character.
pub fn prompt(c: &mut Canvas, f: &mut Fonts, title: &str, label: &str, typed: usize, note: &str) {
    let s = c.h as f32 / 1080.0;
    let (x, w) = (120.0 * s, c.w as f32 - 240.0 * s);
    c.fill(BG);
    f.text(c, true, 44.0 * s, x, 110.0 * s, TEXT, title);
    let label = f.fit(false, 36.0 * s, label, w);
    f.text(c, false, 36.0 * s, x, 270.0 * s, TEXT, &label);
    c.rounded(x - 24.0 * s, 310.0 * s, w + 48.0 * s, 72.0 * s, 14.0 * s, SEL, 1.0);
    let stars = f.fit(true, 36.0 * s, &"*".repeat(typed), w);
    f.text(c, true, 36.0 * s, x, 362.0 * s, SEL_DIM, &stars);
    f.text(c, false, 28.0 * s, x, 440.0 * s, TEXT, note);
    let keys = "Type the passphrase on a keyboard      Enter  unlock      Esc  skip";
    f.text(c, false, 24.0 * s, x, c.h as f32 - 60.0 * s, DIM, keys);
}

#[cfg(test)]
mod tests {
    use super::*;
    use psboot_core::icon::Look;
    use std::io::Write;

    #[test]
    fn rows() {
        let l = layout(1920.0, 1.0, 12, 160.0, 900.0, 11);
        let ys: Vec<f32> = l.cells.iter().flatten().map(|c| c.1).collect();
        assert_eq!(ys.len(), 12);
        assert!(ys.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(l.step(0, true), 6.min(l.cells.iter().position(|c| c.unwrap().1 > ys[0]).unwrap()));
        let many = layout(1920.0, 1.0, 80, 160.0, 900.0, 79);
        assert!(many.cells[79].is_some() && many.cells[0].is_none());
    }

    /// PSBOOT_UI_PPM=<file> keeps the picture, to look at.
    #[test]
    fn picture() {
        let mut c = Canvas::new(1920, 1080);
        let mut f = Fonts::new();
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
            <circle cx="32" cy="32" r="30" fill="#8a2be2"/><path d="M20 18h16a10 10 0 0 1 0 20H26v8h-6z" fill="#fff"/></svg>"##;
        let png = crate::icons::tests::png_file(256, 256, [0x3c, 0x6e, 0xb4]);
        let look =
            |name: &str, color, icon: Option<&[u8]>| Look { name: name.into(), color, icon: icon.map(Vec::from) };
        let items: Vec<Item> = [
            ("Bazzite 43.20261201.0 (ostree:0)", "USB drive", look("Bazzite", Some(0x8a2be2), Some(&svg[..]))),
            ("Bazzite 43.20261128.0 (ostree:1)", "USB drive", look("Bazzite", Some(0x8a2be2), Some(&svg[..]))),
            ("Fedora Linux 43 (ostree:0)", "SSD", look("Fedora Linux", None, Some(&png))),
            ("Arch Linux", "SSD", look("Arch Linux", Some(0x1793d1), None)),
            ("Back to the PS5 OS", "", Look::default()),
        ]
        .into_iter()
        .map(|(t, r, look)| Item { title: t.into(), root: r.into(), look })
        .collect();
        let notes = ["Bluetooth: connected to DualSense Wireless Controller".to_string()];
        let l = frame(&mut c, &mut f, &mut Icons::default(), "ps5-bootc", &items, 1, Some(7), &notes);
        assert_eq!(c.px[0], BG);
        let (x, y, w, h) = l.cells[1].unwrap();
        assert_eq!(l.hit(x + w / 2.0, y + h / 2.0), Some(1));
        assert_eq!(l.hit(1.0, 1.0), None);
        assert_eq!((l.step(1, true), l.step(1, false)), (2, 0));
        c.arrow(x + w / 2.0, y + h / 2.0, 1.6);
        if let Some(p) = std::env::var_os("PSBOOT_UI_PPM") {
            let mut out = std::fs::File::create(p).unwrap();
            writeln!(out, "P6 {} {} 255", c.w, c.h).unwrap();
            let rgb: Vec<u8> = c.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
            out.write_all(&rgb).unwrap();
        }
    }
}
