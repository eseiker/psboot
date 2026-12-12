//! Where the menu goes: a picture on the framebuffer or through KMS, else text on a terminal.
use crate::bind::{self, Act, Shown};
use crate::input::Key;
use crate::menu::Item;
use crate::osk::Osk;
use crate::pointer::Cursor;
use crate::turn::Turn;
use crate::{CONSOLE, QUIET, TTY, connected, fb, gfx, kms, line, look, pad, quiet, theme};
use psboot_core::{log, option};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::ops::{Deref, DerefMut};
use std::os::fd::AsRawFd;
use std::sync::atomic::Ordering;

const KDFONTOP: libc::Ioctl = 0x4b72;
/// The pointer's size, at [`gfx::LINES`].
const ARROW: f32 = 1.6;

#[repr(C)]
struct FontOp {
    op: u32,
    flags: u32,
    width: u32,
    height: u32,
    charcount: u32,
    data: *const u8,
}

/// A font that reads on a TV, when the kernel has it.
fn big_font(tty: &File) {
    let op = FontOp { op: 2, flags: 0, width: 0, height: 0, charcount: 0, data: c"TER16x32".as_ptr().cast() };
    unsafe { libc::ioctl(tty.as_raw_fd(), KDFONTOP, &op) };
}

pub(crate) fn size(tty: &File) -> (usize, usize) {
    let mut w: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut w) } != 0 || w.ws_row == 0 {
        return (25, 80);
    }
    (w.ws_row as usize, w.ws_col as usize)
}

/// A key, and the pad's button of `on` when it has one.
pub(crate) fn or(pad: Option<&pad::Profile>, key: &str, on: &[u16]) -> String {
    match bind::name(pad, on) {
        "" => key.to_string(),
        n => format!("{key} or {n}"),
    }
}

fn draw(
    tty: &mut File,
    pad: Option<&pad::Profile>,
    title: &str,
    items: &[Item],
    sel: usize,
    left: Option<u64>,
    notes: &[String],
    back: bool,
) {
    let (rows, cols) = size(tty);
    let w = cols.saturating_sub(4).max(20);
    let room = rows.saturating_sub(10 + notes.len()).max(1);
    let top = sel.saturating_sub(room - 1).min(items.len().saturating_sub(room));
    let fit = |s: &str, n: usize| safe(s).chars().filter(|&c| c != '\n').take(n).collect::<String>();
    let mut s = format!("\x1b[H\x1b[?25l\n  {}\x1b[K\n\x1b[K\n", fit(title, cols));
    let rw = items.iter().map(|i| i.root.chars().count()).max().unwrap_or(0).min(w / 3);
    for (i, it) in items.iter().enumerate().skip(top).take(room) {
        let title = if it.warn { format!("! {}", it.title) } else { it.title.clone() };
        let line = format!(" {:<tw$}  {:>rw$} ", fit(&title, w - rw - 4), fit(&it.root, rw), tw = w - rw - 4);
        let mark = if i == sel { "\x1b[7m" } else { "" };
        s += &format!("  {mark}{line}\x1b[0m\x1b[K\n");
    }
    s += "\x1b[K\n";
    let or = |key: &str, act| or(pad, key, bind::MENU.on(act));
    let edit = items.get(sel).is_some_and(|i| i.edit).then(|| format!("   {}: edit", or("e", Key::Edit)));
    let (enter, edit) = (or("Enter", Key::Boot), edit.unwrap_or_default());
    let keys = if back {
        format!("Arrows: choose   {enter}: pick{edit}   {}: back", or("Esc", Key::Back))
    } else {
        format!("Arrows: choose   {enter}: boot{edit}   {}: commands", or("c", Key::Shell))
    };
    s += &fit(&format!("  {keys}"), cols);
    s += "\x1b[K\n\x1b[K\n";
    if let Some(l) = left {
        s += &format!("  Booting the highlighted entry in {l} s.");
    }
    s += "\x1b[K\n\x1b[K\n";
    for n in notes {
        s += &format!("  {}\x1b[K\n", fit(n, cols.saturating_sub(4)));
    }
    s += "\x1b[J";
    let _ = tty.write_all(s.as_bytes());
}

