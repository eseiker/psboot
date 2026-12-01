//! The menu as a picture, for KMS: laid out for 1080 lines, scaled to the mode.
use crate::Item;
use crate::gfx::{Canvas, Fonts};

const BG: u32 = 0x0f1216;
const TEXT: u32 = 0xf2f4f7;
const DIM: u32 = 0x8a94a3;
const SEL: u32 = 0x2f6fed;
const SEL_DIM: u32 = 0xd6e2ff;

pub fn frame(
    c: &mut Canvas,
    f: &mut Fonts,
    title: &str,
    items: &[Item],
    sel: usize,
    left: Option<u64>,
    notes: &[String],
) {
    let s = c.h as f32 / 1080.0;
    let (x, w) = (120.0 * s, c.w as f32 - 240.0 * s);
    c.fill(BG);
    f.text(c, true, 52.0 * s, x, 130.0 * s, TEXT, title);

    let foot = c.h as f32 - 60.0 * s;
    let count = foot - 60.0 * s;
    let mut bottom = count - 50.0 * s;
    for n in notes.iter().rev() {
        let n = f.fit(false, 24.0 * s, n, w);
        f.text(c, false, 24.0 * s, x, bottom, DIM, &n);
        bottom -= 36.0 * s;
    }

    let (top, row) = (190.0 * s, 80.0 * s);
    let room = (((bottom - 20.0 * s - top) / row) as usize).max(1);
    let first = sel.saturating_sub(room - 1).min(items.len().saturating_sub(room));
    for (i, it) in items.iter().enumerate().skip(first).take(room) {
        let y = top + (i - first) as f32 * row;
        let on = i == sel;
        if on {
            c.rounded(x - 24.0 * s, y, w + 48.0 * s, row - 8.0 * s, 14.0 * s, SEL, 1.0);
        }
        let base = y + row / 2.0 + 8.0 * s;
        let rw = if it.root.is_empty() { 0.0 } else { f.width(false, 28.0 * s, &it.root).min(w / 3.0) };
        let root = f.fit(false, 28.0 * s, &it.root, rw);
        f.text(c, false, 28.0 * s, x + w - rw, base, if on { SEL_DIM } else { DIM }, &root);
        let t = f.fit(on, 36.0 * s, &it.title, w - rw - 40.0 * s);
        f.text(c, on, 36.0 * s, x, base + 2.0 * s, TEXT, &t);
    }

    if let Some(l) = left {
        f.text(c, false, 28.0 * s, x, count, TEXT, &format!("Booting the highlighted entry in {l} s"));
    }
    let keys = "↑ ↓  choose      Cross or Enter  boot      C  shell";
    f.text(c, false, 24.0 * s, x, foot, DIM, keys);
}

/// A passphrase being typed, one * per character.
pub fn prompt(c: &mut Canvas, f: &mut Fonts, title: &str, label: &str, typed: usize, note: &str) {
    let s = c.h as f32 / 1080.0;
    let (x, w) = (120.0 * s, c.w as f32 - 240.0 * s);
    c.fill(BG);
    f.text(c, true, 52.0 * s, x, 130.0 * s, TEXT, title);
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
    use std::io::Write;

    /// KBOOT_UI_PPM=<file> keeps the picture, to look at.
    #[test]
    fn picture() {
        let mut c = Canvas::new(1920, 1080);
        let mut f = Fonts::new();
        let items: Vec<Item> = [
            ("Bazzite 43.20261201.0 (ostree:0)", "USB drive"),
            ("Bazzite 43.20261128.0 (ostree:1)", "USB drive"),
            ("Fedora Linux 43 (ostree:0)", "SSD"),
            ("Back to the PS5 OS", ""),
        ]
        .into_iter()
        .map(|(t, r)| Item { title: t.into(), root: r.into() })
        .collect();
        let notes = ["Bluetooth: connected to DualSense Wireless Controller".to_string()];
        frame(&mut c, &mut f, "ps5-bootc", &items, 1, Some(7), &notes);
        assert_ne!(c.px[0], c.px[1920 * 300 + 200]);
        if let Some(p) = std::env::var_os("KBOOT_UI_PPM") {
            let mut out = std::fs::File::create(p).unwrap();
            writeln!(out, "P6 {} {} 255", c.w, c.h).unwrap();
            let rgb: Vec<u8> = c.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
            out.write_all(&rgb).unwrap();
        }
    }
}
