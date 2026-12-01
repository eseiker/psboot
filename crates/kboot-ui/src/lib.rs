//! The boot menu: a picture on the framebuffer or through KMS, else text
//! on the console; input from evdev (keyboards, game pads by cable or Bluetooth).
#![allow(clippy::too_many_arguments)]
use kboot_core::{cmdline, log, name};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle, sleep};
use std::time::{Duration, Instant};

mod fb;
mod gfx;
mod kms;
mod look;

const TTY: &str = "/dev/tty0";
const KDFONTOP: libc::Ioctl = 0x4b72;
const EVIOCGRAB: libc::Ioctl = 0x4004_4590;

pub struct Item {
    pub title: String,
    pub root: String,
}

pub enum Choice {
    Boot(usize),
    Shell,
}

/// The menu's modules, loading in the background.
pub struct Screen(JoinHandle<bool>);

/// `load` loads the screen's and the input's drivers; it returns the ones that failed.
pub fn start(load: impl FnOnce() -> Vec<String> + Send + 'static) -> Screen {
    // Kernel messages would write over the menu.
    quiet(true);
    Screen(thread::spawn(move || {
        for m in load() {
            log!("could not load {m}");
        }
        (0..50).any(|_| {
            connected() || {
                sleep(Duration::from_millis(100));
                false
            }
        })
    }))
}

impl Screen {
    /// Whether a TV shows the console.
    pub fn wait(self) -> bool {
        let up = self.0.join().unwrap_or(false);
        if !up {
            quiet(false);
            log!("no screen; no boot menu");
        }
        up
    }
}

static QUIET: AtomicBool = AtomicBool::new(false);

pub fn quiet(on: bool) {
    if QUIET.swap(on, Ordering::Relaxed) != on {
        let _ = fs::write("/proc/sys/kernel/printk", if on { "1" } else { "7" });
    }
}

fn connected() -> bool {
    Path::new("/sys/class/graphics/fb0").exists()
        && fs::read_dir("/sys/class/drm")
            .into_iter()
            .flatten()
            .flatten()
            .any(|c| fs::read_to_string(c.path().join("status")).is_ok_and(|s| s.trim() == "connected"))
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
    First,
    Last,
    Boot,
    Shell,
    Other,
}

/// Linux input event codes.
fn key(kind: u16, code: u16, value: i32) -> Option<Key> {
    match (kind, code, value) {
        // EV_ABS ABS_HAT0Y: the DualSense's d-pad.
        (3, 0x11, -1) => Some(Key::Up),
        (3, 0x11, 1) => Some(Key::Down),
        // EV_KEY, pressed or repeated.
        (1, _, 1 | 2) => Some(match code {
            103 | 0x220 => Key::Up,
            108 | 0x221 => Key::Down,
            102 | 104 => Key::First,
            107 | 109 => Key::Last,
            // Enter, keypad Enter, cross, options.
            28 | 96 | 0x130 | 0x13b => Key::Boot,
            46 => Key::Shell,
            _ => Key::Other,
        }),
        _ => None,
    }
}

struct Inputs(Vec<(PathBuf, File)>);

impl Inputs {
    /// Opens event devices it does not have yet; true when there were new ones.
    fn scan(&mut self) -> bool {
        let mut new = false;
        for e in fs::read_dir("/dev/input").into_iter().flatten().flatten() {
            let p = e.path();
            if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event"))
                || self.0.iter().any(|(q, _)| *q == p)
            {
                continue;
            }
            if let Ok(f) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&p) {
                // Keys stay out of the console underneath.
                unsafe { libc::ioctl(f.as_raw_fd(), EVIOCGRAB, 1) };
                self.0.push((p, f));
                new = true;
            }
        }
        new
    }

    fn keys(&mut self, wait: Duration) -> Vec<Key> {
        let mut fds: Vec<_> =
            self.0.iter().map(|(_, f)| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait.as_millis() as _) };
        let mut out = vec![];
        let mut gone = vec![];
        for (i, (_, f)) in self.0.iter_mut().enumerate() {
            let mut b = [0u8; 24 * 32];
            match f.read(&mut b) {
                Ok(n) => {
                    for e in b[..n].chunks_exact(24) {
                        let u = |i: usize| u16::from_ne_bytes([e[i], e[i + 1]]);
                        let v = i32::from_ne_bytes(e[20..24].try_into().unwrap());
                        out.extend(key(u(16), u(18), v));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => gone.push(i),
            }
        }
        for i in gone.into_iter().rev() {
            self.0.remove(i);
        }
        out
    }
}

