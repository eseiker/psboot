//! The menu as a picture, in the theme's colours: big icons in a row (rows
//! when many), the picked one on a tile with a round button under it that
//! counts down; laid out for [`crate::gfx::LINES`] lines, scaled to the mode.
use crate::Item;
use crate::gfx::{Canvas, Fonts, Rect};
use crate::icons::{self, Sprite};
use crate::osk::{self, Osk};
use crate::pad::Profile;
use crate::theme::{Selection, Theme};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex};

/// Sizes at [`crate::gfx::LINES`]: of titles, of text, of a row of it, and how high the hints' baseline is.
const TITLE: f32 = 34.0;
const TEXT: f32 = 24.0;
const ROW: f32 = 34.0;
const FOOT: f32 = 48.0;
/// How wide text to read is at most.
const READING_WIDTH: f32 = 1600.0;

/// The hints' baseline.
fn foot(c: &Canvas) -> f32 {
    c.h as f32 - FOOT * c.scale()
}

/// Where the entries are: a box for each one on the screen.
#[derive(Default)]
pub struct Layout {
    pub cells: Vec<Option<Rect>>,
    icon: usize,
}

impl Layout {
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.cells.iter().position(|c| c.is_some_and(|c| c.contains(x, y)))
    }

    /// The entry above or below `sel`, by the boxes' places.
    pub fn step(&self, sel: usize, down: bool) -> usize {
        let Some(Rect { x, y, .. }) = self.cells.get(sel).copied().flatten() else { return sel };
        let row = |c: &Option<Rect>| c.map(|c| c.y);
        let next = self.cells.iter().filter_map(row).filter(|&cy| if down { cy > y } else { cy < y });
        let Some(ny) = (if down { next.reduce(f32::min) } else { next.reduce(f32::max) }) else {
            return if down { (sel + 1).min(self.cells.len() - 1) } else { sel.saturating_sub(1) };
        };
        (0..self.cells.len())
            .filter(|&i| row(&self.cells[i]) == Some(ny))
            .min_by(|&a, &b| {
                let d = |i: usize| (self.cells[i].unwrap().x - x).abs();
                d(a).total_cmp(&d(b))
            })
            .unwrap_or(sel)
    }
}

/// The background and icon pictures made for one size, kept between frames.
#[derive(Default)]
pub struct Cache {
    /// The pad there is, for its buttons in the hints.
    pub pad: Option<Profile>,
    bg: Option<Arc<Canvas>>,
    /// Each item's icon, by its look's name, its size and whether it is grey.
    got: Vec<Option<Got>>,
    /// A pad's buttons that are shapes, by name, size and colour.
    buttons: HashMap<(String, usize, u32), Option<Sprite>>,
    /// The mark on what is not to be trusted, and its size.
    warning: Option<(usize, Option<Sprite>)>,
}

/// An item's icon, and what it was made for.
struct Got {
    name: String,
    size: usize,
    off: bool,
    icon: Option<Sprite>,
}

impl Cache {
    fn icon(&mut self, i: usize, it: &Item, t: &Theme, size: usize) -> Option<&Sprite> {
        if self.got.len() <= i {
            self.got.resize_with(i + 1, || None);
        }
        if self.got[i].as_ref().is_none_or(|g| (&g.name[..], g.size, g.off) != (&it.look.name[..], size, it.off)) {
            let own = it.look.icon.as_deref().filter(|_| it.look.own);
            let themed = if own.is_none() { t.icon(&it.look.ids) } else { None };
            let b = own.or(themed.as_deref()).or(it.look.icon.as_deref());
            let mut icon = b.and_then(|b| icons::decode(b, size));
            if let Some(sp) = icon.as_mut().filter(|_| it.off) {
                grey(sp);
            }
            self.got[i] = Some(Got { name: it.look.name.clone(), size, off: it.off, icon });
        }
        self.got[i].as_ref().and_then(|g| g.icon.as_ref())
    }

    fn button(&mut self, name: &str, size: usize, color: u32) -> Option<&Sprite> {
        let made = || icons::decode(button_svg(name, color)?.as_bytes(), size);
        self.buttons.entry((name.to_string(), size, color)).or_insert_with(made).as_ref()
    }

    fn warning(&mut self, t: &Theme, size: usize) -> Option<&Sprite> {
        if self.warning.as_ref().is_none_or(|w| w.0 != size) {
            self.warning = Some((size, t.icon(&["warning".into()]).and_then(|b| icons::decode(&b, size))));
        }
        self.warning.as_ref().and_then(|w| w.1.as_ref())
    }

    /// The theme's background on `c`.
    fn background(&mut self, c: &mut Canvas, t: &Theme) {
        if self.bg.as_ref().is_none_or(|b| (b.w, b.h) != (c.w, c.h)) {
            self.bg = Some(background(c.w, c.h, t));
        }
        c.px.copy_from_slice(&self.bg.as_ref().unwrap().px);
    }
}

/// The theme's background at a size. The last one made is kept from screen to screen: at 4K it is most of
/// what a new screen takes to draw.
fn background(w: usize, h: usize, t: &Theme) -> Arc<Canvas> {
    type Of = (usize, usize, u32, u32, u32, Option<u64>);
    static LAST: Mutex<Option<(Of, Arc<Canvas>)>> = Mutex::new(None);
    let image = t.image.as_ref().map(|i| {
        let mut h = DefaultHasher::new();
        i.hash(&mut h);
        h.finish()
    });
    let of = (w, h, t.top, t.bottom, t.vignette.to_bits(), image);
    let mut last = LAST.lock().unwrap();
    if let Some((_, b)) = last.as_ref().filter(|l| l.0 == of) {
        return b.clone();
    }
    let mut b = Canvas::new(w, h);
    match t.image.as_deref().and_then(|i| icons::cover(i, w, h)) {
        Some(s) => b.sprite(&s, 0, 0),
        None => b.gradient(t.top, t.bottom, t.vignette),
    }
    let b = Arc::new(b);
    *last = Some((of, b.clone()));
    b
}