/// A picture's way to the screen.
enum Pixels {
    Fb(fb::Fb),
    Kms(kms::Kms),
}

impl Pixels {
    fn open(how: &str, tty: &File) -> io::Result<Pixels> {
        match how {
            "fb" => fb::Fb::open(tty).map(Pixels::Fb),
            _ => kms::Kms::open().map(Pixels::Kms),
        }
    }

    fn size(&self) -> (usize, usize) {
        match self {
            Pixels::Fb(f) => (f.w, f.h),
            Pixels::Kms(k) => (k.w, k.h),
        }
    }

    /// How the kernel says a picture is turned for the panel.
    fn panel(&self) -> Turn {
        match self {
            Pixels::Fb(_) => kms::panel(),
            Pixels::Kms(k) => k.turn,
        }
    }

    /// The parts `areas` of `c` to the screen.
    fn show(&mut self, c: &gfx::Canvas, turn: Turn, areas: &[gfx::Area]) {
        match self {
            Pixels::Fb(f) => areas.iter().for_each(|&a| f.show(c, turn, a)),
            Pixels::Kms(k) => k.show(c, turn, areas),
        }
    }
}

pub(crate) struct Pic {
    px: Pixels,
    /// The picture is upright; the screen has it turned.
    turn: Turn,
    c: gfx::Canvas,
    /// Where the cursor is drawn, and the picture under it.
    under: Option<(gfx::Area, Vec<u32>)>,
    f: gfx::Fonts,
    cache: look::Cache,
    theme: theme::Theme,
    layout: look::Layout,
    /// The keyboard's keys on the screen.
    pub(crate) keys: Vec<gfx::Rect>,
}

/// Where the menu goes: a picture on /dev/fb0, else through KMS, else text
/// on the console; psboot.ui=kms tries KMS first, psboot.ui=fb fb0 first, psboot.ui=text only text.
/// The picture is turned as psboot.rotate= says, else as the kernel has the panel.
pub(crate) struct Out {
    tty: File,
    pub(crate) pic: Option<Pic>,
    /// The pad whose buttons the hints name.
    pad: Option<pad::Profile>,
}

impl Out {
    pub(crate) fn open(tty: File) -> Out {
        crate::logo::stop();
        let ui = option("ui");
        let order: &[&str] = match ui.as_deref() {
            Some("text") => &[],
            Some("kms") => &["kms", "fb"],
            Some("fb") => &["fb", "kms"],
            _ => match fb::copied() {
                // The kernel takes what is written to such an fb0 to the screen only every 50 ms.
                Some(name) => {
                    log!("fb0 is {name}'s copy: KMS first");
                    &["kms", "fb"]
                }
                None => &["fb", "kms"],
            },
        };
        for how in order {
            match Pixels::open(how, &tty) {
                Ok(p) => {
                    log!("menu through {how}");
                    let turn = Turn::wanted().unwrap_or_else(|| p.panel());
                    let (w, h) = p.size();
                    let (w, h) = turn.size(w, h);
                    let theme = theme::Theme::load();
                    let pic = Pic {
                        px: p,
                        turn,
                        c: gfx::Canvas::new(w, h),
                        under: None,
                        f: gfx::Fonts::with(theme.fonts.as_ref()),
                        cache: Default::default(),
                        theme,
                        layout: Default::default(),
                        keys: vec![],
                    };
                    return Out { tty, pic: Some(pic), pad: None };
                }
                Err(e) => log!("no {how} menu: {e}"),
            }
        }
        big_font(&tty);
        Out::text(tty)
    }

    /// A picture when `screen`, else text.
    pub(crate) fn new(tty: File, screen: bool) -> Out {
        if screen { Out::open(tty) } else { Out::text(tty) }
    }

    pub(crate) fn text(mut tty: File) -> Out {
        crate::logo::stop();
        let _ = tty.write_all(b"\x1b[2J");
        Out { tty, pic: None, pad: None }
    }

    /// The pad there is now; true when it is another than before, for the hints to be drawn again.
    pub(crate) fn pad(&mut self, pad: Option<&pad::Profile>) -> bool {
        if self.pad.as_ref() == pad {
            return false;
        }
        self.pad = pad.cloned();
        if let Some(p) = &mut self.pic {
            p.cache.pad = self.pad.clone();
        }
        true
    }

