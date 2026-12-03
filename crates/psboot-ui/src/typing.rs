//! Text typed in the menu, through one line editor ([`crate::line`]): on the screen from a keyboard, a pad's
//! buttons and the keyboard on the screen; on the serial console from a terminal's keys.
use crate::line::{self, Decoder, Key, Line};
use crate::osk::{Osk, Press};
use crate::pointer::{Act, Cursor};
use crate::{Inputs, Out, QUIET, Raw, TTY, connected, look, pad, quiet, size};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// What a pad's buttons are that differ from one screen to another: l1, r1, and r2 or start (the keyboard
/// on the screen's Done too).
struct Pad {
    l1: Key,
    r1: Key,
    done: Key,
}

/// The keys of a text field on the screen, from all there is to type with.
struct Keys {
    inputs: Inputs,
    cur: Cursor,
    osk: Osk,
    shift: bool,
    ctrl: bool,
    alt: bool,
}

impl Keys {
    fn new(out: &Out) -> Keys {
        Keys {
            inputs: Inputs::new(None),
            cur: out.cursor(),
            osk: Osk::default(),
            shift: false,
            ctrl: false,
            alt: false,
        }
    }

    /// Waits a little for keys; with them, whether the picture is another without one: the pointer moved, the
    /// keyboard on the screen changed, another pad came.
    fn read(&mut self, out: &mut Out, pad: &Pad) -> (Vec<Key>, bool) {
        self.inputs.scan();
        let mut dirty = out.pad(self.inputs.pad());
        let (mut keys, mut press) = (vec![], false);
        let (events, acts) = self.inputs.events(Duration::from_millis(100), &mut self.cur);
        if !acts.is_empty() {
            let (x, y) = (self.cur.x, self.cur.y);
            let hit = out
                .pic
                .as_ref()
                .and_then(|p| p.keys.iter().position(|&(kx, ky, w, h)| x >= kx && x < kx + w && y >= ky && y < ky + h));
            match hit {
                Some(i) if acts.iter().any(|a| matches!(a, Act::Click)) => {
                    self.osk.select(i);
                    press = true;
                }
                _ => out.point(&self.cur),
            }
        }
        for (kind, code, v) in events {
            match (kind, code, v) {
                // Shift, Ctrl, Alt: held.
                (1, 42 | 54, _) => self.shift = v != 0,
                (1, 29 | 97, _) => self.ctrl = v != 0,
                (1, 56 | 100, _) => self.alt = v != 0,
                (1, 0x110..=0x117, _) | (1, _, 0) => {}
                // Back, as Esc.
                (1, 158 | pad::EAST, _) => keys.push(Key::Esc),
                (1, pad::WEST, _) => keys.push(Key::Backspace),
                (1, pad::NORTH, _) => keys.push(Key::Char(' ')),
                (1, pad::L1, _) => keys.push(pad.l1),
                (1, pad::R1, _) => keys.push(pad.r1),
                (1, pad::START | pad::R2, _) => keys.push(pad.done),
                (1, pad::SOUTH, _) => press = true,
                (1, pad::L2, _) => {
                    self.osk.shift = !self.osk.shift;
                    dirty = true;
                }
                (1, c, _) if let Some(k) = line::keyboard(c, self.shift, self.ctrl, self.alt) => keys.push(k),
                // A pad's d-pad.
                _ => {
                    if let Some(k) = crate::key(kind, code, v) {
                        self.osk.step(&k);
                        dirty = true;
                    }
                }
            }
        }
        if press {
            dirty = true;
            match self.osk.press() {
                Press::Char(c) => keys.push(Key::Char(c)),
                Press::Delete => keys.push(Key::Backspace),
                Press::Done => keys.push(pad.done),
                Press::Shift => {}
            }
        }
        (keys, dirty)
    }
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
    if let Some(tty) = screen() {
        let was = QUIET.load(Ordering::Relaxed);
        quiet(true);
        let typed = ask_screen(tty, title, label, note, shown, text);
        quiet(was);
        return typed;
    }
    ask_console(label, note, shown, text)
}

/// The screen's terminal, when there is a screen.
fn screen() -> Option<File> {
    if connected() { OpenOptions::new().write(true).open(TTY).ok() } else { None }
}