/// Grey and a little faded, for what is not connected.
fn grey(s: &mut Sprite) {
    for p in &mut s.px {
        let ch = |sh: u32| (*p >> sh) & 0xff;
        let l = (ch(16) * 77 + ch(8) * 150 + ch(0) * 29) / 256 * 7 / 10;
        *p = (ch(24) * 7 / 10) << 24 | l << 16 | l << 8 | l;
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
    let m = size * 0.08;
    c.rounded(x + m, y + m, size - 2.0 * m, size - 2.0 * m, size * 0.24, color, 1.0);
    let t = ch.to_string();
    let fs = size * 0.46;
    let w = f.width(true, fs, &t);
    f.text(c, true, fs, x + (size - w) / 2.0, y + size / 2.0 + fs * 0.36, 0xffffff, &t);
}

/// A pad's buttons by their places (`dpad`, `south`, `l1 r1`, `r2|start` for the first it has), a key, and
/// what they do.
pub type Hint<'a> = (&'a str, &'a str, &'a str);

/// What the pad calls the buttons at `places`; nothing without a pad.
fn named(pad: Option<&Profile>, places: &str) -> String {
    let names = pad.map(|p| places.split(' ').map(|b| p.name(b)).filter(|n| !n.is_empty()).collect::<Vec<_>>());
    names.unwrap_or_default().join(" ")
}

/// A pad's buttons that are shapes, by what a profile calls them.
fn shape(name: &str) -> Option<&'static str> {
    Some(match name {
        "cross" => r#"<path d="M11 11l10 10M21 11L11 21" stroke-width="2.6"/>"#,
        "circle" => r#"<circle cx="16" cy="16" r="5.5" stroke-width="2.4"/>"#,
        "square" => r#"<rect x="11" y="11" width="10" height="10" stroke-width="2.4"/>"#,
        "triangle" => r#"<path d="M16 9.5l6.5 11h-13z" stroke-width="2.4" stroke-linejoin="round"/>"#,
        "dpad" => r#"<path d="M13 6h6v7h7v6h-7v7h-6v-7H6v-6h7z" fill="currentColor" stroke="none"/>"#,
        _ => return None,
    })
}

/// One of them as a picture in `color`.
fn button_svg(name: &str, color: u32) -> Option<String> {
    let shape = shape(name)?;
    let ring = if name == "dpad" { "" } else { r#"<circle cx="16" cy="16" r="14" stroke-width="1.8"/>"# };
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" color="#{color:06x}"><g fill="none" stroke="#{color:06x}">{ring}{shape}</g></svg>"##
    ))
}

/// A button at `x`, its middle at `y`; how wide it is. Drawn only with `c`.
fn button_glyph(
    c: Option<&mut Canvas>,
    f: &mut Fonts,
    cache: &mut Cache,
    name: &str,
    x: f32,
    y: f32,
    size: f32,
    color: u32,
) -> f32 {
    if name.is_empty() {
        return 0.0;
    }
    if shape(name).is_some() {
        if let Some((c, sp)) = c.zip(cache.button(name, size as usize, color)) {
            c.sprite(sp, x.round() as i64, (y - size / 2.0).round() as i64);
        }
        return size;
    }
    // Any other name, on a pill.
    let fs = size * 0.5;
    let w = f.width(true, fs, name) + size * 0.6;
    if let Some(c) = c {
        c.outline(x, y - size * 0.4, w, size * 0.8, size * 0.4, (size * 0.06).max(1.5), color, 0.9);
        f.text(c, true, fs, x + size * 0.3, y + fs * 0.36, color, name);
    }
    w
}

/// The hints along the bottom, centred on `mid`, their baseline at `y`.
fn hints(c: &mut Canvas, f: &mut Fonts, cache: &mut Cache, t: &Theme, mid: f32, y: f32, s: f32, hints: &[Hint]) {
    let (size, fs, gap) = (30.0 * s, 22.0 * s, 10.0 * s);
    // One with neither a button nor a key is for a pad that is not there.
    let pad = cache.pad.as_ref();
    let hints: Vec<_> =
        hints.iter().map(|h| (named(pad, h.0), h.1, h.2)).filter(|h| !(h.0.is_empty() && h.1.is_empty())).collect();
    let mut draw = |mut c: Option<&mut Canvas>, f: &mut Fonts, x0: f32| {
        let mut x = x0;
        for (i, (pad, key, what)) in hints.iter().enumerate() {
            if i > 0 {
                x += 40.0 * s;
            }
            let g = button_glyph(c.as_deref_mut(), f, cache, pad, x, y - fs * 0.36, size, t.dim);
            x += g + if g > 0.0 { gap } else { 0.0 };
            for (text, bold) in [(*key, true), (*what, false)].into_iter().filter(|p| !p.0.is_empty()) {
                if let Some(c) = c.as_deref_mut() {
                    f.text(c, bold, fs, x, y, if bold { t.text } else { t.dim }, text);
                }
                x += f.width(bold, fs, text) + gap;
            }
        }
        x - gap - x0
    };
    let w = draw(None, f, 0.0);
    draw(Some(c), f, mid - w / 2.0);
}

/// `s` centred on `cx`.
fn centre(c: &mut Canvas, f: &mut Fonts, bold: bool, size: f32, cx: f32, y: f32, color: u32, s: &str, max: f32) {
    let s = f.fit(bold, size, s, max);
    let w = f.width(bold, size, &s);
    f.text(c, bold, size, cx - w / 2.0, y, color, &s);
}