    pub(crate) fn cursor(&self) -> Cursor {
        self.pic.as_ref().map_or(Cursor::new(0, 0), |p| Cursor::new(p.c.w, p.c.h).turned(p.turn))
    }

    /// `left`: the countdown's seconds, and how much of it, of 1; `back`: Esc goes back.
    pub(crate) fn draw(
        &mut self,
        title: &str,
        items: &[Item],
        sel: usize,
        left: Option<(u64, f32)>,
        notes: &[String],
        back: bool,
        cur: &Cursor,
    ) {
        match &mut self.pic {
            Some(p) => {
                let (c, f, cache, t) = (&mut p.c, &mut p.f, &mut p.cache, &p.theme);
                p.layout = look::frame(c, f, cache, t, title, items, sel, left.map(|l| l.1), notes, back);
                self.fresh(cur);
            }
            None => draw(&mut self.tty, self.pad.as_ref(), title, items, sel, left.map(|l| l.0), notes, back),
        }
    }

    /// The countdown's ring alone with `left` of it, between the seconds; false: no picture has one.
    pub(crate) fn ring(&mut self, left: f32, cur: &Cursor) -> bool {
        let Some(p) = &mut self.pic else { return false };
        let Some(ring) = &p.layout.ring else { return false };
        let was = p.under.take().map(|(a, px)| {
            p.c.restore(a, &px);
            a
        });
        let a = look::ring(&mut p.c, &p.theme, ring, left);
        p.under = cur.shown.then(|| p.c.arrow(cur.x, cur.y, ARROW * p.c.scale()));
        let areas: Vec<_> = was.into_iter().chain([a]).chain(p.under.as_ref().map(|u| u.0)).collect();
        p.px.show(&p.c, p.turn, &areas);
        true
    }

    /// The picture was drawn again: all of it to the screen, the cursor on it.
    fn fresh(&mut self, cur: &Cursor) {
        if let Some(p) = &mut self.pic {
            p.under = cur.shown.then(|| p.c.arrow(cur.x, cur.y, ARROW * p.c.scale()));
            p.px.show(&p.c, p.turn, &[p.c.all()]);
        }
    }

    /// The cursor moved: where it was and where it is now go to the screen.
    pub(crate) fn point(&mut self, cur: &Cursor) {
        if let Some(p) = &mut self.pic {
            let was = p.under.take().map(|(a, px)| {
                p.c.restore(a, &px);
                a
            });
            p.under = cur.shown.then(|| p.c.arrow(cur.x, cur.y, ARROW * p.c.scale()));
            let areas: Vec<_> = was.into_iter().chain(p.under.as_ref().map(|u| u.0)).collect();
            p.px.show(&p.c, p.turn, &areas);
        }
    }

    pub(crate) fn hit(&self, cur: &Cursor) -> Option<usize> {
        self.pic.as_ref().and_then(|p| p.layout.hit(cur.x, cur.y))
    }

    /// The entry above or below in the picture; the one before or after in the list.
    pub(crate) fn step(&self, sel: usize, n: usize, down: bool) -> usize {
        match &self.pic {
            Some(p) => p.layout.step(sel, down),
            None if down => (sel + 1).min(n.saturating_sub(1)),
            None => sel.saturating_sub(1),
        }
    }

    /// `typed`: what to show of the text so far and where the caret is; None: no field, a message only.
    pub(crate) fn prompt(
        &mut self,
        title: &str,
        label: &str,
        typed: Option<(&str, usize)>,
        note: &str,
        osk: Option<&Osk>,
        cur: &Cursor,
        keys: &[Shown],
    ) {
        match &mut self.pic {
            Some(p) => {
                p.keys = look::prompt(&mut p.c, &mut p.f, &mut p.cache, &p.theme, title, label, typed, note, osk, keys);
                self.fresh(cur);
            }
            None => {
                let (t, at) = typed.unwrap_or_default();
                let typed = caret(t, at, size(&self.tty).1.saturating_sub(4));
                let (title, label, note) = (safe(title), safe(label), safe(note));
                let s = format!("\x1b[H\x1b[J\n  {title}\n\n  {label}\n\n  {typed}\n\n  {note}\n").replace('•', "*");
                let _ = self.tty.write_all(s.as_bytes());
            }
        }
    }

