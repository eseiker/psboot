//! A line being typed with GRUB's (and readline's) keys, apart from where the keys come from and where it is
//! drawn; with history, Tab completion and a terminal's window on a long line.
use crate::evdev::*;
use crate::keymap;

/// A key of a text field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
    Backspace,
    Delete,
    /// Ctrl-k, Ctrl-u and Ctrl-w cut; Ctrl-y puts what was cut last back.
    KillEnd,
    KillStart,
    KillWord,
    Yank,
    /// These and the ones after are not the line's own: [`Line::key`] leaves them to whoever shows the line.
    Up,
    Down,
    PageUp,
    PageDown,
    Tab,
    Enter,
    Esc,
    /// Ctrl-x or F10: GRUB's key to boot what is edited.
    Boot,
    /// Ctrl-c or F2: GRUB's key for its command line.
    Shell,
}

/// Ctrl and a letter, as GRUB has them; a terminal sends Tab, Enter and Backspace as such too.
fn ctrl(c: char) -> Option<Key> {
    Some(match c {
        'a' => Key::Home,
        'e' => Key::End,
        'b' => Key::Left,
        'f' => Key::Right,
        'd' => Key::Delete,
        'h' => Key::Backspace,
        'k' => Key::KillEnd,
        'u' => Key::KillStart,
        'w' => Key::KillWord,
        'y' => Key::Yank,
        'p' => Key::Up,
        'n' => Key::Down,
        'i' => Key::Tab,
        'j' | 'm' => Key::Enter,
        'x' => Key::Boot,
        'c' => Key::Shell,
        _ => return None,
    })
}

/// The modifiers held, and Caps Lock.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub altgr: bool,
    pub caps: bool,
}

/// A keyboard's key, by Linux's code for it, with the modifiers held.
pub fn keyboard(code: u16, m: Mods) -> Option<Key> {
    let (alt, word) = (m.alt, m.ctrl || m.alt);
    Some(match code {
        KEY_ESC => Key::Esc,
        KEY_BACKSPACE if alt => Key::KillWord,
        KEY_BACKSPACE => Key::Backspace,
        KEY_TAB => Key::Tab,
        KEY_ENTER | KEY_KPENTER => Key::Enter,
        KEY_F2 => Key::Shell,
        KEY_F10 => Key::Boot,
        KEY_HOME => Key::Home,
        KEY_UP => Key::Up,
        KEY_PAGEUP => Key::PageUp,
        KEY_LEFT if word => Key::WordLeft,
        KEY_LEFT => Key::Left,
        KEY_RIGHT if word => Key::WordRight,
        KEY_RIGHT => Key::Right,
        KEY_END => Key::End,
        KEY_DOWN => Key::Down,
        KEY_PAGEDOWN => Key::PageDown,
        KEY_DELETE => Key::Delete,
        _ if m.ctrl => return ctrl(keymap::typed(code, false, false, false)?),
        _ => match (alt, keymap::typed(code, m.shift, m.altgr, m.caps)?) {
            (false, c) => Key::Char(c),
            (true, 'b') => Key::WordLeft,
            (true, 'f') => Key::WordRight,
            (true, _) => return None,
        },
    })
}

/// A terminal's bytes as keys. An escape sequence may come in parts: what may be the start of one is kept
/// until more comes, or until [`Decoder::flush`] says that none did.
#[derive(Default)]
pub struct Decoder(Vec<u8>);

impl Decoder {
    pub fn feed(&mut self, b: &[u8]) -> Vec<Key> {
        self.0.extend_from_slice(b);
        let (mut keys, mut i) = (vec![], 0);
        while let Some((k, n)) = one(&self.0[i..]) {
            keys.extend(k);
            i += n;
        }
        self.0.drain(..i);
        keys
    }

    /// Whether it has the start of something, and waits for the rest.
    pub fn waits(&self) -> bool {
        !self.0.is_empty()
    }

