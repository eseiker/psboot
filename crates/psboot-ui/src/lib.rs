//! The boot menu: icons on the framebuffer or through KMS, else text on the
//! console; input from evdev (keyboards, game pads by cable or Bluetooth,
//! mice, touchpads).
#![allow(clippy::too_many_arguments)]
use evdev::*;
use osk::Osk;
use pointer::{Act, Cursor};
pub use psboot_core::icon::Look;
use psboot_core::{log, option};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::{Deref, DerefMut};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle, sleep};
use std::time::{Duration, Instant};
use turn::Turn;

mod evdev;
mod fb;
mod gfx;
mod icons;
mod kms;
pub mod line;
mod look;
mod osk;
pub mod pad;
mod pointer;
pub mod theme;
mod turn;
mod typing;

pub use typing::{Console, Edited, ask, ask_text, edit, edit_entry};

const TTY: &str = "/dev/tty0";
const CONSOLE: &str = "/dev/console";
const KDFONTOP: libc::Ioctl = 0x4b72;
/// The pointer's size, at [`gfx::LINES`].
const ARROW: f32 = 1.6;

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
    /// A warning in the corner of its icon: not to be trusted.
    pub warn: bool,
}

pub enum Choice {
    Boot(usize),
    /// The menu's seconds went by: the entry picked then.
    Waited(usize),
    /// One of the small icons in the corner.
    Tool(usize),
    Shell,
    /// Esc, or a pad's button for it, when [`choose`] was asked to go back.
    Back,
    /// An entry's options, to change before it boots.
    Edit(usize),
    /// [`Menu::news`] said so: what was picked then, and the seconds left of the countdown.
    News(usize, Option<u64>),
}

/// The menu's modules, loading in the background.
pub struct Screen {
    loading: Option<JoinHandle<bool>>,
    up: bool,
}

/// `load` loads the screen's and the input's drivers; it returns the ones that failed.
pub fn start(load: impl FnOnce() -> Vec<String> + Send + 'static) -> Screen {
    // Kernel messages would write over the menu.
    quiet(true);
    let loading = thread::spawn(move || {
        for m in load() {
            log!("could not load {m}");
        }
        (0..50).any(|_| {
            connected() || {
                sleep(Duration::from_millis(100));
                false
            }
        })
    });
    Screen { loading: Some(loading), up: false }
}