/// A cell's parts, in icon sizes from its top: the icon, the name's and the root's baselines, the button's centre.
const ICON_AT: f32 = 0.12;
const NAME_AT: f32 = 1.4;
const ROOT_AT: f32 = 1.62;
const BUTTON_AT: f32 = 2.0;
const CELL: (f32, f32) = (1.7, 2.26);
/// The corner icons' size at [`crate::gfx::LINES`] lines.
const TOOL: f32 = 34.0;

pub fn frame(
    c: &mut Canvas,
    f: &mut Fonts,
    cache: &mut Cache,
    t: &Theme,
    title: &str,
    items: &[Item],
    sel: usize,
    left: Option<(u64, u64)>,
    notes: &[String],
    back: bool,
) -> Layout {
    let s = c.scale();
    let (w, mid) = (c.w as f32, c.w as f32 / 2.0);
    cache.background(c, t);
    let mut top = 80.0 * s;
    if t.title {
        centre(c, f, true, TITLE * s, mid, 90.0 * s, t.text, title, w * 0.6);
        top = 140.0 * s;
    }
    // The small icons in the top right corner, and what psboot is doing under them.
    let (tools, main): (Vec<usize>, Vec<usize>) = (0..items.len()).partition(|&i| items[i].tool);
    let small = (TOOL * s).round();
    let (tw, th) = (1.5 * small, 1.4 * small);
    let below = if tools.is_empty() { 0.0 } else { 24.0 * s + th };
    for (i, n) in notes.iter().enumerate() {
        let n = f.fit(false, 22.0 * s, n, w * 0.45);
        let nw = f.width(false, 22.0 * s, &n);
        f.text(c, false, 22.0 * s, w - 48.0 * s - nw, below + (52.0 + 32.0 * i as f32) * s, t.dim, &n);
    }
    top = top.max(below + (70.0 + 32.0 * notes.len() as f32) * s);

    let foot = foot(c);
    let edit = items.get(sel).is_some_and(|i| i.edit).then_some(("north", "E", "edit"));
    let (enter, last) = if back { ("pick", ("east", "Esc", "back")) } else { ("start", ("west", "C", "commands")) };
    let keys: Vec<Hint> =
        [("dpad", "← →", "choose"), ("south", "Enter", enter)].into_iter().chain(edit).chain([last]).collect();
    hints(c, f, cache, t, mid, foot, s, &keys);
    // The picked entry in full: its name in the row may be cut short.
    let detail = foot - 64.0 * s;
    if let Some(it) = items.get(sel) {
        let root = if it.root.is_empty() { String::new() } else { format!("   {}", it.root) };
        let name = f.fit(true, 28.0 * s, &it.title, w * 0.6);
        let root = f.fit(false, TEXT * s, &root, w * 0.3);
        let nw = f.width(true, 28.0 * s, &name) + f.width(false, TEXT * s, &root);
        let x = mid - nw / 2.0;
        let x = x + f.text(c, true, 28.0 * s, x, detail, t.text, &name);
        f.text(c, false, TEXT * s, x, detail, t.dim, &root);
    }

    // The entries in rows.
    let bottom = detail - 50.0 * s;
    let at = main.iter().position(|&i| i == sel).unwrap_or(0);
    let entries = layout(w, t.icon * s, main.len(), top, bottom, at);
    let mut cells = vec![None; items.len()];
    for (k, &i) in main.iter().enumerate() {
        cells[i] = entries.cells[k];
    }
    for (k, &i) in tools.iter().enumerate() {
        let x = w - 36.0 * s - tw * (tools.len() - k) as f32;
        cells[i] = Some(Rect { x, y: 24.0 * s, w: tw, h: th });
    }
    let l = Layout { cells, icon: entries.icon };
    let icon = l.icon as f32;
    for (i, (it, cell)) in items.iter().zip(&l.cells).enumerate() {
        let Some(Rect { x: cx, y: cy, w: cw, h: ch }) = *cell else { continue };
        if it.tool {
            if i == sel {
                c.rounded(cx, cy, cw, ch, 0.25 * small, t.selection, t.selection_alpha);
            }
            let (ix, iy) = (cx + (cw - small) / 2.0, cy + (ch - small) / 2.0);
            match cache.icon(i, it, t, small as usize) {
                Some(sp) => {
                    let (sx, sy) = (ix + (small - sp.w as f32) / 2.0, iy + (small - sp.h as f32) / 2.0);
                    c.sprite(sp, sx.round() as i64, sy.round() as i64)
                }
                None => letter(c, f, it, ix, iy, small),
            }
            continue;
        }
        let (on, m) = (i == sel, cx + cw / 2.0);
        let (ix, iy) = (m - icon / 2.0, cy + ICON_AT * icon);
        if on {
            let (pad, r) = (0.1 * icon, 0.14 * icon);
            match t.style {
                Selection::Tile => {
                    let h = (ROOT_AT + 0.1) * icon;
                    c.rounded(cx, cy, cw, h, r, t.selection, t.selection_alpha);
                }
                Selection::Ring => {
                    let side = icon + 2.0 * pad;
                    c.outline(
                        ix - pad,
                        iy - pad,
                        side,
                        side,
                        r,
                        (0.025 * icon).max(2.0),
                        t.selection,
                        t.selection_alpha,
                    );
                }
                Selection::Underline => {
                    let y = cy + (ROOT_AT + 0.06) * icon;
                    c.rounded(m - cw * 0.2, y, cw * 0.4, (0.03 * icon).max(3.0), 2.0, t.selection, t.selection_alpha);
                }
            }
        }
        match cache.icon(i, it, t, l.icon) {
            Some(sp) => {
                let (sx, sy) = (ix + (icon - sp.w as f32) / 2.0, iy + (icon - sp.h as f32) / 2.0);
                c.sprite(sp, sx.round() as i64, sy.round() as i64);
            }
            None => letter(c, f, it, ix, iy, icon),
        }
        let mark = (0.36 * icon).round();
        if let Some(sp) = cache.warning(t, mark as usize).filter(|_| it.warn) {
            c.sprite(sp, (ix + icon - mark).round() as i64, (iy + icon - mark).round() as i64);
        }
        let room = cw - 0.1 * icon;
        centre(c, f, on, 0.17 * icon, m, cy + NAME_AT * icon, t.text, &it.title, room);
        centre(c, f, false, 0.14 * icon, m, cy + ROOT_AT * icon, t.dim, &it.root, room);
        if on {
            button(c, f, t, m, cy + BUTTON_AT * icon, 0.16 * icon, left);
        }
    }
    l
}