    /// Nothing more came: an Esc alone was the key.
    pub fn flush(&mut self) -> Vec<Key> {
        let esc = self.0 == [0x1b];
        self.0.clear();
        if esc { vec![Key::Esc] } else { vec![] }
    }
}

/// What `b` starts with, and how many bytes that is: a key, or bytes that are none. None when `b` is empty or
/// may be the start of more.
fn one(b: &[u8]) -> Option<(Option<Key>, usize)> {
    Some(match b {
        [] | [0x1b] | [0x1b, b'[' | b'O'] | [0x1b, b'[', b'['] => return None,
        // The Linux console's F1 to F5.
        [0x1b, b'[', b'[', c, ..] => ((*c == b'B').then_some(Key::Shell), 4),
        // Parameters, then the byte that says what it is.
        [0x1b, b'[', rest @ ..] => match rest.iter().position(|c| !(0x30..=0x3f).contains(c)) {
            Some(n) => (csi(&rest[..n], rest[n]), 3 + n),
            None if rest.len() < 16 => return None,
            None => (None, b.len()),
        },
        [0x1b, b'O', c, ..] => (csi(b"", *c), 3),
        [0x1b, 0x1b, ..] => (Some(Key::Esc), 1),
        // Alt and a key.
        [0x1b, b'b', ..] => (Some(Key::WordLeft), 2),
        [0x1b, b'f', ..] => (Some(Key::WordRight), 2),
        [0x1b, 0x7f, ..] => (Some(Key::KillWord), 2),
        [0x1b, _, ..] => (None, 2),
        [0x7f, ..] => (Some(Key::Backspace), 1),
        [c @ 1..=26, ..] => (ctrl((c + 0x60) as char), 1),
        [c, ..] => {
            let n = match c {
                0x20..=0x7e => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => return Some((None, 1)),
            };
            match std::str::from_utf8(b.get(..n)?) {
                Ok(s) => (s.chars().next().map(Key::Char), n),
                Err(_) => (None, 1),
            }
        }
    })
}

/// The key of an escape sequence: its parameters and last byte.
fn csi(params: &[u8], last: u8) -> Option<Key> {
    // With Ctrl or Alt.
    let word = params.ends_with(b";5") || params.ends_with(b";3");
    Some(match (last, params) {
        (b'A', _) => Key::Up,
        (b'B', _) => Key::Down,
        (b'C', _) if word => Key::WordRight,
        (b'C', _) => Key::Right,
        (b'D', _) if word => Key::WordLeft,
        (b'D', _) => Key::Left,
        (b'H', _) | (b'~', b"1" | b"7") => Key::Home,
        (b'F', _) | (b'~', b"4" | b"8") => Key::End,
        (b'~', b"3") => Key::Delete,
        (b'~', b"5") => Key::PageUp,
        (b'~', b"6") => Key::PageDown,
        // F2, F10.
        (b'Q', _) | (b'~', b"12") => Key::Shell,
        (b'~', b"21") => Key::Boot,
        _ => return None,
    })
}

#[derive(Clone, Debug, Default)]
pub struct Line {
    text: Vec<char>,
    /// The caret: how many chars are before it.
    at: usize,
    /// What was cut last.
    killed: Vec<char>,
}