    /// An entry's `lines` to change, the caret in line `at.0` at char `at.1`; `shell`: the command line is
    /// a key away.
    pub(crate) fn entry(
        &mut self,
        title: &str,
        head: &str,
        lines: &[String],
        at: (usize, usize),
        note: &str,
        osk: Option<&Osk>,
        cur: &Cursor,
        shell: bool,
    ) {
        match &mut self.pic {
            Some(p) => {
                let (c, f, cache, t) = (&mut p.c, &mut p.f, &mut p.cache, &p.theme);
                let keys = bind::ENTRY.screen.hints(if shell { bind::SHELL } else { 0 });
                p.keys = look::entry(c, f, cache, t, title, head, lines, at, note, osk, &keys);
                self.fresh(cur);
            }
            None => {
                let (rows, cols) = size(&self.tty);
                let (w, room) = (cols.saturating_sub(4), rows.saturating_sub(10).max(1));
                let first = at.0.saturating_sub(room - 1).min(lines.len().saturating_sub(room));
                let mut s = format!("\x1b[H\x1b[?25l\n  {}: {}\x1b[K\n\x1b[K\n", safe(title), safe(head));
                for (i, l) in lines.iter().enumerate().skip(first).take(room) {
                    let l = if i == at.0 { caret(l, at.1, w) } else { line::window(&safe(l), 0, w).0 };
                    s += &format!("  {l}\x1b[K\n");
                }
                let or = |key, act| or(self.pad.as_ref(), key, bind::ENTRY.screen.on(act));
                let (boot, back) = (or("Ctrl-x", Act::Done), or("Esc", Act::Line(line::Key::Esc)));
                let commands = if shell { "   Ctrl-c: commands" } else { "" };
                let keys = format!("Up, Down: line   {boot}: boot{commands}   {back}: discard");
                let fit = |s: &str| safe(s).chars().take(w).collect::<String>();
                s += &format!("\x1b[K\n  {}\x1b[K\n\x1b[K\n  {}\x1b[K\n\x1b[J", fit(&keys), fit(note));
                let _ = self.tty.write_all(s.as_bytes());
            }
        }
    }

    /// `text` in rows as wide as the console's.
    pub(crate) fn rows(&mut self, text: &str) -> Vec<String> {
        match &mut self.pic {
            Some(p) => look::rows(&p.c, &mut p.f, text),
            None => {
                let w = size(&self.tty).1.saturating_sub(4).max(20);
                let row = |l: &str| -> Vec<String> {
                    let cs: Vec<char> = l.replace('\t', "    ").chars().filter(|c| !c.is_control()).collect();
                    if cs.is_empty() { vec![String::new()] } else { cs.chunks(w).map(|c| c.iter().collect()).collect() }
                };
                text.lines().flat_map(row).collect()
            }
        }
    }

    /// The command line: `rows`, the last one shown `back` rows from the end, and under them the line being
    /// typed (its prompt, the text, the caret), none while a command runs. Returns the rows a page holds.
    pub(crate) fn console(
        &mut self,
        title: &str,
        rows: &[String],
        back: usize,
        typed: Option<(&str, &str, usize)>,
        osk: Option<&Osk>,
        cur: &Cursor,
    ) -> usize {
        match &mut self.pic {
            Some(p) => {
                let (c, f, cache, t) = (&mut p.c, &mut p.f, &mut p.cache, &p.theme);
                let (per, keys) =
                    look::console(c, f, cache, t, title, rows, back, typed, osk, &bind::CONSOLE.screen.hints(0));
                p.keys = keys;
                self.fresh(cur);
                per
            }
            None => {
                let (n, cols) = size(&self.tty);
                let per = n.saturating_sub(6).max(1);
                let back = back.min(rows.len().saturating_sub(per));
                let mut s = format!("\x1b[H\x1b[?25l\n  {}\x1b[K\n\x1b[K\n", safe(title));
                for r in &rows[rows.len().saturating_sub(back + per)..rows.len() - back] {
                    s += &format!("  {}\x1b[K\n", safe(r));
                }
                if let Some((prompt, text, at)) = typed {
                    let room = cols.saturating_sub(4 + prompt.chars().count());
                    s += &format!("  {}{}\x1b[K\n", safe(prompt), caret(text, at, room));
                }
                s += "\x1b[J";
                let _ = self.tty.write_all(s.as_bytes());
                per
            }
        }
    }