/// The round button that starts the picked entry, a ring round it counting down.
fn button(c: &mut Canvas, f: &mut Fonts, t: &Theme, x: f32, y: f32, r: f32, left: Option<(u64, u64)>) {
    c.rounded(x - r, y - r, 2.0 * r, 2.0 * r, r, t.selection, (t.selection_alpha * 1.6).min(1.0));
    let size = r * 1.3;
    let aw = f.width(true, size, "→");
    f.text(c, true, size, x - aw / 2.0, y + size * 0.36, t.text, "→");
    if let Some((left, of)) = left.filter(|l| l.1 > 0) {
        let line = (r * 0.16).max(2.5);
        c.arc(x, y, r + line * 1.8, line, 1.0, t.dim, 0.3);
        c.arc(x, y, r + line * 1.8, line, left as f32 / of as f32, t.text, 0.95);
    }
}

/// Rows of cells centred between `top` and `bottom`, smaller when many;
/// when even the smallest do not fit, the rows around `sel`.
fn layout(width: f32, icon: f32, n: usize, top: f32, bottom: f32, sel: usize) -> Layout {
    let room = (width * 0.92, (bottom - top).max(1.0));
    let mut fit = (1.0, 1, 1, 1);
    for k in [1.0, 0.85, 0.7, 0.6, 0.5] {
        let (cw, ch) = (CELL.0 * icon * k, CELL.1 * icon * k);
        let cols = ((room.0 / cw) as usize).clamp(1, n.max(1));
        let rows = n.div_ceil(cols);
        let shown = ((room.1 / ch) as usize).max(1).min(rows);
        fit = (k, cols, rows, shown);
        if shown == rows {
            break;
        }
    }
    let (k, cols, rows, shown) = fit;
    let (cw, ch) = (CELL.0 * icon * k, CELL.1 * icon * k);
    let first = (sel / cols).saturating_sub(shown - 1).min(rows - shown);
    // A little above the middle, as the eye expects.
    let y0 = top + (room.1 - shown as f32 * ch) * 0.42;
    let cells = (0..n)
        .map(|i| {
            let (r, col) = (i / cols, i % cols);
            if r < first || r >= first + shown {
                return None;
            }
            let in_row = (n - r * cols).min(cols);
            let x0 = (width - in_row as f32 * cw) / 2.0;
            let gap = 0.06 * icon * k;
            Some(Rect { x: x0 + col as f32 * cw + gap, y: y0 + (r - first) as f32 * ch, w: cw - 2.0 * gap, h: ch })
        })
        .collect();
    Layout { cells, icon: (icon * k).round() as usize }
}

/// Typing with the keyboard on the screen; the keys show the rest of the pad.
pub const TYPING: &[Hint] = &[("south", "", "type"), ("r2|start", "Enter", "OK"), ("east", "Esc", "skip")];
/// The same for text to change, with a caret to move.
pub const EDITING: &[Hint] =
    &[("south", "", "type"), ("l1 r1", "← →", "move"), ("r2|start", "Enter", "OK"), ("east", "Esc", "back")];
/// Text to read.
pub const READING: &[Hint] = &[("dpad", "↑ ↓", "scroll"), ("l1 r1", "", "page"), ("south", "Enter", "OK")];
/// A message to read.
pub const TELL: &[Hint] = &[("south", "Enter", "OK"), ("east", "Esc", "back")];
/// A question before something boots.
pub const CONFIRM: &[Hint] = &[("south", "Enter", "boot"), ("east", "Esc", "back")];
/// The command line.
pub const CONSOLE: &[Hint] = &[
    ("south", "", "type"),
    ("select", "Tab", "complete"),
    ("", "↑ ↓", "earlier"),
    ("l1 r1", "PgUp PgDn", "scroll"),
    ("r2|start", "Enter", "run"),
    ("east", "Esc", "menu"),
];

/// An entry's lines to change; with `shell`, the command line is a key away.
pub fn entry_keys(shell: bool) -> Vec<Hint<'static>> {
    let mut keys = vec![
        ("south", "", "type"),
        ("l1 r1", "← →", "move"),
        ("select", "↑ ↓", "line"),
        ("r2|start", "Ctrl-X", "boot"),
    ];
    keys.extend(shell.then_some(("", "Ctrl-C", "commands")));
    keys.push(("east", "Esc", "discard"));
    keys
}