impl Line {
    /// `text` with the caret after it.
    pub fn new(text: &str) -> Line {
        let text: Vec<char> = text.chars().collect();
        Line { at: text.len(), text, killed: vec![] }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn at(&self) -> usize {
        self.at
    }

    /// Whether the caret is after all of it.
    pub fn at_end(&self) -> bool {
        self.at == self.text.len()
    }

    /// Another text in its place, the caret at char `at` or after it; what was cut stays.
    pub fn set(&mut self, text: &str, at: usize) {
        self.text = text.chars().collect();
        self.at = at.min(self.text.len());
    }

    /// What is before the caret.
    pub fn before(&self) -> String {
        self.text[..self.at].iter().collect()
    }

    /// Cuts the line at the caret: what was after it.
    pub fn split(&mut self) -> String {
        self.text.split_off(self.at).into_iter().collect()
    }

    /// Where the word before the caret starts; words are what spaces part.
    fn word_left(&self) -> usize {
        let space = |c: &char| c.is_whitespace();
        let end = self.text[..self.at].iter().rposition(|c| !space(c)).map_or(0, |i| i + 1);
        self.text[..end].iter().rposition(space).map_or(0, |i| i + 1)
    }

    /// Where the word after the caret ends.
    fn word_right(&self) -> usize {
        let space = |c: &char| c.is_whitespace();
        let rest = &self.text[self.at..];
        let start = rest.iter().position(|c| !space(c)).unwrap_or(rest.len());
        self.at + start + rest[start..].iter().position(space).unwrap_or(rest.len() - start)
    }

    fn cut(&mut self, from: usize, to: usize) {
        if from < to {
            self.killed = self.text.drain(from..to).collect();
        }
        self.at = from;
    }

    /// Does what `k` does to a line; false for a key that is not the line's own.
    pub fn key(&mut self, k: Key) -> bool {
        let end = self.text.len();
        match k {
            Key::Char(c) => {
                self.text.insert(self.at, c);
                self.at += 1;
            }
            Key::Left => self.at = self.at.saturating_sub(1),
            Key::Right => self.at = (self.at + 1).min(end),
            Key::WordLeft => self.at = self.word_left(),
            Key::WordRight => self.at = self.word_right(),
            Key::Home => self.at = 0,
            Key::End => self.at = end,
            Key::Backspace if self.at > 0 => {
                self.at -= 1;
                self.text.remove(self.at);
            }
            Key::Delete if self.at < end => drop(self.text.remove(self.at)),
            Key::Backspace | Key::Delete => {}
            Key::KillEnd => self.cut(self.at, end),
            Key::KillStart => self.cut(0, self.at),
            Key::KillWord => self.cut(self.word_left(), self.at),
            Key::Yank => {
                self.text.splice(self.at..self.at, self.killed.iter().copied());
                self.at += self.killed.len();
            }
            _ => return false,
        }
        true
    }

    /// Tab: the word before the caret becomes as much as all of `found` start with; when it is one, all of it,
    /// and a space unless more is to come after it (a directory's /, a key's =). Returns `found` when it is
    /// more than one, to show.
    pub fn complete(&mut self, found: &[String]) -> Vec<String> {
        let Some(first) = found.first() else { return vec![] };
        let mut common: Vec<char> = first.chars().collect();
        for f in &found[1..] {
            common.truncate(common.iter().zip(f.chars()).take_while(|(a, b)| **a == *b).count());
        }
        if found.len() == 1 && !first.ends_with(['/', '=']) {
            common.push(' ');
        }
        let start = self.text[..self.at].iter().rposition(|c| c.is_whitespace()).map_or(0, |i| i + 1);
        if common.len() >= self.at - start {
            let n = common.len();
            self.text.splice(start..self.at, common);
            self.at = start + n;
        }
        if found.len() > 1 { found.to_vec() } else { vec![] }
    }
}

/// Lines edited as one text, as GRUB's editor of a menu entry has them: the caret goes from one to another,
/// Enter cuts a line in two, and deleting at an end of one joins two.
#[derive(Clone, Debug)]
pub struct Lines {
    lines: Vec<String>,
    /// The line the caret is in, and that line as it is typed.
    cur: usize,
    line: Line,
}

impl Lines {
    /// The caret after the first line.
    pub fn new(lines: &[String]) -> Lines {
        let lines = if lines.is_empty() { vec![String::new()] } else { lines.to_vec() };
        Lines { line: Line::new(&lines[0]), lines, cur: 0 }
    }