impl Screen {
    /// Whether a TV shows the console, or it is a serial port.
    pub fn up(&mut self) -> bool {
        if let Some(t) = self.loading.take() {
            self.up = t.join().unwrap_or(false);
            if !self.up && serial() {
                log!("no screen; the boot menu on the serial console");
                self.up = true;
            } else if !self.up {
                quiet(false);
                log!("no screen; no boot menu");
            }
        }
        self.up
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

/// The machine's panel is mounted turned: the menu is drawn turned by `degrees` clockwise (90, 180 or 270),
/// where `psboot.rotate=` does not say.
pub fn rotate(degrees: u16) {
    turn::TOLD.store(degrees, Ordering::Relaxed);
}

static POWER: OnceLock<fn()> = OnceLock::new();

/// What the power button (KEY_POWER: ACPI's, the PS5's) does wherever the menu reads keys.
pub fn on_power(f: fn()) {
    let _ = POWER.set(f);
}

/// Drivers' kernel lines off the console too until the menu or a failure ([`quiet`]), with
/// psboot.quiet=1: a boot logo stays.
pub fn hush() {
    if psboot_core::hushed() && !QUIET.swap(true, Ordering::Relaxed) {
        printk(true);
    }
}

pub fn quiet(on: bool) {
    // The console is the menu's now, or it shows what went wrong.
    psboot_core::loud();
    if QUIET.swap(on, Ordering::Relaxed) != on {
        printk(on);
    }
}

/// Only emergencies on the console while `quiet`; else its level as it was before.
fn printk(quiet: bool) {
    const PRINTK: &str = "/proc/sys/kernel/printk";
    static WAS: Mutex<Option<String>> = Mutex::new(None);
    let mut was = WAS.lock().unwrap_or_else(|e| e.into_inner());
    if quiet {
        if was.is_none() {
            *was = fs::read_to_string(PRINTK).ok().and_then(|l| Some(l.split_whitespace().next()?.to_string()));
        }
        let _ = fs::write(PRINTK, "1");
    } else if let Some(level) = was.take() {
        let _ = fs::write(PRINTK, level);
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

/// What an input event is in the menu.
fn key(kind: u16, code: u16, value: i32) -> Option<Key> {
    match (kind, code, value) {
        // A pad's d-pad.
        (EV_ABS, ABS_HAT0Y, -1) => Some(Key::Up),
        (EV_ABS, ABS_HAT0Y, 1) => Some(Key::Down),
        (EV_ABS, ABS_HAT0X, -1) => Some(Key::Left),
        (EV_ABS, ABS_HAT0X, 1) => Some(Key::Right),
        // Mouse buttons click where the cursor is.
        (EV_KEY, c, _) if BTN_MOUSE.contains(&c) => None,
        // Pressed or repeated.
        (EV_KEY, _, 1 | 2) => Some(match code {
            KEY_UP | BTN_DPAD_UP => Key::Up,
            KEY_DOWN | BTN_DPAD_DOWN => Key::Down,
            KEY_LEFT | BTN_DPAD_LEFT => Key::Left,
            KEY_RIGHT | BTN_DPAD_RIGHT => Key::Right,
            KEY_HOME | KEY_PAGEUP => Key::First,
            KEY_END | KEY_PAGEDOWN => Key::Last,
            KEY_ENTER | KEY_KPENTER | pad::SOUTH | pad::START => Key::Boot,
            KEY_C | pad::WEST => Key::Shell,
            KEY_E | pad::NORTH => Key::Edit,
            KEY_ESC | KEY_BACK | pad::EAST => Key::Back,
            _ => Key::Other,
        }),
        _ => None,
    }
}

/// What a key types on a US keyboard.
fn typed(code: u16, shift: bool) -> Option<char> {
    if code == KEY_SPACE {
        return Some(' ');
    }
    [KEY_1, KEY_Q, KEY_A, KEY_BACKSLASH].into_iter().zip(osk::ROWS).find_map(|(first, (plain, shifted))| {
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

/// What a key of a terminal on the serial console is in the menu.
fn term_key(k: line::Key) -> Key {
    use line::Key as T;
    match k {
        T::Up => Key::Up,
        T::Down => Key::Down,
        T::Left => Key::Left,
        T::Right => Key::Right,
        T::Home | T::PageUp => Key::First,
        T::End | T::PageDown => Key::Last,
        T::Enter => Key::Boot,
        T::Char('c') => Key::Shell,
        T::Char('e') => Key::Edit,
        T::Esc => Key::Back,
        _ => Key::Other,
    }
}

/// A terminal read a key at a time, without echo, until dropped.
struct Raw {
    fd: libc::c_int,
    was: libc::termios,
}

impl Raw {
    /// None when `fd` is no terminal.
    fn on(fd: libc::c_int) -> Option<Raw> {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut t) } != 0 {
            return None;
        }
        let mut raw = t;
        // Ctrl-c, Ctrl-s and Ctrl-v are keys like the others.
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::ICRNL | libc::IXON);
        (raw.c_cc[libc::VMIN], raw.c_cc[libc::VTIME]) = (1, 0);
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
        Some(Raw { fd, was: t })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.was) };
    }
}

/// The serial console's keys.
struct Term {
    /// First: dropped before the file is closed.
    _raw: Raw,
    file: File,
    keys: line::Decoder,
}

impl Term {
    fn open() -> Option<Term> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(CONSOLE).ok()?;
        Some(Term { _raw: Raw::on(file.as_raw_fd())?, file, keys: Default::default() })
    }
}

/// Event devices, the serial console's keys for the menu, and the pads' profiles.
struct Inputs {
    devs: Vec<Dev>,
    term: Option<Term>,
    profiles: Vec<pad::Profile>,
}

impl Inputs {
    fn new(term: Option<Term>) -> Inputs {
        Inputs { devs: vec![], term, profiles: pad::profiles() }
    }