/// `text` in rows of `max` wide.
fn wrap(f: &mut Fonts, size: f32, text: &str, max: f32) -> Vec<String> {
    let mut rows = vec![];
    for l in text.lines() {
        let (mut row, mut w) = (String::new(), 0.0);
        for c in l.replace('\t', "    ").chars().filter(|c| !c.is_control()) {
            let a = f.width(false, size, c.encode_utf8(&mut [0; 4]));
            if w + a > max && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                w = 0.0;
            }
            row.push(c);
            w += a;
        }
        rows.push(row);
    }
    rows
}

/// `text` under `title` and `head`, from row `first` (past the end: its last page). Returns the first row
/// shown and the rows a page holds.
pub fn page(
    c: &mut Canvas,
    f: &mut Fonts,
    cache: &mut Cache,
    t: &Theme,
    title: &str,
    head: &str,
    text: &str,
    first: usize,
    keys: &[Hint],
) -> (usize, usize) {
    let s = c.scale();
    let (w, mid) = (c.w as f32, c.w as f32 / 2.0);
    let bw = (READING_WIDTH * s).min(w * 0.9);
    cache.background(c, t);
    centre(c, f, true, TITLE * s, mid, 80.0 * s, t.text, title, bw);
    centre(c, f, true, 26.0 * s, mid, 130.0 * s, t.dim, head, bw);
    let foot = foot(c);
    hints(c, f, cache, t, mid, foot, s, keys);
    let (size, line, top) = (TEXT * s, ROW * s, 190.0 * s);
    let rows = wrap(f, size, text, bw);
    let per = (((foot - 60.0 * s - top) / line) as usize).max(1);
    let first = first.min(rows.len().saturating_sub(per));
    for (i, r) in rows.iter().skip(first).take(per).enumerate() {
        f.text(c, false, size, mid - bw / 2.0, top + line * i as f32, t.text, r);
    }
    (first, per)
}

/// As much of `s` as fits in `max` around char `at`, with … where it is cut; and `at` in it.
fn window(f: &mut Fonts, size: f32, s: &str, at: usize, max: f32) -> (String, usize) {
    if f.width(true, size, s) <= max {
        return (s.to_string(), at);
    }
    let cs: Vec<char> = s.chars().collect();
    let room = max - 2.0 * f.width(true, size, "…");
    let mut adv = |i: usize| f.width(true, size, cs[i].encode_utf8(&mut [0; 4]));
    let (mut a, mut b, mut w) = (at, at, 0.0);
    // Most of the room before the caret, the rest after; then whatever is left before it.
    for (share, right) in [(0.7, false), (1.0, true), (1.0, false)] {
        loop {
            let i = if right { b } else { a.wrapping_sub(1) };
            if i >= cs.len() || w + adv(i) > room * share {
                break;
            }
            w += adv(i);
            if right { b += 1 } else { a -= 1 }
        }
    }
    let cut = |c: bool| if c { "…" } else { "" };
    let shown = format!("{}{}{}", cut(a > 0), cs[a..b].iter().collect::<String>(), cut(b < cs.len()));
    (shown, at - a + usize::from(a > 0))
}

/// A field with the line being typed in it, `text` in bold after `label`, a caret at char `at`.
fn field(c: &mut Canvas, f: &mut Fonts, t: &Theme, x: f32, y: f32, w: f32, h: f32, label: &str, text: &str, at: usize) {
    let s = c.scale();
    // In parts of its height, 72 at 1080 lines when it is the one thing asked.
    let (u, mid) = (h / 72.0, y + h / 2.0);
    let (size, base) = (34.0 * u, mid + 12.0 * u);
    c.rounded(x, y, w, h, h / 2.0, t.selection, t.selection_alpha);
    c.outline(x, y, w, h, h / 2.0, 2.0 * s, t.selection, (t.selection_alpha * 2.5).min(1.0));
    let lw = f.text(c, false, size, x + 32.0 * u, base, t.dim, label);
    let x = x + 32.0 * u + lw;
    let (shown, at) = window(f, size, text, at, w - 60.0 * u - lw);
    f.text(c, true, size, x, base, t.text, &shown);
    let before: String = shown.chars().take(at).collect();
    c.rounded(x + f.width(true, size, &before), mid - 22.0 * u, 3.0 * s, 44.0 * u, 0.0, t.text, 0.8);
}

/// The size of the console's text, and how wide its rows are.
fn console_text(c: &Canvas) -> (f32, f32) {
    let s = c.scale();
    (TEXT * s, (READING_WIDTH * s).min(c.w as f32 * 0.9))
}

/// `text` in rows as wide as the console's.
pub fn rows(c: &Canvas, f: &mut Fonts, text: &str) -> Vec<String> {
    let (size, bw) = console_text(c);
    wrap(f, size, text, bw)
}

/// The command line: as many of `rows` as fit, the last one `back` rows from the end; under them the line
/// being typed (its prompt, the text, the caret), none while a command runs; and the keyboard on the screen
/// with `osk`. Returns the rows a page holds and the keyboard's keys' boxes.
pub fn console(
    c: &mut Canvas,
    f: &mut Fonts,
    cache: &mut Cache,
    t: &Theme,
    title: &str,
    rows: &[String],
    back: usize,
    typed: Option<(&str, &str, usize)>,
    osk: Option<&Osk>,
    keys: &[Hint],
) -> (usize, Vec<Rect>) {
    let s = c.scale();
    let mid = c.w as f32 / 2.0;
    let (size, bw) = console_text(c);
    let x = mid - bw / 2.0;
    cache.background(c, t);
    centre(c, f, true, 30.0 * s, mid, 70.0 * s, t.text, title, bw);
    let foot = foot(c);
    hints(c, f, cache, t, mid, foot, s, keys);
    // From the bottom: the keyboard, the field over it, the rows in what is left.
    let unit = (bw / osk::WIDTH).min(64.0 * s);
    let keys_top = foot - 56.0 * s - if osk.is_some() { osk::HEIGHT as f32 * unit } else { 0.0 };
    let (h, line, top) = (56.0 * s, ROW * s, 130.0 * s);
    let y = keys_top - 20.0 * s - h;
    let per = (((y - 20.0 * s - top) / line) as usize + 1).max(1);
    let back = back.min(rows.len().saturating_sub(per));
    let shown = &rows[rows.len().saturating_sub(back + per)..rows.len() - back];
    for (i, r) in shown.iter().enumerate() {
        f.text(c, false, size, x, top + line * i as f32, t.text, r);
    }
    if back > 0 {
        let more = format!("↓ {back}");
        let mw = f.width(false, size, &more);
        f.text(c, false, size, x + bw - mw, 70.0 * s, t.dim, &more);
    }
    if let Some((prompt, text, at)) = typed {
        field(c, f, t, x, y, bw, h, prompt, text, at);
    }
    (per, osk.map(|o| keyboard(c, f, cache, t, o, keys_top, unit)).unwrap_or_default())
}