    pub fn text(&self) -> Vec<String> {
        let mut lines = self.lines.clone();
        lines[self.cur] = self.line.text();
        lines
    }

    /// The line the caret is in, and the char it is at.
    pub fn at(&self) -> (usize, usize) {
        (self.cur, self.line.at())
    }

    /// The line the caret is in, for Tab.
    pub fn line(&mut self) -> &mut Line {
        &mut self.line
    }

    /// The caret to line `to`, at char `at` or after its last.
    fn go(&mut self, to: usize, at: usize) {
        self.lines[self.cur] = self.line.text();
        self.cur = to;
        self.line.set(&self.lines[to], at);
    }

    /// Does what `k` does to the text; false for a key that is not its own. PageUp and PageDown are the line
    /// before and after, round: a pad has one button for it.
    pub fn key(&mut self, k: Key) -> bool {
        let (n, cur, at) = (self.lines.len(), self.cur, self.line.at());
        let (first, last) = (cur == 0, cur + 1 == n);
        match k {
            Key::Up if !first => self.go(cur - 1, at),
            Key::Down if !last => self.go(cur + 1, at),
            Key::Up | Key::Down => {}
            Key::PageUp => self.go((cur + n - 1) % n, usize::MAX),
            Key::PageDown => self.go((cur + 1) % n, usize::MAX),
            Key::Left if at == 0 && !first => self.go(cur - 1, usize::MAX),
            Key::Right if self.line.at_end() && !last => self.go(cur + 1, 0),
            Key::Enter => {
                let rest = self.line.split();
                self.lines.insert(cur + 1, rest);
                self.go(cur + 1, 0);
            }
            Key::Backspace if at == 0 && !first => {
                self.lines.remove(cur);
                self.cur -= 1;
                let before = &self.lines[self.cur];
                self.line.set(&format!("{before}{}", self.line.text()), before.chars().count());
            }
            Key::Delete | Key::KillEnd if self.line.at_end() && !last => {
                let next = self.lines.remove(cur + 1);
                self.line.set(&format!("{}{next}", self.line.text()), at);
            }
            k => return self.line.key(k),
        }
        true
    }
}

/// What Tab found, to show: each without the directories before its name.
pub fn names(found: &[String]) -> String {
    let name = |f: &String| f[f.trim_end_matches('/').rfind('/').map_or(0, |i| i + 1)..].to_string();
    found.iter().map(name).collect::<Vec<_>>().join("  ")
}

/// Earlier lines, and where Up and Down are among them.
#[derive(Default)]
pub struct History {
    lines: Vec<String>,
    at: usize,
    /// The line that was being typed when Up left it.
    draft: String,
}

impl History {
    pub const fn new() -> History {
        History { lines: Vec::new(), at: 0, draft: String::new() }
    }

    /// A line that was entered; Up starts from it. One that is empty, or the last one again, only does that.
    pub fn push(&mut self, line: &str) {
        if !line.is_empty() && self.lines.last().map(String::as_str) != Some(line) {
            self.lines.push(line.to_string());
        }
        self.at = self.lines.len();
    }

