//! Text typed in the menu, through one line editor ([`crate::line`]): on the screen from a keyboard, a pad's
//! buttons and the keyboard on the screen; on the serial console from a terminal's keys.
use crate::line::{self, Decoder, History, Key, Line, Lines};
use crate::osk::{Osk, Press};
use crate::pointer::{Act, Cursor};
use crate::{Inputs, Out, QUIET, Raw, TTY, Term, connected, look, pad, quiet, serial, size};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// What a pad's buttons are that differ from one screen to another: l1, r1, select, and r2 or start (the
/// keyboard on the screen's Done too).
struct Pad {
    l1: Key,
    r1: Key,
    select: Option<Key>,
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
    /// Whether the keyboard on the screen is of use: a pad or a pointer did something, and no keyboard typed
    /// since. A screen with room for it shows it whatever this says.
    shown: bool,
}

impl Keys {
    /// `term`: the serial console's keys too.
    fn new(out: &Out, term: Option<Term>) -> Keys {
        Keys {
            inputs: Inputs::new(term),
            cur: out.cursor(),
            osk: Osk::default(),
            shift: false,
            ctrl: false,
            alt: false,
            shown: false,
        }
    }

    /// Waits a little for keys; with them, whether the picture is another without one: the pointer moved, the
    /// keyboard on the screen changed, another pad came.
    fn read(&mut self, out: &mut Out, pad: &Pad) -> (Vec<Key>, bool) {
        self.inputs.scan();
        let was = self.shown;
        let mut dirty = out.pad(self.inputs.pad());
        self.shown |= dirty && self.inputs.pad().is_some();
        let (mut keys, mut press) = (vec![], false);
        let (events, acts) = self.inputs.events(Duration::from_millis(100), &mut self.cur);
        if !acts.is_empty() {
            self.shown = true;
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
            self.shown |= v != 0 && pad::stray(kind, code);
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
                (1, pad::SELECT, _) => keys.extend(pad.select),
                (1, pad::START | pad::R2, _) => keys.push(pad.done),
                (1, pad::SOUTH, _) => press = true,
                (1, pad::L2, _) => {
                    self.osk.shift = !self.osk.shift;
                    dirty = true;
                }
                (1, c, _) if let Some(k) = line::keyboard(c, self.shift, self.ctrl, self.alt) => {
                    self.shown = false;
                    keys.push(k);
                }
                // A pad's d-pad.
                _ => {
                    if let Some(k) = crate::key(kind, code, v) {
                        self.osk.step(&k);
                        dirty = true;
                    }
                }
            }
        }
        let typed = self.inputs.term();
        self.shown &= typed.is_empty();
        keys.extend(typed);
        if press {
            dirty = true;
            match self.osk.press() {
                Press::Char(c) => keys.push(Key::Char(c)),
                Press::Delete => keys.push(Key::Backspace),
                Press::Done => keys.push(pad.done),
                Press::Shift => {}
            }
        }
        (keys, dirty || self.shown != was)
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
    const PAD: Pad = Pad { l1: Key::Left, r1: Key::Right, select: None, done: Key::Enter };
    let mut out = Out::open(tty);
    let mut keys = Keys::new(&out, None);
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

/// How an entry's editor was left.
pub enum Edited {
    /// These lines are to boot.
    Boot(Vec<String>),
    /// The command line was asked for; the lines as they were left.
    Shell(Vec<String>),
    Back,
}

/// An entry to change as GRUB's editor shows one, a command a line, starting as `lines`: on the screen when
/// there is one, else on the serial console. Up and Down go from line to line, Tab completes the word before
/// the caret to what `complete` finds for the line up to there, Ctrl-x or F10 boots, Ctrl-c or F2 asks for the
/// command line when there is one (`shell`), Esc leaves it all. `note` is under the lines until Tab has more
/// than one word to show there.
pub fn edit_entry(
    title: &str,
    head: &str,
    note: &str,
    lines: &[String],
    shell: bool,
    complete: &dyn Fn(&str) -> Vec<String>,
) -> Edited {
    const PAD: Pad = Pad { l1: Key::Left, r1: Key::Right, select: Some(Key::PageDown), done: Key::Boot };
    let on_screen = connected();
    let open = |p| OpenOptions::new().write(true).open(p);
    let Ok(tty) = (if on_screen { open(TTY).or_else(|_| open("/dev/console")) } else { open("/dev/console") }) else {
        return Edited::Back;
    };
    let was = QUIET.load(Ordering::Relaxed);
    quiet(true);
    let mut out = if on_screen { Out::open(tty) } else { Out::text(tty) };
    let mut keys = Keys::new(&out, serial().then(Term::open).flatten());
    let mut lines = Lines::new(lines);
    let (mut note, mut dirty) = (note.to_string(), true);
    let done = 'edit: loop {
        if dirty {
            let osk = keys.shown.then_some(&keys.osk);
            out.entry(title, head, &lines.text(), lines.at(), &note, osk, &keys.cur, shell);
        }
        let (typed, moved) = keys.read(&mut out, &PAD);
        dirty = moved || !typed.is_empty();
        for k in typed {
            match k {
                Key::Boot => break 'edit Edited::Boot(lines.text()),
                Key::Shell if shell => break 'edit Edited::Shell(lines.text()),
                Key::Esc => break 'edit Edited::Back,
                Key::Tab => {
                    let line = lines.line();
                    let found = line.complete(&complete(&line.before()));
                    if !found.is_empty() {
                        note = line::names(&found);
                    }
                }
                k => drop(lines.key(k)),
            }
        }
    };
    out.done();
    quiet(was);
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