/// An entry's `lines` to change, as GRUB's editor shows one: the line the caret is in (`at.0`, at char
/// `at.1`) in a field, as many of the others as fit round it; `note` under them, and the keyboard on the
/// screen with `osk`. Returns the keyboard's keys' boxes.
pub fn entry(
    c: &mut Canvas,
    f: &mut Fonts,
    cache: &mut Cache,
    t: &Theme,
    title: &str,
    head: &str,
    lines: &[String],
    at: (usize, usize),
    note: &str,
    osk: Option<&Osk>,
    keys: &[Hint],
) -> Vec<Rect> {
    let s = c.scale();
    let mid = c.w as f32 / 2.0;
    let bw = (1500.0 * s).min(c.w as f32 * 0.9);
    let x = mid - bw / 2.0;
    cache.background(c, t);
    centre(c, f, true, TITLE * s, mid, 80.0 * s, t.text, title, bw);
    centre(c, f, false, 26.0 * s, mid, 128.0 * s, t.dim, head, bw);
    let foot = foot(c);
    hints(c, f, cache, t, mid, foot, s, keys);
    // From the bottom: the keyboard, the note over it, the lines in what is left.
    let unit = (bw / osk::WIDTH).min(64.0 * s);
    let keys_top = foot - 56.0 * s - if osk.is_some() { osk::HEIGHT as f32 * unit } else { 0.0 };
    centre(c, f, false, TEXT * s, mid, keys_top - 28.0 * s, t.dim, note, bw);
    let (h, step, top) = (56.0 * s, 66.0 * s, 170.0 * s);
    let room = (((keys_top - 70.0 * s - top) / step) as usize).max(1);
    let first = at.0.saturating_sub(room - 1).min(lines.len().saturating_sub(room));
    // As the field has its text.
    let (u, size) = (h / 72.0, 34.0 * h / 72.0);
    for (i, l) in lines.iter().enumerate().skip(first).take(room) {
        let y = top + step * (i - first) as f32;
        if i == at.0 {
            field(c, f, t, x, y, bw, h, "", l, at.1);
        } else {
            let l = f.fit(false, size, l, bw - 60.0 * u);
            f.text(c, false, size, x + 32.0 * u, y + h / 2.0 + 12.0 * u, t.dim, &l);
        }
    }
    osk.map(|o| keyboard(c, f, cache, t, o, keys_top, unit)).unwrap_or_default()
}

/// What is being typed (a passphrase as dots), and a keyboard on the screen
/// with `osk`; with `typed` None, `label` and `note` alone. `keys`
/// along the bottom. Returns the keyboard's keys' boxes.
pub fn prompt(
    c: &mut Canvas,
    f: &mut Fonts,
    cache: &mut Cache,
    t: &Theme,
    title: &str,
    label: &str,
    typed: Option<(&str, usize)>,
    note: &str,
    osk: Option<&Osk>,
    keys: &[Hint],
) -> Vec<Rect> {
    let s = c.scale();
    let (w, mid) = (c.w as f32, c.w as f32 / 2.0);
    let bw = (900.0 * s).min(w * 0.9);
    // Room for the keyboard under it.
    let top = if osk.is_some() { 200.0 } else { 330.0 } * s;
    cache.background(c, t);
    centre(c, f, true, TITLE * s, mid, top, t.text, title, bw);
    centre(c, f, false, 28.0 * s, mid, top + 70.0 * s, t.text, label, bw);
    hints(c, f, cache, t, mid, foot(c), s, keys);
    let Some((typed, at)) = typed else {
        for (i, l) in note.lines().enumerate() {
            centre(c, f, false, TEXT * s, mid, top + (130.0 + 36.0 * i as f32) * s, t.dim, l, bw);
        }
        return vec![];
    };
    let (y, h) = (top + 110.0 * s, 72.0 * s);
    field(c, f, t, mid - bw / 2.0, y, bw, h, "", typed, at);
    centre(c, f, false, TEXT * s, mid, y + h + 68.0 * s, t.dim, note, bw);
    let Some(osk) = osk else { return vec![] };
    keyboard(c, f, cache, t, osk, y + h + 120.0 * s, (bw / osk::WIDTH).min(80.0 * s))
}