    /// The profile of the pad that came last.
    fn pad(&self) -> Option<&pad::Profile> {
        self.devs.iter().rev().find_map(|d| d.pad).map(|i| &self.profiles[i])
    }

    /// Opens event devices it does not have yet; true when there were new ones.
    fn scan(&mut self) -> bool {
        let mut new = false;
        for e in fs::read_dir("/dev/input").into_iter().flatten().flatten() {
            let p = e.path();
            if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event"))
                || self.devs.iter().any(|d| d.path == p)
            {
                continue;
            }
            if let Ok(f) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&p) {
                evdev::grab(&f);
                let (kind, pad) = (pointer::kind(&f), pad::find(&self.profiles, &f));
                self.devs.push(Dev { path: p, kind, file: f, track: Default::default(), pad });
                new = true;
            }
        }
        new
    }

    /// Keys typed on the serial console.
    fn term(&mut self) -> Vec<line::Key> {
        let Some(t) = &mut self.term else { return vec![] };
        let mut b = [0u8; 64];
        match t.file.read(&mut b) {
            Ok(n @ 1..) => t.keys.feed(&b[..n]),
            // Nothing came after what it waits on: an Esc was the key, not the start of an arrow's.
            _ => t.keys.flush(),
        }
    }

    /// Type, code, value, a pad's keys as its profile has them; and what they did to the cursor.
    fn events(&mut self, wait: Duration, cur: &mut Cursor) -> (Vec<(u16, u16, i32)>, Vec<Act>) {
        let mut fds: Vec<_> = self
            .devs
            .iter()
            .map(|d| &d.file)
            .chain(self.term.as_ref().map(|t| &t.file))
            .map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait.as_millis() as _) };
        let (mut out, mut acts, profiles) = (vec![], vec![], &self.profiles);
        self.devs.retain_mut(|d| {
            let mut b = [0u8; evdev::EVENT_SIZE * 32];
            match d.file.read(&mut b) {
                Ok(n) => {
                    for ev in evdev::events(&b[..n]) {
                        if let (Some(f), (EV_KEY, KEY_POWER, 1)) = (POWER.get(), ev) {
                            f();
                        }
                        acts.extend(cur.event(d.kind, &mut d.track, ev));
                        out.extend(match (d.pad, ev) {
                            (Some(p), (EV_KEY, code, v)) => profiles[p].key(code).map(|c| (EV_KEY, c, v)),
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

/// A key, and the pad's button at `place` when it has one.
fn or(pad: Option<&pad::Profile>, key: &str, place: &str) -> String {
    match pad.map(|p| p.name(place)).filter(|n| !n.is_empty()) {
        Some(n) => format!("{key} or {n}"),
        None => key.to_string(),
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
    let or = |key: &str, place: &str| or(pad, key, place);
    let edit = items.get(sel).is_some_and(|i| i.edit).then(|| format!("   {}: edit", or("e", "north")));
    let (enter, edit) = (or("Enter", "south"), edit.unwrap_or_default());
    let keys = if back {
        format!("Arrows: choose   {enter}: pick{edit}   {}: back", or("Esc", "east"))
    } else {
        format!("Arrows: choose   {enter}: boot{edit}   {}: commands", or("c", "west"))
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

    /// The part `a` of `c` to the screen.
    fn show(&mut self, c: &gfx::Canvas, turn: Turn, a: gfx::Area) {
        match self {
            Pixels::Fb(f) => f.show(c, turn, a),
            Pixels::Kms(k) => k.show(c, turn, a),
        }
    }
}

struct Pic {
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
    keys: Vec<gfx::Rect>,
}

/// Where the menu goes: a picture on /dev/fb0, else through KMS, else text
/// on the console; psboot.ui=kms tries KMS first, psboot.ui=text only text.
/// The picture is turned as psboot.rotate= says, else [`rotate`], else the kernel.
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
    fn new(tty: File, screen: bool) -> Out {
        if screen { Out::open(tty) } else { Out::text(tty) }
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
        self.pic.as_ref().map_or(Cursor::new(0, 0), |p| Cursor::new(p.c.w, p.c.h).turned(p.turn))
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
                let (c, f, cache, t) = (&mut p.c, &mut p.f, &mut p.cache, &p.theme);
                p.layout = look::frame(c, f, cache, t, title, items, sel, left, notes, back);
                self.fresh(cur);
            }
            None => draw(&mut self.tty, self.pad.as_ref(), title, items, sel, left.map(|l| l.0), notes, back),
        }
    }

    /// The picture was drawn again: all of it to the screen, the cursor on it.
    fn fresh(&mut self, cur: &Cursor) {
        if let Some(p) = &mut self.pic {
            p.under = cur.shown.then(|| p.c.arrow(cur.x, cur.y, ARROW * p.c.scale()));
            p.px.show(&p.c, p.turn, p.c.all());
        }
    }

    /// The cursor moved: where it was and where it is now go to the screen.
    fn point(&mut self, cur: &Cursor) {
        if let Some(p) = &mut self.pic {
            let was = p.under.take().map(|(a, px)| {
                p.c.restore(a, &px);
                a
            });
            p.under = cur.shown.then(|| p.c.arrow(cur.x, cur.y, ARROW * p.c.scale()));
            for a in was.into_iter().chain(p.under.as_ref().map(|u| u.0)) {
                p.px.show(&p.c, p.turn, a);
            }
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
    fn entry(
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
                p.keys = look::entry(c, f, cache, t, title, head, lines, at, note, osk, &look::entry_keys(shell));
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
                let (boot, back) = (or(self.pad.as_ref(), "Ctrl-x", "r2|start"), or(self.pad.as_ref(), "Esc", "east"));
                let commands = if shell { "   Ctrl-c: commands" } else { "" };
                let keys = format!("Up, Down: line   {boot}: boot{commands}   {back}: discard");
                let fit = |s: &str| safe(s).chars().take(w).collect::<String>();
                s += &format!("\x1b[K\n  {}\x1b[K\n\x1b[K\n  {}\x1b[K\n\x1b[J", fit(&keys), fit(note));
                let _ = self.tty.write_all(s.as_bytes());
            }
        }
    }

    /// `text` in rows as wide as the console's.
    fn rows(&mut self, text: &str) -> Vec<String> {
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
    fn console(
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
                let (per, keys) = look::console(c, f, cache, t, title, rows, back, typed, osk, look::CONSOLE);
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
    fn page(&mut self, title: &str, head: &str, text: &str, first: usize) -> (usize, usize) {
        match &mut self.pic {
            Some(p) => {
                let r = look::page(&mut p.c, &mut p.f, &mut p.cache, &p.theme, title, head, text, first, look::READING);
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
    fn done(&mut self) {
        self.pic = None;
        let _ = self.tty.write_all(b"\x1b[2J\x1b[H\x1b[?25h");
    }
}

/// The terminal for a menu or editor that may be text on the serial console, and whether there is a screen. A
/// screen without virtual terminals (unkernel's) has the console only.
fn menu_tty() -> Option<(File, bool)> {
    let screen = connected();
    let open = |p| OpenOptions::new().write(true).open(p);
    let tty = if screen { open(TTY).or_else(|_| open(CONSOLE)) } else { open(CONSOLE) };
    Some((tty.ok()?, screen))
}

/// The screen for one thing shown on it, the kernel's messages quiet meanwhile; dropped, the console is back
/// and they are as before.
struct OnScreen {
    out: Out,
    was: bool,
}

impl OnScreen {
    /// None without a screen.
    fn open() -> Option<OnScreen> {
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

/// What [`choose`] shows.
pub struct Menu<'a> {
    pub title: &'a str,
    pub entries: &'a [Item],
    /// Small icons for the corner (Wi-Fi, Bluetooth), asked again each second.
    pub tools: &'a dyn Fn() -> Vec<Item>,
    /// The entry picked at first.
    pub default: usize,
    /// Seconds without input until the picked entry is taken; none: no countdown.
    pub secs: Option<u64>,
    /// Lines under the corner's icons, asked again each second.
    pub notes: &'a dyn Fn() -> Vec<String>,
    /// Esc returns [`Choice::Back`].
    pub back: bool,
    /// Asked each second: true ends the menu with [`Choice::News`], for one with other entries.
    pub news: &'a dyn Fn() -> bool,
}

impl Default for Menu<'_> {
    fn default() -> Self {
        Menu {
            title: "",
            entries: &[],
            tools: &Vec::new,
            default: 0,
            secs: None,
            notes: &Vec::new,
            back: false,
            news: &|| false,
        }
    }
}

thread_local! {
    /// The menu's screen while it is drawn again with what came.
    static KEPT: std::cell::RefCell<Option<Out>> = const { std::cell::RefCell::new(None) };
}

/// Shows the entries until one is picked, or the menu's seconds go by without input.
pub fn choose(menu: Menu) -> Choice {
    let Menu { title, entries, tools, default, secs, notes, back, news } = menu;
    let n = entries.len();
    let mut items = entries.to_vec();
    let pick = |i: usize| if i < n { Choice::Boot(i) } else { Choice::Tool(i - n) };
    let Some((tty, screen)) = menu_tty() else { return Choice::Boot(default) };
    // The screen the menu had when it went for news: shown again without going back to the console.
    let mut out = KEPT.with(|k| k.borrow_mut().take()).unwrap_or_else(|| Out::new(tty, screen));
    let mut cur = out.cursor();
    let mut inputs = Inputs::new(serial().then(Term::open).flatten());
    inputs.scan();
    out.pad(inputs.pad());
    let (start, mut sel, mut counting) = (Instant::now(), default, secs.is_some());
    let mut shown = None;
    let choice = loop {
        let left = counting.then(|| secs.unwrap_or(0).saturating_sub(start.elapsed().as_secs()));
        if left == Some(0) {
            break if sel < n { Choice::Waited(sel) } else { pick(sel) };
        }
        // Each second too, for the notes and icons.
        let now = (sel, left, start.elapsed().as_secs());
        if shown != Some(now) {
            if news() {
                break Choice::News(sel, left);
            }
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
        let typed = inputs.term().into_iter().map(term_key);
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
    if matches!(choice, Choice::News(..)) {
        KEPT.with(|k| *k.borrow_mut() = Some(out));
        return choice;
    }
    out.done();
    quiet(false);
    choice
}

/// The one corner icon of a list of what was found: look again.
pub fn again() -> Vec<Item> {
    let look = Look::system("refresh", "Search again", 0x6b7280);
    vec![Item { title: "Search again".into(), look, ..Default::default() }]
}

/// `s` for a terminal, which would act on a control character (ESC above all): each is a `?`, but line breaks
/// and tabs (a space).
fn safe(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' => '\n',
            '\t' => ' ',
            c if c.is_control() => '?',
            c => c,
        })
        .collect()
}

/// The byte offset of char `at`.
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

/// A message on the screen, or the console, while something takes a while; gone when dropped.
pub struct Busy {
    _out: Option<OnScreen>,
}

pub fn busy(title: &str, text: &str, note: &str) -> Busy {
    log!("{text}");
    let mut out = OnScreen::open();
    if let Some(out) = &mut out {
        out.prompt(title, text, None, note, None, &Cursor::new(0, 0), &[]);
    }
    Busy { _out: out }
}

/// A message on the screen until Enter, Esc or a pad's button; on the console, only logged.
pub fn tell(title: &str, label: &str, note: &str) {
    log!("{label}");
    let Some(mut out) = OnScreen::open() else { return };
    let mut inputs = Inputs::new(None);
    let mut no_cursor = Cursor::new(0, 0);
    let ok = |&(kind, code, v): &(u16, u16, i32)| {
        kind == EV_KEY
            && v == 1
            && matches!(code, KEY_ESC | KEY_ENTER | KEY_KPENTER | KEY_BACK | pad::SOUTH | pad::EAST | pad::START)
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
}

/// A question on the screen, or the console without one: true for Enter or a pad's button for it, false for Esc.
pub fn confirm(title: &str, label: &str, note: &str) -> bool {
    log!("{label}");
    let mut screen = OnScreen::open();
    let mut console = match screen {
        Some(_) => None,
        None => OpenOptions::new().write(true).open(CONSOLE).ok().map(Out::text),
    };
    let Some(out) = screen.as_deref_mut().or(console.as_mut()) else { return false };
    let mut inputs = Inputs::new(serial().then(Term::open).flatten());
    let mut no_cursor = Cursor::new(0, 0);
    let mut shown = false;
    let yes = loop {
        inputs.scan();
        if out.pad(inputs.pad()) || !shown {
            // Text has no hints: the keys go under the note.
            let keys =
                format!("{}: boot   {}: back", or(inputs.pad(), "Enter", "south"), or(inputs.pad(), "Esc", "east"));
            let text = format!("{}\n\n  {keys}", note.replace('\n', "\n  "));
            let note = if out.pic.is_some() { note } else { &text };
            out.prompt(title, label, None, note, None, &no_cursor, look::CONFIRM);
            shown = true;
        }
        // A key held since the menu repeats: only one pressed now counts.
        let events = inputs.events(Duration::from_millis(100), &mut no_cursor).0;
        let pressed = events.into_iter().filter(|e| e.0 != EV_KEY || e.2 == 1).filter_map(|(t, c, v)| key(t, c, v));
        let keys: Vec<Key> = pressed.chain(inputs.term().into_iter().map(term_key)).collect();
        if let Some(k) = keys.iter().find(|k| matches!(k, Key::Boot | Key::Back)) {
            break *k == Key::Boot;
        }
    };
    if let Some(c) = &mut console {
        c.done();
    }
    yes
}

/// Text to read on the screen, from its end, scrolled with the arrows or d-pad and a page at a time, until
/// Enter, Esc or a pad's button; on the console, only printed.
pub fn show(title: &str, head: &str, text: &str) {
    let Some(mut out) = OnScreen::open() else {
        println!("{}", safe(&text.replace('\t', "    ")));
        return;
    };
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
                (EV_KEY, _, 0) => {}
                (EV_KEY, KEY_ESC | KEY_ENTER | KEY_KPENTER | KEY_BACK, _) => break 'read,
                (EV_KEY, pad::SOUTH | pad::EAST | pad::START | pad::R2, _) => break 'read,
                (EV_KEY, KEY_PAGEUP | pad::L1, _) => first = first.saturating_sub(per),
                (EV_KEY, KEY_PAGEDOWN | pad::R1, _) => first += per,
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
        assert_eq!(key(3, 0x10, 1), Some(Key::Right));
        assert_eq!((key(1, 46, 1), key(1, 0x134, 1)), (Some(Key::Shell), Some(Key::Shell)));
        assert_eq!(key(1, 0x110, 1), None);
        let mut d = line::Decoder::default();
        let term = |b: &[u8], d: &mut line::Decoder| d.feed(b).into_iter().map(term_key).collect::<Vec<_>>();
        assert_eq!(
            term(b"\x1b[B\x1bOA\x1b[C\rcex\x10\x1b[5~\x1b", &mut d),
            [Key::Down, Key::Up, Key::Right, Key::Boot, Key::Shell, Key::Edit, Key::Other, Key::Up, Key::First]
        );
        assert_eq!(d.flush().into_iter().map(term_key).collect::<Vec<_>>(), [Key::Back]);
    }

    #[test]
    fn terminal_text() {
        assert_eq!(safe("a\x1b[2Jb\tc\u{9b}d\n"), "a?[2Jb c?d\n");
        assert_eq!(caret("x\x1by", 1, 80), "x\x1b[7m?\x1b[0my");
    }

    #[test]
    fn keymap() {
        let t = |codes: &[(u16, bool)]| codes.iter().filter_map(|&(c, s)| typed(c, s)).collect::<String>();
        assert_eq!(t(&[(25, false), (31, false), (48, false), (24, false), (24, false), (20, false)]), "psboot");
        assert_eq!(t(&[(2, true), (57, false), (11, false), (43, false), (43, true), (53, true)]), "! 0\\|?");
        assert_eq!(t(&[(1, false), (28, false), (58, false)]), "");
    }
}