    /// A line typed on the serial console after `prompt`, starting as `text`, edited in place; not `shown`
    /// for a passphrase. None for Esc, when stdin ends, and when it is no terminal.
    fn line(
        &mut self,
        prompt: &str,
        text: &str,
        shown: bool,
        history: &mut History,
        complete: &dyn Fn(&str) -> Vec<String>,
    ) -> Option<String> {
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
            let done = match self.key() {
                Some(Key::Enter) => Some(line.text()),
                Some(Key::Esc) | None => None,
                Some(k) => {
                    if let Some(found) = command_key(&mut line, k, history, complete) {
                        let _ = writeln!(out, "\n{found}");
                    }
                    continue;
                }
            };
            let _ = writeln!(out);
            return done;
        }
    }
}

/// A line from stdin that is no terminal, as it comes; None when stdin ends.
fn piped(prompt: &str) -> Option<String> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    println!();
    read.is_ok_and(|n| n > 0).then(|| line.trim_end_matches(['\n', '\r']).to_string())
}

fn ask_console(label: &str, note: &str, shown: bool, text: &str) -> Option<String> {
    if !note.is_empty() {
        println!("{note}");
    }
    let prompt = format!("{label}: ");
    if unsafe { libc::isatty(0) } == 1 {
        return Stdin::default().line(&prompt, text, shown, &mut History::new(), &|_| vec![]);
    }
    if !text.is_empty() {
        println!("Now: {text}\nEnter keeps it, or type it anew.");
    }
    piped(&prompt).map(|l| if l.is_empty() { text.to_string() } else { l })
}

/// A key that changes the line the command line is at: Up and Down for an earlier one, Tab to complete it
/// with what `complete` finds for what is before the caret, Ctrl-c to empty it, else the line's own. Returns
/// what Tab found to choose from, to show.
fn command_key(
    line: &mut Line,
    k: Key,
    history: &mut History,
    complete: &dyn Fn(&str) -> Vec<String>,
) -> Option<String> {
    match k {
        Key::Up | Key::Down => {
            if let Some(l) = history.step(k == Key::Up, &line.text()) {
                line.set(&l, usize::MAX);
            }
        }
        Key::Tab => {
            let found = line.complete(&complete(&line.before()));
            return (!found.is_empty()).then(|| line::names(&found));
        }
        Key::Shell => line.set("", 0),
        k => drop(line.key(k)),
    }
    None
}

