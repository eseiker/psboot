//! The boot menu: icons on the framebuffer or through KMS, else text on the
//! console; input from evdev (keyboards, game pads by cable or Bluetooth,
//! mice, touchpads).
#![allow(clippy::too_many_arguments)]
use osk::{Osk, Press};
use pointer::{Act, Cursor};
pub use psboot_core::icon::Look;
use psboot_core::{log, option};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle, sleep};
use std::time::{Duration, Instant};

mod fb;
mod gfx;
mod icons;
mod kms;
mod look;
mod osk;
pub mod pad;
mod pointer;
pub mod theme;

const TTY: &str = "/dev/tty0";
const KDFONTOP: libc::Ioctl = 0x4b72;
const EVIOCGRAB: libc::Ioctl = 0x4004_4590;

#[derive(Clone, Default)]
pub struct Item {
    pub title: String,
    pub root: String,
    pub look: Look,
    /// One of [`choose`]'s small icons in the corner.
    pub tool: bool,
    /// Grey: not connected.
    pub off: bool,
    /// Triangle or E returns [`Choice::Edit`] for it.
    pub edit: bool,
}

pub enum Choice {
    Boot(usize),
    /// One of the small icons in the corner.
    Tool(usize),
    Shell,
    /// Esc, or a pad's button for it, when [`choose`] was asked to go back.
    Back,
    /// An entry's options, to change before it boots.
    Edit(usize),
}

/// The menu's modules, loading in the background.
pub struct Screen(Option<JoinHandle<bool>>, bool);

/// `load` loads the screen's and the input's drivers; it returns the ones that failed.
pub fn start(load: impl FnOnce() -> Vec<String> + Send + 'static) -> Screen {
    // Kernel messages would write over the menu.
    quiet(true);
    Screen(
        Some(thread::spawn(move || {
            for m in load() {
                log!("could not load {m}");
            }
            (0..50).any(|_| {
                connected() || {
                    sleep(Duration::from_millis(100));
                    false
                }
            })
        })),
        false,
    )
}

impl Screen {
    /// Whether a TV shows the console, or it is a serial port.
    pub fn up(&mut self) -> bool {
        if let Some(t) = self.0.take() {
            self.1 = t.join().unwrap_or(false);
            if !self.1 && serial() {
                log!("no screen; the boot menu on the serial console");
                self.1 = true;
            } else if !self.1 {
                quiet(false);
                log!("no screen; no boot menu");
            }
        }
        self.1
    }
}

/// /dev/console is a serial port: the last console= is no virtual terminal.
fn serial() -> bool {
    let active = fs::read_to_string("/sys/class/tty/console/active").unwrap_or_default();
    active
        .split_whitespace()
        .last()
        .is_some_and(|c| !c.strip_prefix("tty").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
}

static QUIET: AtomicBool = AtomicBool::new(false);

pub fn quiet(on: bool) {
    if QUIET.swap(on, Ordering::Relaxed) != on {
        let _ = fs::write("/proc/sys/kernel/printk", if on { "1" } else { "7" });
    }
}

fn connected() -> bool {
    // A console on a framebuffer; a kernel without FB_DEVICE has no /proc/fb.
    let fb = fs::read_to_string("/proc/fb");
    let drm: Vec<_> = fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().map(|c| c.path()).collect();
    if drm.iter().any(|c| fs::read_to_string(c.join("status")).is_ok_and(|s| s.trim() == "connected")) {
        return fb.map_or(true, |s| !s.trim().is_empty());
    }
    // No DRM, and a framebuffer of a driver's own, not the firmware's a DRM
    // driver will take over (a browser's: unkernel's kwfb).
    let firmware = ["EFI VGA", "VESA VGA", "simple"];
    !drm.iter().any(|c| c.join("dev").exists())
        && fb.is_ok_and(|s| s.lines().any(|l| l.split_once(' ').is_some_and(|(_, n)| !firmware.contains(&n.trim()))))
}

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

fn size(tty: &File) -> (usize, usize) {
    let mut w: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut w) } != 0 || w.ws_row == 0 {
        return (25, 80);
    }
    (w.ws_row as usize, w.ws_col as usize)
}