    /// Text to read, from row `first`; the first row shown and the rows a page holds.
    pub(crate) fn page(&mut self, title: &str, head: &str, text: &str, first: usize) -> (usize, usize) {
        match &mut self.pic {
            Some(p) => {
                let keys = bind::READ.hints(0);
                let r = look::page(&mut p.c, &mut p.f, &mut p.cache, &p.theme, title, head, text, first, &keys);
                self.fresh(&Cursor::new(0, 0));
                r
            }
            None => {
                let (rows, _) = size(&self.tty);
                let per = rows.saturating_sub(6).max(1);
                let lines: Vec<&str> = text.lines().collect();
                let first = first.min(lines.len().saturating_sub(per));
                let row = |l: &&str| format!("  {}\n", safe(&l.replace('\t', "    ")));
                let shown = lines.iter().skip(first).take(per).map(row).collect::<String>();
                let s = format!("\x1b[H\x1b[J\n  {}: {}\n\n{shown}", safe(title), safe(head));
                let _ = self.tty.write_all(s.as_bytes());
                (first, per)
            }
        }
    }

    /// The console back, empty.
    pub(crate) fn done(&mut self) {
        self.pic = None;
        let _ = self.tty.write_all(b"\x1b[2J\x1b[H\x1b[?25h");
    }
}

/// The terminal for a menu or editor that may be text on the serial console, and whether there is a screen. A
/// screen without virtual terminals (unkernel's) has the console only.
pub(crate) fn menu_tty() -> Option<(File, bool)> {
    let screen = connected();
    let open = |p| OpenOptions::new().write(true).open(p);
    let tty = if screen { open(TTY).or_else(|_| open(CONSOLE)) } else { open(CONSOLE) };
    Some((tty.ok()?, screen))
}

/// The screen for one thing shown on it, the kernel's messages quiet meanwhile; dropped, the console is back
/// and they are as before.
pub(crate) struct OnScreen {
    out: Out,
    was: bool,
}

impl OnScreen {
    /// None without a screen.
    pub(crate) fn open() -> Option<OnScreen> {
        if !connected() {
            return None;
        }
        let tty = OpenOptions::new().write(true).open(TTY).ok()?;
        let was = QUIET.load(Ordering::Relaxed);
        quiet(true);
        Some(OnScreen { out: Out::open(tty), was })
    }
}

impl Deref for OnScreen {
    type Target = Out;

    fn deref(&self) -> &Out {
        &self.out
    }
}

impl DerefMut for OnScreen {
    fn deref_mut(&mut self) -> &mut Out {
        &mut self.out
    }
}

impl Drop for OnScreen {
    fn drop(&mut self) {
        self.out.done();
        quiet(self.was);
    }
}

/// `s` for a terminal, which would act on a control character (ESC above all): each is a `?`, but line breaks
/// and tabs (a space).
pub(crate) fn safe(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' => '\n',
            '\t' => ' ',
            c if c.is_control() => '?',
            c => c,
        })
        .collect()
}

fn byte(s: &str, at: usize) -> usize {
    s.char_indices().nth(at).map_or(s.len(), |(b, _)| b)
}

/// A line being typed, for a terminal: as much as `width` columns hold, the char at the caret in reverse.
fn caret(text: &str, at: usize, width: usize) -> String {
    let (shown, at) = line::window(&safe(text), at, width);
    let (before, after) = shown.split_at(byte(&shown, at));
    let mut after = after.chars();
    format!("{before}\x1b[7m{}\x1b[0m{}", after.next().unwrap_or(' '), after.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_text() {
        assert_eq!(safe("a\x1b[2Jb\tc\u{9b}d\n"), "a?[2Jb c?d\n");
        assert_eq!(caret("x\x1by", 1, 80), "x\x1b[7m?\x1b[0my");
    }
}