/// The lines the command line was given, for as long as psboot runs.
static HISTORY: Mutex<History> = Mutex::new(History::new());

/// The command line's console, as GRUB's: what was typed and what it brought stay over the line being typed.
/// The screen is its own until it is dropped.
pub struct Console {
    title: String,
    prompt: String,
    /// The screen, its keys, and whether the kernel's messages were quiet before. None on the serial
    /// console, where the terminal keeps what was printed.
    screen: Option<(Out, Keys, bool)>,
    rows: Vec<String>,
    /// How many rows back from the last one the screen shows, and how many a page holds.
    back: usize,
    per: usize,
    /// Keys typed after an Enter, before its line was done with.
    ahead: VecDeque<Key>,
    stdin: Stdin,
}

impl Console {
    pub fn open(title: &str) -> Console {
        let screen = screen().map(|tty| {
            let was = QUIET.load(Ordering::Relaxed);
            quiet(true);
            let out = Out::open(tty);
            let keys = Keys::new(&out, None);
            (out, keys, was)
        });
        let prompt = format!("{}> ", psboot_core::name());
        let (rows, ahead, stdin) = Default::default();
        Console { title: title.into(), prompt, screen, rows, back: 0, per: 1, ahead, stdin }
    }

    /// The screen again; `typed`: the line being typed and its caret.
    fn draw(&mut self, typed: Option<(&str, usize)>) {
        if let Some((out, keys, _)) = &mut self.screen {
            let typed = typed.map(|(t, at)| (self.prompt.as_str(), t, at));
            let osk = keys.shown.then_some(&keys.osk);
            self.per = out.console(&self.title, &self.rows, self.back, typed, osk, &keys.cur);
        }
    }

    /// Adds `text` under what is there.
    pub fn print(&mut self, text: &str) {
        let Some((out, ..)) = &mut self.screen else { return println!("{text}") };
        self.rows.extend(out.rows(text));
        // More than anyone scrolls back through.
        self.rows.drain(..self.rows.len().saturating_sub(4000));
        self.back = 0;
        self.draw(None);
    }

    /// A line typed at the prompt, with the earlier ones on Up and Down; Tab completes the word before the
    /// caret to what `complete` finds for the line up to there (whole words to put in its place). None for
    /// Esc, or when a console that is no screen ends.
    pub fn read(&mut self, complete: &dyn Fn(&str) -> Vec<String>) -> Option<String> {
        const PAD: Pad = Pad { l1: Key::PageUp, r1: Key::PageDown, select: Some(Key::Tab), done: Key::Enter };
        let mut history = HISTORY.lock().unwrap();
        // From the last line, wherever Up and Down were left.
        history.push("");
        if self.screen.is_none() {
            let typed = match unsafe { libc::isatty(0) } {
                1 => self.stdin.line(&self.prompt, "", true, &mut history, complete),
                _ => piped(&self.prompt),
            };
            history.push(typed.as_deref().unwrap_or_default().trim());
            return typed;
        }
        let (mut line, mut dirty) = (Line::default(), true);
        loop {
            if dirty {
                self.draw(Some((&line.text(), line.at())));
            }
            let (out, keys, _) = self.screen.as_mut()?;
            let (typed, moved) = keys.read(out, &PAD);
            dirty = moved || !typed.is_empty();
            self.ahead.extend(typed);
            while let Some(k) = self.ahead.pop_front() {
                match k {
                    Key::Enter => {
                        history.push(line.text().trim());
                        self.print(&format!("{}{}", self.prompt, line.text()));
                        return Some(line.text());
                    }
                    Key::Esc => return None,
                    Key::PageUp => self.back = (self.back + self.per).min(self.rows.len().saturating_sub(self.per)),
                    Key::PageDown => self.back = self.back.saturating_sub(self.per),
                    k => {
                        if let Some(found) = command_key(&mut line, k, &mut history, complete) {
                            self.print(&found);
                        }
                    }
                }
            }
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Some((out, _, was)) = self.screen.take() {
            out.done();
            quiet(was);
        }
    }
}