fn ask_screen(tty: File, title: &str, label: &str, note: &str, shown: bool, text: &str) -> Option<String> {
    const PAD: Pad = Pad { l1: Key::Left, r1: Key::Right, done: Key::Enter };
    let mut out = Out::open(tty);
    let mut keys = Keys::new(&out);
    let (mut line, mut dirty) = (Line::new(text), true);
    let done = 'ask: loop {
        if dirty {
            let typed = if shown { line.text() } else { "•".repeat(line.text().chars().count()) };
            let hints = if text.is_empty() { look::TYPING } else { look::EDITING };
            out.prompt(title, label, Some((&typed, line.at())), note, Some(&keys.osk), &keys.cur, hints);
        }
        let (typed, moved) = keys.read(&mut out, &PAD);
        dirty = moved || !typed.is_empty();
        for k in typed {
            match k {
                Key::Enter => break 'ask Some(line.text()),
                Key::Esc => break 'ask None,
                // With one line, a keyboard's arrows move on the keyboard on the screen as a pad's do.
                Key::Up => keys.osk.step(&crate::Key::Up),
                Key::Down => keys.osk.step(&crate::Key::Down),
                k => drop(line.key(k)),
            }
        }
    };
    out.done();
    done
}

/// The serial console's keys, from stdin.
#[derive(Default)]
struct Stdin {
    bytes: Decoder,
    keys: VecDeque<Key>,
}

impl Stdin {
    /// The next key; None when there is no more to read.
    fn key(&mut self) -> Option<Key> {
        loop {
            if let Some(k) = self.keys.pop_front() {
                return Some(k);
            }
            let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            // An Esc is the key, not the start of an arrow's, when nothing comes after it for this long.
            match unsafe { libc::poll(&mut fd, 1, if self.bytes.waits() { 50 } else { -1 }) } {
                0 => self.keys.extend(self.bytes.flush()),
                n if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted => return None,
                n if n < 0 => {}
                _ => {
                    let mut b = [0u8; 64];
                    // Not through std's stdin: what it kept of a read, poll would not see.
                    let n = unsafe { libc::read(0, b.as_mut_ptr().cast(), b.len()) };
                    if n <= 0 {
                        return None;
                    }
                    self.keys.extend(self.bytes.feed(&b[..n as usize]));
                }
            }
        }
    }
}

/// A line typed on the serial console after `prompt`, starting as `text`, edited in place; not `shown` for a
/// passphrase. None for Esc, or when stdin ends.
fn read_line(stdin: &mut Stdin, prompt: &str, text: &str, shown: bool) -> Option<String> {
    let _raw = Raw::on(0)?;
    let cols = File::open("/dev/console").map_or(80, |c| size(&c).1);
    let room = cols.saturating_sub(prompt.chars().count());
    let mut line = Line::new(text);
    let mut out = io::stdout();
    loop {
        let (typed, at) = if shown { line::window(&line.text(), line.at(), room) } else { Default::default() };
        // The line again, and the cursor back to the caret.
        let _ = write!(out, "\r{prompt}{typed}\x1b[K\r\x1b[{}C", prompt.chars().count() + at);
        let _ = out.flush();
        let done = match stdin.key() {
            Some(Key::Enter) => Some(line.text()),
            Some(Key::Esc) | None => None,
            Some(k) => {
                line.key(k);
                continue;
            }
        };
        let _ = writeln!(out);
        return done;
    }
}

fn ask_console(label: &str, note: &str, shown: bool, text: &str) -> Option<String> {
    if !note.is_empty() {
        println!("{note}");
    }
    let prompt = format!("{label}: ");
    if unsafe { libc::isatty(0) } == 1 {
        return read_line(&mut Stdin::default(), &prompt, text, shown);
    }
    // Not a terminal: a line as it comes; an empty one keeps `text`.
    if !text.is_empty() {
        println!("Now: {text}\nEnter keeps it, or type it anew.");
    }
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    println!();
    match read {
        Ok(n) if n > 0 => Some(match line.trim_end_matches(['\n', '\r']) {
            "" => text.to_string(),
            l => l.to_string(),
        }),
        _ => None,
    }
}