#[derive(Debug, PartialEq)]
enum Key {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
    Boot,
    Shell,
    Back,
    Edit,
    Other,
}

/// Linux input event codes.
fn key(kind: u16, code: u16, value: i32) -> Option<Key> {
    match (kind, code, value) {
        // EV_ABS ABS_HAT0X and Y: a pad's d-pad.
        (3, 0x11, -1) => Some(Key::Up),
        (3, 0x11, 1) => Some(Key::Down),
        (3, 0x10, -1) => Some(Key::Left),
        (3, 0x10, 1) => Some(Key::Right),
        // Mouse buttons click where the cursor is.
        (1, 0x110..=0x117, _) => None,
        // EV_KEY, pressed or repeated.
        (1, _, 1 | 2) => Some(match code {
            103 | 0x220 => Key::Up,
            108 | 0x221 => Key::Down,
            105 | 0x222 => Key::Left,
            106 | 0x223 => Key::Right,
            102 | 104 => Key::First,
            107 | 109 => Key::Last,
            // Enter, keypad Enter.
            28 | 96 | pad::SOUTH | pad::START => Key::Boot,
            // C.
            46 | pad::WEST => Key::Shell,
            // E.
            18 | pad::NORTH => Key::Edit,
            // Esc, Back.
            1 | 158 | pad::EAST => Key::Back,
            _ => Key::Other,
        }),
        _ => None,
    }
}

/// What a key types on a US keyboard.
fn typed(code: u16, shift: bool) -> Option<char> {
    let rows: [(u16, &str, &str); 4] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
    ];
    if code == 57 {
        return Some(' ');
    }
    rows.iter().find_map(|&(first, plain, shifted)| {
        let i = usize::from(code.checked_sub(first)?);
        (if shift { shifted } else { plain }).chars().nth(i)
    })
}

struct Dev {
    path: PathBuf,
    file: File,
    kind: pointer::Kind,
    track: pointer::Track,
    /// Its profile, of [`Inputs`]', when it is a game pad.
    pad: Option<usize>,
}

/// Keys from a terminal on a serial console.
fn term_keys(b: &[u8]) -> Vec<Key> {
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let k = match &b[i..] {
            [0x1b, b'[' | b'O', c, ..] => {
                i += 2;
                match c {
                    b'A' => Key::Up,
                    b'B' => Key::Down,
                    b'C' => Key::Right,
                    b'D' => Key::Left,
                    b'H' => Key::First,
                    b'F' => Key::Last,
                    _ => Key::Other,
                }
            }
            [b'\r' | b'\n', ..] => Key::Boot,
            [b'c', ..] => Key::Shell,
            [b'e', ..] => Key::Edit,
            [0x1b] => Key::Back,
            _ => Key::Other,
        };
        out.push(k);
        i += 1;
    }
    out
}

/// The serial console, read a key at a time, and how it was before.
struct Term(File, libc::termios);

impl Term {
    fn open() -> Option<Term> {
        let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/console").ok()?;
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(f.as_raw_fd(), &mut t) } != 0 {
            return None;
        }
        let mut raw = t;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO);
        raw.c_iflag &= !libc::ICRNL;
        unsafe { libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &raw) };
        Some(Term(f, t))
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(self.0.as_raw_fd(), libc::TCSANOW, &self.1) };
    }
}

/// Event devices, the serial console's keys for the menu, and the pads' profiles.
struct Inputs(Vec<Dev>, Option<Term>, Vec<pad::Profile>);

impl Inputs {
    fn new(term: Option<Term>) -> Inputs {
        Inputs(vec![], term, pad::profiles())
    }

    /// The profile of the pad that came last.
    fn pad(&self) -> Option<&pad::Profile> {
        self.0.iter().rev().find_map(|d| d.pad).map(|i| &self.2[i])
    }