fn draw(tty: &mut File, title: &str, items: &[Item], sel: usize, left: Option<u64>, notes: &[String]) {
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
    s += &fit("  Up/Down: choose   Enter, cross or options: boot   c: shell (keyboard)", cols);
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

/// Where the menu goes: a picture on /dev/fb0, else through KMS, else text
/// on the console; <name>.ui=kms tries KMS first, <name>.ui=text only text.
struct Out {
    tty: File,
    pic: Option<(Pixels, gfx::Canvas, gfx::Fonts)>,
}

impl Out {
    fn open(mut tty: File) -> Out {
        let key = format!("{}.ui=", name());
        let ui = cmdline().split_whitespace().find_map(|a| a.strip_prefix(&key).map(String::from));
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
                    return Out { tty, pic: Some((p, gfx::Canvas::new(w, h), gfx::Fonts::new())) };
                }
                Err(e) => log!("no {how} menu: {e}"),
            }
        }
        big_font(&tty);
        let _ = tty.write_all(b"\x1b[2J");
        Out { tty, pic: None }
    }

    fn draw(&mut self, title: &str, items: &[Item], sel: usize, left: Option<u64>, notes: &[String]) {
        match &mut self.pic {
            Some((p, c, f)) => {
                look::frame(c, f, title, items, sel, left, notes);
                p.show(c);
            }
            None => draw(&mut self.tty, title, items, sel, left, notes),
        }
    }

    /// The console back, empty.
    fn done(mut self) {
        self.pic = None;
        let _ = self.tty.write_all(b"\x1b[2J\x1b[H\x1b[?25h");
    }
}

/// Shows the entries until one is picked, or `secs` go by without input.
/// `notes` gives the lines under them, asked again each second.
pub fn choose(title: &str, items: &[Item], default: usize, secs: u64, notes: &dyn Fn() -> Vec<String>) -> Choice {
    let Ok(tty) = OpenOptions::new().write(true).open(TTY) else {
        return Choice::Boot(default);
    };
    let mut out = Out::open(tty);
    let mut inputs = Inputs(vec![]);
    inputs.scan();
    let (start, mut sel, mut counting) = (Instant::now(), default, true);
    let mut shown = None;
    let pick = loop {
        let left = counting.then(|| secs.saturating_sub(start.elapsed().as_secs()));
        if left == Some(0) {
            break Choice::Boot(sel);
        }
        // Each second too, for the notes.
        let now = (sel, left, start.elapsed().as_secs());
        if shown != Some(now) {
            out.draw(title, items, sel, left, &notes());
            shown = Some(now);
        }
        // A pad that just connected counts as input.
        if inputs.scan() {
            counting = false;
        }
        let mut pick = None;
        for k in inputs.keys(Duration::from_millis(100)) {
            counting = false;
            match k {
                Key::Up => sel = sel.saturating_sub(1),
                Key::Down => sel = (sel + 1).min(items.len() - 1),
                Key::First => sel = 0,
                Key::Last => sel = items.len() - 1,
                Key::Boot => pick = Some(Choice::Boot(sel)),
                Key::Shell => pick = Some(Choice::Shell),
                Key::Other => {}
            }
        }
        if let Some(p) = pick {
            break p;
        }
    };
    out.done();
    quiet(false);
    pick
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
        assert_eq!(key(1, 0x133, 1), Some(Key::Other));
    }
}
