//! The boot menu on the TV: amdgpu's console, input from evdev (USB
//! keyboards, DualSense by cable or Bluetooth).
use ps5_common::kmod;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle, sleep};
use std::time::{Duration, Instant};

const LIST: &str = "stage1.list";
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

pub fn start() -> Option<Screen> {
    if !Path::new(kmod::DIR).join(LIST).exists() {
        return None;
    }
    // Kernel messages would write over the menu.
    quiet(true);
    Some(Screen(thread::spawn(|| {
        for m in kmod::load(LIST) {
            log!("could not load {m}");
        }
        (0..50).any(|_| {
            connected() || {
                sleep(Duration::from_millis(100));
                false
            }
        })
    })))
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
            .any(|c| {
                fs::read_to_string(c.path().join("status")).is_ok_and(|s| s.trim() == "connected")
            })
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
    let op = FontOp {
        op: 2,
        flags: 0,
        width: 0,
        height: 0,
        charcount: 0,
        data: c"TER16x32".as_ptr().cast(),
    };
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
            if !p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("event"))
                || self.0.iter().any(|(q, _)| *q == p)
            {
                continue;
            }
            if let Ok(f) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&p)
            {
                // Keys stay out of the console underneath.
                unsafe { libc::ioctl(f.as_raw_fd(), EVIOCGRAB, 1) };
                self.0.push((p, f));
                new = true;
            }
        }
        new
    }

    fn keys(&mut self, wait: Duration) -> Vec<Key> {
        let mut fds: Vec<_> = self
            .0
            .iter()
            .map(|(_, f)| libc::pollfd {
                fd: f.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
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

/// The kernel's Bluetooth and input messages, for the menu's last lines.
struct Kmsg(Option<File>, Vec<String>);

impl Kmsg {
    fn open() -> Kmsg {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/kmsg");
        Kmsg(f.ok(), vec![])
    }

    fn read(&mut self) {
        let Some(f) = self.0.as_mut() else { return };
        let mut b = [0u8; 2048];
        loop {
            match f.read(&mut b) {
                Ok(n) if n > 0 => {
                    let rec = String::from_utf8_lossy(&b[..n]);
                    let msg = rec
                        .split_once(';')
                        .map_or("", |(_, m)| m)
                        .lines()
                        .next()
                        .unwrap_or("");
                    let want = ["Bluetooth", "btusb", "btmtk", "hidp", "playstation", "hci0"];
                    if want.iter().any(|w| msg.contains(w)) {
                        self.1.push(msg.to_string());
                        if self.1.len() > 3 {
                            self.1.remove(0);
                        }
                    }
                }
                // EPIPE: records went by; the next read goes on.
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) => {}
                _ => return,
            }
        }
    }
}

fn draw(tty: &mut File, items: &[Item], sel: usize, left: Option<u64>, notes: &[String]) {
    let (rows, cols) = size(tty);
    let w = cols.saturating_sub(4).max(20);
    let room = rows.saturating_sub(10 + notes.len()).max(1);
    let top = sel
        .saturating_sub(room - 1)
        .min(items.len().saturating_sub(room));
    let fit = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let mut s = String::from("\x1b[H\x1b[?25l\n  ps5-bootc\x1b[K\n\x1b[K\n");
    let rw = items
        .iter()
        .map(|i| i.root.chars().count())
        .max()
        .unwrap_or(0)
        .min(w / 3);
    for (i, it) in items.iter().enumerate().skip(top).take(room) {
        let line = format!(
            " {:<tw$}  {:>rw$} ",
            fit(&it.title, w - rw - 4),
            fit(&it.root, rw),
            tw = w - rw - 4
        );
        let mark = if i == sel { "\x1b[7m" } else { "" };
        s += &format!("  {mark}{line}\x1b[0m\x1b[K\n");
    }
    s += "\x1b[K\n";
    s += &fit(
        "  Up/Down: choose   Enter, cross or options: boot   c: shell (keyboard)",
        cols,
    );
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

/// Shows the entries until one is picked, or `secs` go by without input.
pub fn choose(items: &[Item], default: usize, secs: u64) -> Choice {
    let Ok(mut tty) = OpenOptions::new().write(true).open(TTY) else {
        return Choice::Boot(default);
    };
    big_font(&tty);
    let _ = tty.write_all(b"\x1b[2J");
    let mut kmsg = Kmsg::open();
    let mut inputs = Inputs(vec![]);
    inputs.scan();
    let (start, mut sel, mut counting) = (Instant::now(), default, true);
    let mut shown = None;
    loop {
        let left = counting.then(|| secs.saturating_sub(start.elapsed().as_secs()));
        if left == Some(0) {
            break;
        }
        // Each second too, for Bluetooth's status.
        let now = (sel, left, start.elapsed().as_secs());
        if shown != Some(now) {
            kmsg.read();
            let bt = crate::bt::status();
            let failed = crate::bt::failed();
            let notes: Vec<String> = (!bt.is_empty())
                .then(|| format!("Bluetooth: {bt}"))
                .into_iter()
                .chain(kmsg.1.iter().filter(|_| failed).cloned())
                .chain(crate::bt::trace())
                .collect();
            draw(&mut tty, items, sel, left, &notes);
            shown = Some(now);
        }
        // A pad that just connected counts as input.
        if inputs.scan() {
            counting = false;
        }
        for k in inputs.keys(Duration::from_millis(100)) {
            counting = false;
            match k {
                Key::Up => sel = sel.saturating_sub(1),
                Key::Down => sel = (sel + 1).min(items.len() - 1),
                Key::First => sel = 0,
                Key::Last => sel = items.len() - 1,
                Key::Boot => return done(&mut tty, Choice::Boot(sel)),
                Key::Shell => return done(&mut tty, Choice::Shell),
                Key::Other => {}
            }
        }
    }
    done(&mut tty, Choice::Boot(sel))
}

fn done(tty: &mut File, c: Choice) -> Choice {
    let _ = tty.write_all(b"\x1b[2J\x1b[H\x1b[?25h");
    quiet(false);
    c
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