    /// Opens event devices it does not have yet; true when there were new ones.
    fn scan(&mut self) -> bool {
        let mut new = false;
        for e in fs::read_dir("/dev/input").into_iter().flatten().flatten() {
            let p = e.path();
            if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event"))
                || self.0.iter().any(|d| d.path == p)
            {
                continue;
            }
            if let Ok(f) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&p) {
                // Keys stay out of the console underneath.
                unsafe { libc::ioctl(f.as_raw_fd(), EVIOCGRAB, 1) };
                let (kind, pad) = (pointer::kind(&f), pad::find(&self.2, &f));
                self.0.push(Dev { path: p, kind, file: f, track: Default::default(), pad });
                new = true;
            }
        }
        new
    }

    /// Keys typed on the serial console.
    fn term(&mut self) -> Vec<Key> {
        let mut b = [0u8; 64];
        match &mut self.1 {
            Some(t) => t.0.read(&mut b).map_or(vec![], |n| term_keys(&b[..n])),
            None => vec![],
        }
    }

    /// Type, code, value, a pad's keys as its profile has them; and what they did to the cursor.
    fn events(&mut self, wait: Duration, cur: &mut Cursor) -> (Vec<(u16, u16, i32)>, Vec<Act>) {
        let mut fds: Vec<_> = self
            .0
            .iter()
            .map(|d| &d.file)
            .chain(self.1.as_ref().map(|t| &t.0))
            .map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait.as_millis() as _) };
        let (mut out, mut acts, profiles) = (vec![], vec![], &self.2);
        self.0.retain_mut(|d| {
            let mut b = [0u8; 24 * 32];
            match d.file.read(&mut b) {
                Ok(n) => {
                    for e in b[..n].chunks_exact(24) {
                        let u = |i: usize| u16::from_ne_bytes([e[i], e[i + 1]]);
                        let ev = (u(16), u(18), i32::from_ne_bytes(e[20..24].try_into().unwrap()));
                        acts.extend(cur.event(d.kind, &mut d.track, ev));
                        out.extend(match (d.pad, ev) {
                            (Some(p), (1, code, v)) => profiles[p].key(code).map(|c| (1, c, v)),
                            (None, (kind, code, _)) if pad::stray(kind, code) => None,
                            _ => Some(ev),
                        });
                    }
                    true
                }
                Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
            }
        });
        (out, acts)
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
    let fit = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let mut s = format!("\x1b[H\x1b[?25l\n  {title}\x1b[K\n\x1b[K\n");
    let rw = items.iter().map(|i| i.root.chars().count()).max().unwrap_or(0).min(w / 3);
    for (i, it) in items.iter().enumerate().skip(top).take(room) {
        let line = format!(" {:<tw$}  {:>rw$} ", fit(&it.title, w - rw - 4), fit(&it.root, rw), tw = w - rw - 4);
        let mark = if i == sel { "\x1b[7m" } else { "" };
        s += &format!("  {mark}{line}\x1b[0m\x1b[K\n");
    }
    s += "\x1b[K\n";
    let or = |key: &str, place: &str| match pad.map(|p| p.name(place)).filter(|n| !n.is_empty()) {
        Some(n) => format!("{key} or {n}"),
        None => key.to_string(),
    };
    let keys = if back {
        format!("Arrows: choose   {}: pick   {}: back", or("Enter", "south"), or("Esc", "east"))
    } else {
        let edit = items.get(sel).is_some_and(|i| i.edit).then(|| format!("   {}: edit", or("e", "north")));
        let (boot, commands) = (or("Enter", "south"), or("c", "west"));
        format!("Arrows: choose   {boot}: boot{}   {commands}: commands", edit.unwrap_or_default())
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

    fn show(&mut self, c: &gfx::Canvas) {
        match self {
            Pixels::Fb(f) => f.show(c),
            Pixels::Kms(k) => {
                if let Err(e) = k.show(c) {
                    log!("KMS menu: {e}");
                }
            }
        }
    }
}

struct Pic {
    px: Pixels,
    c: gfx::Canvas,
    /// The menu without the cursor.
    base: gfx::Canvas,
    f: gfx::Fonts,
    cache: look::Cache,
    theme: theme::Theme,
    layout: look::Layout,
    /// The keyboard's keys on the screen.
    keys: Vec<(f32, f32, f32, f32)>,
}