    /// Up (`older`) or Down from `now`, the line as it is: the line to show in its place; None at either end.
    pub fn step(&mut self, older: bool, now: &str) -> Option<String> {
        let at = if older { self.at.checked_sub(1)? } else { self.at + 1 };
        if at > self.lines.len() {
            return None;
        }
        if self.at == self.lines.len() {
            self.draft = now.to_string();
        }
        self.at = at;
        Some(self.lines.get(at).unwrap_or(&self.draft).clone())
    }
}

/// As much of `text` as `width` columns hold, around the caret at char `at`, with < and > where it is cut; and
/// the caret's column in it.
pub fn window(text: &str, at: usize, width: usize) -> (String, usize) {
    let cs: Vec<char> = text.chars().collect();
    // A column for the caret after the last char.
    let w = width.max(8) - 1;
    if cs.len() <= w {
        return (text.to_string(), at);
    }
    let first = at.saturating_sub(w * 3 / 4).min(cs.len() - w);
    let mut shown = cs[first..first + w].to_vec();
    if first > 0 {
        shown[0] = '<';
    }
    if first + w < cs.len() {
        shown[w - 1] = '>';
    }
    (shown.into_iter().collect(), at - first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(l: &mut Line, s: &str) {
        s.chars().for_each(|c| assert!(l.key(Key::Char(c))));
    }

    #[test]
    fn moves_and_deletes() {
        let mut l = Line::new("root=UUID=1 quiet");
        assert_eq!((l.at(), l.at_end()), (17, true));
        for (k, at) in [
            (Key::WordLeft, 12),
            (Key::WordLeft, 0),
            (Key::Left, 0),
            (Key::WordRight, 11),
            (Key::Right, 12),
            (Key::End, 17),
            (Key::Right, 17),
            (Key::WordRight, 17),
            (Key::Home, 0),
        ] {
            assert!(l.key(k));
            assert_eq!(l.at(), at, "{k:?}");
        }
        assert!(l.key(Key::Backspace) && l.key(Key::Delete));
        assert_eq!(l.text(), "oot=UUID=1 quiet");
        l.key(Key::End);
        assert!(l.key(Key::Delete) && l.key(Key::Backspace));
        typed(&mut l, "t é");
        assert_eq!((l.text().as_str(), l.at()), ("oot=UUID=1 quiet é", 18));
        assert_eq!(l.before(), l.text());
        // Not the line's own.
        for k in [Key::Up, Key::Down, Key::PageUp, Key::PageDown, Key::Tab, Key::Enter, Key::Esc, Key::Boot, Key::Shell]
        {
            assert!(!l.key(k), "{k:?}");
        }
        assert_eq!(l.text(), "oot=UUID=1 quiet é");
    }

    #[test]
    fn kills_and_yanks() {
        let mut l = Line::new("linux /vmlinuz  rw quiet");
        l.key(Key::KillWord);
        assert_eq!(l.text(), "linux /vmlinuz  rw ");
        // The spaces before the caret go with the word before them.
        l.key(Key::KillWord);
        assert_eq!((l.text().as_str(), l.at()), ("linux /vmlinuz  ", 16));
        l.key(Key::Home);
        l.key(Key::Yank);
        assert_eq!((l.text().as_str(), l.at()), ("rw linux /vmlinuz  ", 3));
        l.key(Key::KillStart);
        assert_eq!((l.text().as_str(), l.at()), ("linux /vmlinuz  ", 0));
        // Nothing to cut: what was cut before stays.
        l.key(Key::KillStart);
        l.key(Key::WordRight);
        l.key(Key::KillEnd);
        assert_eq!(l.text(), "linux");
        l.key(Key::Yank);
        l.key(Key::Yank);
        assert_eq!(l.text(), "linux /vmlinuz   /vmlinuz  ");
        // Another text in the same field: what was cut goes there.
        l.set("initrd", 99);
        l.key(Key::Yank);
        assert_eq!(l.text(), "initrd /vmlinuz  ");
        l.set("a b", 1);
        assert_eq!((l.split().as_str(), l.text().as_str(), l.at()), (" b", "a", 1));
    }

    #[test]
    fn keyboard_keys() {
        let keyboard = |code, shift, ctrl, alt| keyboard(code, Mods { shift, ctrl, alt, ..Default::default() });
        let plain = |code| keyboard(code, false, false, false);
        let with_ctrl = |code| keyboard(code, false, true, false);
        assert_eq!((plain(30), keyboard(30, true, false, false)), (Some(Key::Char('a')), Some(Key::Char('A'))));
        // Ctrl-a e b f d h k u w y p n x c.
        let keys = [
            (30, Key::Home),
            (18, Key::End),
            (48, Key::Left),
            (33, Key::Right),
            (32, Key::Delete),
            (35, Key::Backspace),
            (37, Key::KillEnd),
            (22, Key::KillStart),
            (17, Key::KillWord),
            (21, Key::Yank),
            (25, Key::Up),
            (49, Key::Down),
            (45, Key::Boot),
            (46, Key::Shell),
        ];
        for (code, k) in keys {
            assert_eq!(with_ctrl(code), Some(k));
            assert_eq!(keyboard(code, true, true, false), Some(k));
        }
        // Ctrl-q is nothing, and types nothing.
        assert_eq!(with_ctrl(16), None);
        assert_eq!(
            (plain(105), with_ctrl(105), with_ctrl(106)),
            (Some(Key::Left), Some(Key::WordLeft), Some(Key::WordRight))
        );
        let with_alt = |code| keyboard(code, false, false, true);
        assert_eq!(
            (with_alt(48), with_alt(33), with_alt(14)),
            (Some(Key::WordLeft), Some(Key::WordRight), Some(Key::KillWord))
        );
        assert_eq!((with_alt(30), with_alt(106)), (None, Some(Key::WordRight)));
        assert_eq!(
            (plain(60), plain(68), plain(15), plain(96)),
            (Some(Key::Shell), Some(Key::Boot), Some(Key::Tab), Some(Key::Enter))
        );
        assert_eq!(
            (plain(104), plain(109), plain(111), plain(1)),
            (Some(Key::PageUp), Some(Key::PageDown), Some(Key::Delete), Some(Key::Esc))
        );
        // Shift, and a key that types nothing.
        assert_eq!((plain(42), plain(58)), (None, None));
        // Caps Lock and Shift.
        let caps = |code, shift| super::keyboard(code, Mods { shift, caps: true, ..Default::default() });
        assert_eq!(
            (caps(30, false), caps(30, true), caps(2, false)),
            (Some(Key::Char('A')), Some(Key::Char('a')), Some(Key::Char('1')))
        );
    }

    #[test]
    fn terminal_keys() {
        let mut d = Decoder::default();
        assert_eq!(
            d.feed(b"a\x01\x05\x0b\x15\x17\x19\x18\x03"),
            [
                Key::Char('a'),
                Key::Home,
                Key::End,
                Key::KillEnd,
                Key::KillStart,
                Key::KillWord,
                Key::Yank,
                Key::Boot,
                Key::Shell
            ]
        );
        assert_eq!(
            d.feed(b"\x02\x06\x04\x08\x7f\x10\x0e\t\r\n"),
            [
                Key::Left,
                Key::Right,
                Key::Delete,
                Key::Backspace,
                Key::Backspace,
                Key::Up,
                Key::Down,
                Key::Tab,
                Key::Enter,
                Key::Enter
            ]
        );
        assert_eq!(
            d.feed(b"\x1b[A\x1bOB\x1b[C\x1b[D\x1b[H\x1b[F\x1b[1~\x1b[4~\x1b[3~\x1b[5~\x1b[6~"),
            [
                Key::Up,
                Key::Down,
                Key::Right,
                Key::Left,
                Key::Home,
                Key::End,
                Key::Home,
                Key::End,
                Key::Delete,
                Key::PageUp,
                Key::PageDown
            ]
        );
        assert_eq!(
            d.feed(b"\x1b[1;5D\x1b[1;3C\x1bb\x1bf\x1b\x7f"),
            [Key::WordLeft, Key::WordRight, Key::WordLeft, Key::WordRight, Key::KillWord]
        );
        // F2 and F10, as xterm, others and the Linux console send them.
        assert_eq!(d.feed(b"\x1bOQ\x1b[12~\x1b[[B\x1b[21~"), [Key::Shell, Key::Shell, Key::Shell, Key::Boot]);
        // Ones that are no key here: F5, the Linux console's F1, Alt-x, Ctrl-q, NUL.
        assert_eq!(d.feed(b"\x1b[15~\x1b[[A\x1bx\x11\x00z"), [Key::Char('z')]);
        assert!(!d.waits());
    }

    #[test]
    fn terminal_keys_in_parts() {
        let mut d = Decoder::default();
        assert_eq!(d.feed(b"x\x1b"), [Key::Char('x')]);
        assert!(d.waits());
        assert_eq!(d.feed(b"["), []);
        assert_eq!(d.feed(b"1;"), []);
        assert_eq!(d.feed(b"5Cy"), [Key::WordRight, Key::Char('y')]);
        // Esc alone, once nothing follows it; Esc twice.
        assert_eq!(d.feed(b"\x1b"), []);
        assert_eq!((d.flush(), d.waits()), (vec![Key::Esc], false));
        assert_eq!(d.feed(b"\x1b\x1b"), [Key::Esc]);
        assert_eq!(d.flush(), [Key::Esc]);
        // Half a sequence is nothing.
        assert_eq!(d.feed(b"\x1b[1"), []);
        assert_eq!(d.flush(), []);
        // UTF-8 in parts, and bytes that are not.
        assert_eq!(d.feed(b"\xc3"), []);
        assert_eq!(d.feed(b"\xa9\xe2\x82"), [Key::Char('é')]);
        assert_eq!(d.feed(b"\xac\xff\xc3(\x80"), [Key::Char('€'), Key::Char('(')]);
        // A sequence without an end does not grow for ever.
        assert_eq!(d.feed(&[b"\x1b[".as_slice(), &[b'1'; 40]].concat()), []);
        assert!(!d.waits());
    }

    #[test]
    fn completes() {
        let found = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut l = Line::new("li");
        assert_eq!(l.complete(&found(&["linux"])), Vec::<String>::new());
        assert_eq!(l.text(), "linux ");
        typed(&mut l, "/boot/vm");
        let two = found(&["/boot/vmlinuz-6.17", "/boot/vmlinuz-6.18"]);
        assert_eq!(l.complete(&two), two);
        assert_eq!((l.text().as_str(), l.at_end()), ("linux /boot/vmlinuz-6.1", true));
        assert_eq!(names(&two), "vmlinuz-6.17  vmlinuz-6.18");
        // None found, and found ones that all start with less than is typed.
        assert_eq!(l.complete(&[]), Vec::<String>::new());
        l.complete(&found(&["/boot/a", "/boot/b"]));
        assert_eq!(l.text(), "linux /boot/vmlinuz-6.1");
        // In the middle of a line; no space after a directory or a key.
        l.set("root LA x", 7);
        l.complete(&found(&["LABEL="]));
        assert_eq!((l.text().as_str(), l.at()), ("root LABEL= x", 11));
        l.set("cd /bo", 6);
        l.complete(&found(&["/boot/"]));
        assert_eq!(l.text(), "cd /boot/");
        assert_eq!(names(&found(&["/boot/efi/", "/boot/loader/", "/", "help"])), "efi/  loader/  /  help");
    }

    #[test]
    fn lines() {
        let entry = ["linux /vmlinuz rw".to_string(), "initrd /initrd.img".into()];
        let mut l = Lines::new(&entry);
        assert_eq!((l.at(), l.text()), ((0, 17), entry.to_vec()));
        // Up and Down keep the column where the line is long enough, and stop at the first and last line.
        for (k, at) in [
            (Key::Up, (0, 17)),
            (Key::Down, (1, 17)),
            (Key::End, (1, 18)),
            (Key::Down, (1, 18)),
            (Key::Up, (0, 17)),
            (Key::Right, (1, 0)),
            (Key::Left, (0, 17)),
            (Key::PageUp, (1, 18)),
            (Key::PageDown, (0, 17)),
            (Key::PageDown, (1, 18)),
        ] {
            assert!(l.key(k));
            assert_eq!(l.at(), at, "{k:?}");
        }
        // Enter cuts the line at the caret; Backspace at the start of one and Delete at the end join two.
        l.key(Key::WordLeft);
        l.key(Key::Enter);
        assert_eq!((l.at(), l.text()), ((2, 0), vec![entry[0].clone(), "initrd ".into(), "/initrd.img".into()]));
        l.key(Key::Backspace);
        assert_eq!((l.at(), l.text()), ((1, 7), entry.to_vec()));
        l.key(Key::Home);
        l.key(Key::Backspace);
        assert_eq!((l.at(), l.text()), ((0, 17), vec!["linux /vmlinuz rwinitrd /initrd.img".to_string()]));
        l.key(Key::Enter);
        l.key(Key::Up);
        l.key(Key::End);
        for k in [Key::Delete, Key::Enter, Key::Left, Key::KillEnd] {
            l.key(k);
            assert_eq!(l.text().concat(), "linux /vmlinuz rwinitrd /initrd.img", "{k:?}");
        }
        assert_eq!(l.at(), (0, 17));
        // The line's own keys, what was cut going from one line to another; the others are not its own.
        l.key(Key::KillWord);
        typed(l.line(), "quiet");
        l.key(Key::Enter);
        l.key(Key::Yank);
        assert_eq!(l.text(), ["linux /vmlinuz quiet", "rwinitrd /initrd.img"]);
        for k in [Key::Tab, Key::Esc, Key::Boot, Key::Shell] {
            assert!(!l.key(k), "{k:?}");
        }
        // Nothing to edit is one empty line; at the ends, the keys that join do nothing.
        let mut none = Lines::new(&[]);
        for k in [Key::Backspace, Key::Delete, Key::KillEnd, Key::Left, Key::Right, Key::Up, Key::PageDown] {
            assert!(none.key(k));
        }
        assert_eq!((none.at(), none.text()), ((0, 0), vec![String::new()]));
    }

    #[test]
    fn history() {
        let mut h = History::new();
        assert_eq!((h.step(true, "x"), h.step(false, "x")), (None, None));
        for l in ["ls", "", "root LABEL=a", "root LABEL=a", "boot"] {
            h.push(l);
        }
        assert_eq!(h.step(true, "li").as_deref(), Some("boot"));
        assert_eq!(h.step(true, "boot").as_deref(), Some("root LABEL=a"));
        assert_eq!(h.step(true, "root LABEL=a").as_deref(), Some("ls"));
        assert_eq!(h.step(true, "ls"), None);
        assert_eq!(h.step(false, "ls").as_deref(), Some("root LABEL=a"));
        assert_eq!(h.step(false, "changed").as_deref(), Some("boot"));
        // Back at the line that was being typed.
        assert_eq!(h.step(false, "boot").as_deref(), Some("li"));
        assert_eq!(h.step(false, "li"), None);
        // Left in the middle: the next line starts from the end again.
        h.step(true, "");
        h.step(true, "");
        h.push("");
        assert_eq!(h.step(true, "").as_deref(), Some("boot"));
    }

    #[test]
    fn windows() {
        assert_eq!(window("short", 2, 20), ("short".into(), 2));
        let s: String = ('a'..='z').chain('A'..='Z').collect();
        assert_eq!(window(&s, 0, 11), ("abcdefghi>".into(), 0));
        assert_eq!(window(&s, 52, 11), ("<RSTUVWXYZ".into(), 10));
        let (shown, col) = window(&s, 30, 11);
        assert_eq!((shown.as_str(), col), ("<yzABCDEF>", 7));
        assert_eq!(shown.chars().nth(col), s.chars().nth(30));
        for at in 0..=52 {
            let (shown, col) = window(&s, at, 11);
            assert!(shown.chars().count() == 10 && col <= 10, "{at}");
            assert!(col == 10 || shown.chars().nth(col) == s.chars().nth(at) || col == 0, "{at}: {shown} {col}");
        }
    }
}