/// The keyboard on the screen, its top at `y0`, a key `unit` wide. Returns its keys' boxes.
fn keyboard(c: &mut Canvas, f: &mut Fonts, cache: &mut Cache, t: &Theme, osk: &Osk, y0: f32, unit: f32) -> Vec<Rect> {
    let s = c.scale();
    let (x0, kh, gap) = (c.w as f32 / 2.0 - unit * osk::WIDTH / 2.0, unit * 0.86, unit * 0.12);
    let here = osk.at();
    osk.caps()
        .iter()
        .map(|k| {
            let (kx, ky, kw) = (x0 + k.x * unit + gap / 2.0, y0 + k.row as f32 * unit, k.w * unit - gap);
            let on = k.row == here.row && k.x == here.x;
            let lit = k.label == "Shift" && osk.shift;
            let alpha =
                if on { (t.selection_alpha * 3.0).min(1.0) } else { t.selection_alpha * if lit { 2.0 } else { 0.8 } };
            c.rounded(kx, ky, kw, kh, 10.0 * s, t.selection, alpha);
            if on {
                c.outline(kx, ky, kw, kh, 10.0 * s, 2.5 * s, t.text, 0.9);
            }
            let size = if k.label.chars().count() > 1 { 22.0 } else { 30.0 } * s;
            // The wide keys show their pad button too.
            let pad = match k.press {
                osk::Press::Shift => "l2",
                osk::Press::Char(' ') => "north",
                osk::Press::Delete => "west",
                osk::Press::Done => "r2|start",
                osk::Press::Char(_) => "",
            };
            let pad = &named(cache.pad.as_ref(), pad);
            let (lw, gw) = (f.width(on, size, &k.label), button_glyph(None, f, cache, pad, 0.0, 0.0, kh * 0.45, t.dim));
            let lx = kx + (kw - lw - if gw > 0.0 { gw + 10.0 * s } else { 0.0 }) / 2.0;
            f.text(c, on, size, lx, ky + kh / 2.0 + size * 0.36, t.text, &k.label);
            button_glyph(Some(c), f, cache, pad, lx + lw + 10.0 * s, ky + kh / 2.0, kh * 0.45, t.dim);
            Rect { x: kx, y: ky, w: kw, h: kh }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use psboot_core::icon::Look;
    use std::io::Write;

    #[test]
    fn rows() {
        let l = layout(1920.0, 150.0, 12, 80.0, 900.0, 11);
        let ys: Vec<f32> = l.cells.iter().flatten().map(|c| c.y).collect();
        assert_eq!(ys.len(), 12);
        assert!(ys.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(l.step(0, true), l.cells.iter().position(|c| c.unwrap().y > ys[0]).unwrap());
        let many = layout(1920.0, 150.0, 80, 80.0, 900.0, 79);
        assert!(many.cells[79].is_some() && many.cells[0].is_none());
    }

    #[test]
    fn buttons() {
        let (mut c, mut f, mut cache) = (Canvas::new(200, 60), Fonts::new(), Cache::default());
        // Measured and drawn frame after frame, a shape is made once.
        for _ in 0..3 {
            assert_eq!(button_glyph(None, &mut f, &mut cache, "cross", 0.0, 0.0, 30.0, 0xffffff), 30.0);
            assert_eq!(button_glyph(Some(&mut c), &mut f, &mut cache, "cross", 4.0, 30.0, 30.0, 0xffffff), 30.0);
        }
        assert_eq!(cache.buttons.len(), 1);
        assert_eq!(c.px.iter().any(|&p| p != 0), cfg!(feature = "svg"));
        // Another size or colour is another picture; a name on a pill is none.
        button_glyph(Some(&mut c), &mut f, &mut cache, "cross", 50.0, 30.0, 20.0, 0xffffff);
        button_glyph(Some(&mut c), &mut f, &mut cache, "cross", 90.0, 30.0, 20.0, 0xa3a9b3);
        assert!(button_glyph(Some(&mut c), &mut f, &mut cache, "L1", 130.0, 30.0, 30.0, 0xffffff) > 30.0);
        assert_eq!(cache.buttons.len(), 3);
    }

    #[test]
    fn caret() {
        let mut f = Fonts::new();
        let s = "root=UUID=1234 rw quiet splash ostree=/ostree/boot.1/default/0 amdgpu.dc=1 console=tty0";
        assert_eq!(window(&mut f, 30.0, "short", 2, 900.0), ("short".into(), 2));
        for at in [0, 40, 60, s.len()] {
            let (shown, i) = window(&mut f, 30.0, s, at, 400.0);
            assert!(f.width(true, 30.0, &shown) <= 400.0, "{shown}");
            let (cut, edge) = (shown.starts_with('…'), usize::from(shown.starts_with('…')));
            assert_eq!(shown.chars().skip(edge).take(i - edge).collect::<String>(), s[at - (i - edge)..at]);
            assert_eq!(cut, at > 0);
        }
    }

    /// PSBOOT_UI_PPM=<file> keeps the menu's picture, to look at, and the others' beside it (<file>.console);
    /// PSBOOT_UI_THEME=<dir> draws them in that theme.
    fn keep(c: &Canvas, name: &str) {
        if let Some(mut p) = std::env::var_os("PSBOOT_UI_PPM") {
            p.push(name);
            let mut out = std::fs::File::create(p).unwrap();
            writeln!(out, "P6 {} {} 255", c.w, c.h).unwrap();
            let rgb: Vec<u8> = c.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
            out.write_all(&rgb).unwrap();
        }
    }

    fn theme() -> Theme {
        match std::env::var_os("PSBOOT_UI_THEME").filter(|d| !d.is_empty()) {
            Some(d) => {
                let d = std::path::Path::new(&d);
                Theme::from_dir(&std::fs::read_to_string(d.join("theme.toml")).unwrap(), d)
            }
            None => Theme::default(),
        }
    }

    #[test]
    fn console_picture() {
        let (mut c, mut f, mut cache, t) = (Canvas::new(1920, 1080), Fonts::new(), Cache::default(), theme());
        let mut said = super::rows(
            &c,
            &mut f,
            "psboot> ls\n/dev/vda1: ext4 LABEL=kroot UUID=11111111-2222-3333-4444-555555555555\n",
        );
        said.extend(super::rows(&c, &mut f, &"a long line of what a command wrote, to wrap; ".repeat(8)));
        let (_, width) = console_text(&c);
        assert!(said.len() > 3 && said.iter().all(|r| f.width(false, 24.0, r) <= width));
        said.extend((0..40).map(|i| format!("row {i}")));
        let typed = Some(("psboot> ", "linux /boot/vmlinuz-6.17 root=UUID=1234 rw", 12));
        let osk = Osk::default();
        // Fewer rows over the keyboard, each of its keys a box; the last rows unless it is scrolled back.
        let (all, none) = console(&mut c, &mut f, &mut cache, &t, "psboot", &said, 0, typed, None, CONSOLE);
        let (per, keys) = console(&mut c, &mut f, &mut cache, &t, "psboot", &said, 7, typed, Some(&osk), CONSOLE);
        assert!(per > 3 && per < all && none.is_empty());
        assert_eq!(keys.len(), osk.caps().len());
        keep(&c, ".console");
        // More rows back than there are.
        console(&mut c, &mut f, &mut cache, &t, "psboot", &said[..2], 9, None, None, CONSOLE);
    }

    #[test]
    fn entry_picture() {
        let (mut c, mut f, mut cache, t) = (Canvas::new(1920, 1080), Fonts::new(), Cache::default(), theme());
        let mut lines = vec![
            format!("linux /boot/vmlinuz-6.17.9 root=UUID=1234 rw quiet {}", "console=tty0 ".repeat(12)),
            "initrd /boot/initramfs-6.17.9.img".to_string(),
        ];
        let (osk, keys) = (Osk::default(), entry_keys(true));
        assert_eq!((keys.len(), entry_keys(false).len()), (6, 5));
        let none = entry(&mut c, &mut f, &mut cache, &t, "psboot", "Fedora Linux 43", &lines, (1, 6), "", None, &keys);
        assert!(none.is_empty());
        // More lines than fit over the keyboard, the caret in the last one.
        lines.extend((0..20).map(|i| format!("line {i}")));
        let note = "For this boot only";
        let boxes = entry(
            &mut c,
            &mut f,
            &mut cache,
            &t,
            "psboot",
            "Fedora Linux 43",
            &lines,
            (21, 3),
            note,
            Some(&osk),
            &keys,
        );
        assert_eq!(boxes.len(), osk.caps().len());
        entry(
            &mut c,
            &mut f,
            &mut cache,
            &t,
            "psboot",
            "Fedora Linux 43",
            &lines[..2],
            (0, 40),
            note,
            Some(&osk),
            &keys,
        );
        keep(&c, ".entry");
    }

    #[test]
    fn picture() {
        let mut c = Canvas::new(1920, 1080);
        let mut f = Fonts::new();
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
            <circle cx="32" cy="32" r="30" fill="#8a2be2"/><path d="M20 18h16a10 10 0 0 1 0 20H26v8h-6z" fill="#fff"/></svg>"##;
        let png = crate::icons::tests::png_file(256, 256, [0x3c, 0x6e, 0xb4]);
        let look = |name: &str, color, icon: Option<&[u8]>| Look {
            name: name.into(),
            color,
            icon: icon.map(Into::into),
            ..Default::default()
        };
        let items: Vec<Item> = [
            ("Bazzite 43.20261201.0 (ostree:0)", "USB drive", look("Bazzite", Some(0x8a2be2), Some(&svg[..]))),
            ("Bazzite 43.20261128.0 (ostree:1)", "USB drive", look("Bazzite", Some(0x8a2be2), Some(&svg[..]))),
            ("Fedora Linux 43 (ostree:0)", "SSD", look("Fedora Linux", None, Some(&png))),
            ("Arch Linux", "SSD", look("Arch Linux", Some(0x1793d1), None)),
            ("Fedora Linux 43", "Network", Look::system("network", "Network", 0x2f7d6d)),
        ]
        .into_iter()
        .map(|(t, r, look)| Item {
            title: t.into(),
            root: r.into(),
            look,
            edit: true,
            warn: r == "Network",
            ..Default::default()
        })
        .chain([("Wi-Fi", "wifi"), ("Bluetooth", "bluetooth"), ("Power", "power")].map(|(t, id)| Item {
            title: t.into(),
            root: "Not connected".into(),
            look: Look::system(id, t, 0x2463b5),
            tool: true,
            off: id == "wifi",
            ..Default::default()
        }))
        .collect();
        let notes =
            ["Bluetooth: connected to DualSense Wireless Controller".to_string(), "Network: eth0: 192.168.7.20".into()];
        let (t, mut cache) = (theme(), Cache::default());
        let l = frame(&mut c, &mut f, &mut cache, &t, "ps5-bootc", &items, 1, Some((5, 8)), &notes, false);
        let Rect { x, y, w, h } = l.cells[1].unwrap();
        assert_eq!(l.hit(x + w / 2.0, y + h / 2.0), Some(1));
        assert_eq!(l.hit(1.0, 1.0), None);
        assert_eq!((l.step(1, true), l.step(1, false)), (2, 5));
        c.arrow(x + w / 2.0, y + h / 2.0, 1.6);
        keep(&c, "");
        let why = "Nothing checks what comes from tftp://192.168.7.1:\nanyone on this network can have put it there.";
        prompt(&mut c, &mut f, &mut cache, &t, "ps5-bootc", "Boot Fedora Linux 43?", None, why, None, CONFIRM);
        keep(&c, ".confirm");
    }
}