/// Where the menu goes: a picture on /dev/fb0, else through KMS, else text
/// on the console; psboot.ui=kms tries KMS first, psboot.ui=text only text.
struct Out {
    tty: File,
    pic: Option<Pic>,
    /// The pad whose buttons the hints name.
    pad: Option<pad::Profile>,
}

impl Out {
    fn open(tty: File) -> Out {
        let ui = option("ui");
        let order: &[&str] = match ui.as_deref() {
            Some("text") => &[],
            Some("kms") => &["kms", "fb"],
            _ => &["fb", "kms"],
        };
        for how in order {
            match Pixels::open(how, &tty) {
                Ok(p) => {
                    log!("menu through {how}");
                    let (w, h) = p.size();
                    let (c, base) = (gfx::Canvas::new(w, h), gfx::Canvas::new(w, h));
                    let theme = theme::Theme::load();
                    let pic = Pic {
                        px: p,
                        c,
                        base,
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

    fn text(mut tty: File) -> Out {
        let _ = tty.write_all(b"\x1b[2J");
        Out { tty, pic: None, pad: None }
    }

    /// The pad there is now; true when it is another than before, for the hints to be drawn again.
    fn pad(&mut self, pad: Option<&pad::Profile>) -> bool {
        if self.pad.as_ref() == pad {
            return false;
        }
        self.pad = pad.cloned();
        if let Some(p) = &mut self.pic {
            p.cache.pad = self.pad.clone();
        }
        true
    }

    /// A cursor for the picture's size.
    fn cursor(&self) -> Cursor {
        self.pic.as_ref().map_or(Cursor::new(0, 0), |p| Cursor::new(p.c.w, p.c.h))
    }

    /// `left`: seconds left, of how many; `back`: Esc goes back.
    fn draw(
        &mut self,
        title: &str,
        items: &[Item],
        sel: usize,
        left: Option<(u64, u64)>,
        notes: &[String],
        back: bool,
        cur: &Cursor,
    ) {
        match &mut self.pic {
            Some(p) => {
                let (c, f, cache, t) = (&mut p.base, &mut p.f, &mut p.cache, &p.theme);
                p.layout = look::frame(c, f, cache, t, title, items, sel, left, notes, back);
                self.point(cur);
            }
            None => draw(&mut self.tty, self.pad.as_ref(), title, items, sel, left.map(|l| l.0), notes, back),
        }
    }

    /// The cursor moved.
    fn point(&mut self, cur: &Cursor) {
        if let Some(p) = &mut self.pic {
            p.c.px.copy_from_slice(&p.base.px);
            if cur.shown {
                p.c.arrow(cur.x, cur.y, 1.6 * p.c.h as f32 / 1080.0);
            }
            p.px.show(&p.c);
        }
    }

    fn hit(&self, cur: &Cursor) -> Option<usize> {
        self.pic.as_ref().and_then(|p| p.layout.hit(cur.x, cur.y))
    }

    /// The entry above or below in the picture; the one before or after in the list.
    fn step(&self, sel: usize, n: usize, down: bool) -> usize {
        match &self.pic {
            Some(p) => p.layout.step(sel, down),
            None if down => (sel + 1).min(n - 1),
            None => sel.saturating_sub(1),
        }
    }

    /// `typed`: what to show of the text so far and where the caret is; None: no field, a message only.
    fn prompt(
        &mut self,
        title: &str,
        label: &str,
        typed: Option<(&str, usize)>,
        note: &str,
        osk: Option<&Osk>,
        cur: &Cursor,
        keys: &[look::Hint],
    ) {
        match &mut self.pic {
            Some(p) => {
                p.keys =
                    look::prompt(&mut p.base, &mut p.f, &mut p.cache, &p.theme, title, label, typed, note, osk, keys);
                self.point(cur);
            }
            None => {
                let (t, at) = typed.unwrap_or_default();
                let (a, b) = t.split_at(byte(t, at));
                let s = format!(
                    "\x1b[H\x1b[J\n  {title}\n\n  {label}\n\n  {a}\x1b[7m{}\x1b[0m{}\n\n  {note}\n",
                    b.chars().next().unwrap_or(' '),
                    b.chars().skip(1).collect::<String>()
                )
                .replace('•', "*");
                let _ = self.tty.write_all(s.as_bytes());
            }
        }
    }

    /// Text to read, from row `first`; the first row shown and the rows a page holds.
    fn page(&mut self, title: &str, head: &str, text: &str, first: usize) -> (usize, usize) {
        match &mut self.pic {
            Some(p) => {
                let r =
                    look::page(&mut p.base, &mut p.f, &mut p.cache, &p.theme, title, head, text, first, look::READING);
                self.point(&Cursor::new(0, 0));
                r
            }
            None => {
                let (rows, _) = size(&self.tty);
                let per = rows.saturating_sub(6).max(1);
                let lines: Vec<&str> = text.lines().collect();
                let first = first.min(lines.len().saturating_sub(per));
                let shown = lines.iter().skip(first).take(per).map(|l| format!("  {l}\n")).collect::<String>();
                let s = format!("\x1b[H\x1b[J\n  {title}: {head}\n\n{shown}");
                let _ = self.tty.write_all(s.as_bytes());
                (first, per)
            }
        }
    }

    /// The console back, empty.
    fn done(mut self) {
        self.pic = None;
        let _ = self.tty.write_all(b"\x1b[2J\x1b[H\x1b[?25h");
    }
}

/// Shows the entries until one is picked, or `secs` go by without input (none: no countdown). `tools` gives
/// small icons for the corner (Wi-Fi, Bluetooth) and `notes` lines under them, asked again each second; with
/// `back`, Esc returns [`Choice::Back`].
pub fn choose(
    title: &str,
    entries: &[Item],
    tools: &dyn Fn() -> Vec<Item>,
    default: usize,
    secs: Option<u64>,
    notes: &dyn Fn() -> Vec<String>,
    back: bool,
) -> Choice {
    let n = entries.len();
    let mut items = entries.to_vec();
    let pick = |i: usize| if i < n { Choice::Boot(i) } else { Choice::Tool(i - n) };
    let screen = connected();
    // A screen without virtual terminals (unkernel's) has the console only.
    let open = |p| OpenOptions::new().write(true).open(p);
    let Ok(tty) = (if screen { open(TTY).or_else(|_| open("/dev/console")) } else { open("/dev/console") }) else {
        return Choice::Boot(default);
    };
    let mut out = if screen { Out::open(tty) } else { Out::text(tty) };
    let mut cur = out.cursor();
    let mut inputs = Inputs::new(serial().then(Term::open).flatten());
    inputs.scan();
    out.pad(inputs.pad());
    let (start, mut sel, mut counting) = (Instant::now(), default, secs.is_some());
    let mut shown = None;
    let choice = loop {
        let left = counting.then(|| secs.unwrap_or(0).saturating_sub(start.elapsed().as_secs()));
        if left == Some(0) {
            break pick(sel);
        }
        // Each second too, for the notes and icons.
        let now = (sel, left, start.elapsed().as_secs());
        if shown != Some(now) {
            items.truncate(n);
            items.extend(tools().into_iter().map(|t| Item { tool: true, ..t }));
            sel = sel.min(items.len().saturating_sub(1));
            out.draw(title, &items, sel, left.map(|l| (l, secs.unwrap_or(0))), &notes(), back, &cur);
            shown = Some(now);
        }
        // A pad that just connected counts as input.
        if inputs.scan() {
            counting = false;
        }
        if out.pad(inputs.pad()) {
            shown = None;
        }
        let mut picked = None;
        let (events, acts) = inputs.events(Duration::from_millis(100), &mut cur);
        if !acts.is_empty() {
            counting = false;
            // Pointing picks the entry under the cursor, clicking boots it.
            match out.hit(&cur) {
                Some(i) if acts.iter().any(|a| matches!(a, Act::Click)) => picked = Some(pick(i)),
                Some(i) if i != sel => sel = i,
                _ => out.point(&cur),
            }
        }
        let typed = inputs.term();
        for k in events.into_iter().filter_map(|(t, c, v)| key(t, c, v)).chain(typed) {
            counting = false;
            match k {
                Key::Up => sel = out.step(sel, items.len(), false),
                Key::Down => sel = out.step(sel, items.len(), true),
                Key::Left => sel = sel.saturating_sub(1),
                Key::Right => sel = (sel + 1).min(items.len() - 1),
                Key::First => sel = 0,
                Key::Last => sel = items.len() - 1,
                Key::Boot => picked = Some(pick(sel)),
                Key::Shell => picked = Some(Choice::Shell),
                Key::Back if back => picked = Some(Choice::Back),
                Key::Back => {}
                Key::Edit if sel < n && items[sel].edit => picked = Some(Choice::Edit(sel)),
                Key::Edit | Key::Other => {}
            }
        }
        if let Some(p) = picked {
            break p;
        }
    };
    out.done();
    quiet(false);
    choice
}

/// The one corner icon of a list of what was found: look again.
pub fn again() -> Vec<Item> {
    let look = Look::system("refresh", "Search again", 0x6b7280);
    vec![Item { title: "Search again".into(), look, ..Default::default() }]
}

/// A message on the screen, or the console, while something takes a while; gone when dropped.
pub struct Busy(Option<(Out, bool)>);

pub fn busy(title: &str, text: &str, note: &str) -> Busy {
    log!("{text}");
    let tty = if connected() { OpenOptions::new().write(true).open(TTY).ok() } else { None };
    Busy(tty.map(|tty| {
        let was = QUIET.load(Ordering::Relaxed);
        quiet(true);
        let mut out = Out::open(tty);
        out.prompt(title, text, None, note, None, &Cursor::new(0, 0), &[]);
        (out, was)
    }))
}

impl Drop for Busy {
    fn drop(&mut self) {
        if let Some((o, was)) = self.0.take() {
            o.done();
            quiet(was);
        }
    }
}

/// A message on the screen until Enter, Esc or a pad's button; on the console, only logged.
pub fn tell(title: &str, label: &str, note: &str) {
    log!("{label}");
    if !connected() {
        return;
    }
    let Ok(tty) = OpenOptions::new().write(true).open(TTY) else { return };
    let was = QUIET.load(Ordering::Relaxed);
    quiet(true);
    let mut out = Out::open(tty);
    let mut inputs = Inputs::new(None);
    let mut no_cursor = Cursor::new(0, 0);
    let ok = |&(kind, code, v): &(u16, u16, i32)| {
        kind == 1 && v == 1 && matches!(code, 1 | 28 | 96 | 158 | pad::SOUTH | pad::EAST | pad::START)
    };
    let mut shown = false;
    loop {
        inputs.scan();
        if out.pad(inputs.pad()) || !shown {
            out.prompt(title, label, None, note, None, &no_cursor, look::TELL);
            shown = true;
        }
        if inputs.events(Duration::from_millis(100), &mut no_cursor).0.iter().any(ok) {
            break;
        }
    }
    out.done();
    quiet(was);
}

/// Text to read on the screen, from its end, scrolled with the arrows or d-pad and a page at a time, until
/// Enter, Esc or a pad's button; on the console, only printed.
pub fn show(title: &str, head: &str, text: &str) {
    let tty = if connected() { OpenOptions::new().write(true).open(TTY).ok() } else { None };
    let Some(tty) = tty else {
        println!("{text}");
        return;
    };
    let was = QUIET.load(Ordering::Relaxed);
    quiet(true);
    let mut out = Out::open(tty);
    let mut inputs = Inputs::new(None);
    let mut no_cursor = Cursor::new(0, 0);
    let (mut first, mut dirty, mut per) = (usize::MAX, true, 1);
    'read: loop {
        if dirty {
            (first, per) = out.page(title, head, text, first);
            dirty = false;
        }
        inputs.scan();
        dirty |= out.pad(inputs.pad());
        for (kind, code, v) in inputs.events(Duration::from_millis(100), &mut no_cursor).0 {
            let before = first;
            match (kind, code, v) {
                (1, _, 0) => {}
                (1, 1 | 28 | 96 | 158 | pad::SOUTH | pad::EAST | pad::START | pad::R2, _) => break 'read,
                // Page Up, Page Down.
                (1, 104 | pad::L1, _) => first = first.saturating_sub(per),
                (1, 109 | pad::R1, _) => first += per,
                _ => match key(kind, code, v) {
                    Some(Key::Up) => first = first.saturating_sub(1),
                    Some(Key::Down) => first += 1,
                    Some(Key::First) => first = 0,
                    Some(Key::Last) => first = usize::MAX,
                    _ => {}
                },
            }
            dirty |= first != before;
        }
    }
    out.done();
    quiet(was);
}

/// A passphrase typed on a keyboard: on the screen when there is one,
/// else on the console; None for Esc.
pub fn ask(title: &str, label: &str, note: &str) -> Option<String> {
    ask_as(title, label, note, false, "")
}

/// The same for text that is shown as it is typed, such as a network's name.
pub fn ask_text(title: &str, label: &str, note: &str) -> Option<String> {
    ask_as(title, label, note, true, "")
}

/// Shown text to change, starting as `text`.
pub fn edit(title: &str, label: &str, note: &str, text: &str) -> Option<String> {
    ask_as(title, label, note, true, text)
}

fn ask_as(title: &str, label: &str, note: &str, shown: bool, text: &str) -> Option<String> {
    if connected()
        && let Ok(tty) = OpenOptions::new().write(true).open(TTY)
    {
        let was = QUIET.load(Ordering::Relaxed);
        quiet(true);
        let typed = ask_screen(tty, title, label, note, shown, text);
        quiet(was);
        return typed;
    }
    ask_console(label, note, shown, text)
}

/// The byte offset of char `at`.
fn byte(s: &str, at: usize) -> usize {
    s.char_indices().nth(at).map_or(s.len(), |(b, _)| b)
}

fn ask_screen(tty: File, title: &str, label: &str, note: &str, shown: bool, text: &str) -> Option<String> {
    let mut out = Out::open(tty);
    let mut inputs = Inputs::new(None);
    let mut cur = out.cursor();
    let (mut s, mut shift, mut osk, mut dirty) = (text.to_string(), false, Osk::default(), true);
    // The caret, in chars.
    let mut at = s.chars().count();
    let done = loop {
        if dirty {
            let typed = if shown { s.clone() } else { "•".repeat(s.chars().count()) };
            let keys = if text.is_empty() { look::TYPING } else { look::EDITING };
            out.prompt(title, label, Some((&typed, at)), note, Some(&osk), &cur, keys);
            dirty = false;
        }
        let put = |s: &mut String, at: &mut usize, c: char| {
            s.insert(byte(s, *at), c);
            *at += 1;
        };
        let back = |s: &mut String, at: &mut usize| {
            if *at == 0 {
                return false;
            }
            *at -= 1;
            s.remove(byte(s, *at));
            true
        };
        inputs.scan();
        dirty |= out.pad(inputs.pad());
        let (mut done, mut press) = (None, false);
        let (events, acts) = inputs.events(Duration::from_millis(100), &mut cur);
        if !acts.is_empty() {
            let hit = out.pic.as_ref().and_then(|p| {
                p.keys.iter().position(|&(x, y, w, h)| cur.x >= x && cur.x < x + w && cur.y >= y && cur.y < y + h)
            });
            match hit {
                Some(i) if acts.iter().any(|a| matches!(a, Act::Click)) => {
                    osk.select(i);
                    press = true;
                }
                _ => out.point(&cur),
            }
        }
        for (kind, code, v) in events {
            dirty |= match (kind, code, v) {
                (1, 42 | 54, _) => {
                    shift = v != 0;
                    false
                }
                (1, 0x110..=0x117, _) | (1, _, 0) => false,
                // Enter.
                (1, 28 | 96 | pad::START | pad::R2, _) => {
                    done = Some(Some(std::mem::take(&mut s)));
                    false
                }
                // Esc, Back.
                (1, 1 | 158 | pad::EAST, _) => {
                    done = Some(None);
                    false
                }
                // Backspace.
                (1, 14 | pad::WEST, _) => back(&mut s, &mut at),
                // Delete.
                (1, 111, _) if at < s.chars().count() => {
                    s.remove(byte(&s, at));
                    true
                }
                (1, pad::NORTH, _) => {
                    put(&mut s, &mut at, ' ');
                    true
                }
                // The caret: arrows, Home, End.
                (1, 105 | pad::L1, _) => {
                    at = at.saturating_sub(1);
                    true
                }
                (1, 106 | pad::R1, _) => {
                    at = (at + 1).min(s.chars().count());
                    true
                }
                (1, 102, _) => {
                    at = 0;
                    true
                }
                (1, 107, _) => {
                    at = s.chars().count();
                    true
                }
                (1, pad::SOUTH, _) => {
                    press = true;
                    false
                }
                (1, pad::L2, _) => {
                    osk.shift = !osk.shift;
                    true
                }
                (1, c, _) if let Some(t) = typed(c, shift) => {
                    put(&mut s, &mut at, t);
                    true
                }
                _ => key(kind, code, v).map(|k| osk.step(&k)).is_some(),
            };
        }
        if press {
            dirty = true;
            match osk.press() {
                Press::Char(c) => put(&mut s, &mut at, c),
                Press::Delete => drop(back(&mut s, &mut at)),
                Press::Done => done = Some(Some(std::mem::take(&mut s))),
                Press::Shift => {}
            }
        }
        if let Some(d) = done {
            break d;
        }
    };
    out.done();
    done
}

/// `text`, if any, is kept when nothing is typed.
fn ask_console(label: &str, note: &str, shown: bool, text: &str) -> Option<String> {
    if !note.is_empty() {
        println!("{note}");
    }
    if !text.is_empty() {
        println!("Now: {text}\nEnter keeps it, or type it anew.");
    }
    print!("{label}: ");
    let _ = io::stdout().flush();
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    let echo = !shown && unsafe { libc::tcgetattr(0, &mut t) } == 0;
    if echo {
        let mut quiet = t;
        quiet.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &quiet) };
    }
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    if echo {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
    }
    println!();
    match read {
        Ok(n) if n > 0 => Some(match line.trim_end_matches(['\n', '\r']) {
            "" => text.to_string(),
            l => l.to_string(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(key(1, 108, 1), Some(Key::Down));
        assert_eq!(key(1, 108, 2), Some(Key::Down));
        assert_eq!(key(1, 108, 0), None);
        assert_eq!(key(3, 0x11, -1), Some(Key::Up));
        assert_eq!(key(3, 0x11, 0), None);
        assert_eq!(key(3, 0x01, 200), None);
        assert_eq!(key(1, 0x130, 1), Some(Key::Boot));
        assert_eq!((key(1, 0x133, 1), key(1, 18, 1)), (Some(Key::Edit), Some(Key::Edit)));
        assert_eq!((key(1, 1, 1), key(1, 0x131, 1)), (Some(Key::Back), Some(Key::Back)));
        assert_eq!(term_keys(b"\x1b"), [Key::Back]);
        assert_eq!(key(3, 0x10, 1), Some(Key::Right));
        assert_eq!((key(1, 46, 1), key(1, 0x134, 1)), (Some(Key::Shell), Some(Key::Shell)));
        assert_eq!(key(1, 0x110, 1), None);
        assert_eq!(
            term_keys(b"\x1b[B\x1bOA\x1b[C\rcex"),
            [Key::Down, Key::Up, Key::Right, Key::Boot, Key::Shell, Key::Edit, Key::Other]
        );
    }

    #[test]
    fn keymap() {
        let t = |codes: &[(u16, bool)]| codes.iter().filter_map(|&(c, s)| typed(c, s)).collect::<String>();
        assert_eq!(t(&[(25, false), (31, false), (48, false), (24, false), (24, false), (20, false)]), "psboot");
        assert_eq!(t(&[(2, true), (57, false), (11, false), (43, false), (43, true), (53, true)]), "! 0\\|?");
        assert_eq!(t(&[(1, false), (28, false), (58, false)]), "");
    }
}
