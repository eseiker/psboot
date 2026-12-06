//! Input for the menu: event devices and the serial console's keys.
use crate::evdev::{self, *};
use crate::pointer::{self, Act, Cursor};
use crate::{CONSOLE, POWER, line, osk, pad};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, PartialEq)]
pub(crate) enum Key {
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
pub(crate) fn key(kind: u16, code: u16, value: i32) -> Option<Key> {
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
pub(crate) fn typed(code: u16, shift: bool) -> Option<char> {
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
    stick: Option<pad::Stick>,
}

/// What a key of a terminal on the serial console is in the menu.
pub(crate) fn term_key(k: line::Key) -> Key {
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
pub(crate) struct Raw {
    fd: libc::c_int,
    was: libc::termios,
}

impl Raw {
    /// None when `fd` is no terminal.
    pub(crate) fn on(fd: libc::c_int) -> Option<Raw> {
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
pub(crate) struct Term {
    /// First: dropped before the file is closed.
    _raw: Raw,
    file: File,
    keys: line::Decoder,
}

impl Term {
    pub(crate) fn open() -> Option<Term> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(CONSOLE).ok()?;
        Some(Term { _raw: Raw::on(file.as_raw_fd())?, file, keys: Default::default() })
    }
}

/// Event devices, the serial console's keys for the menu, and the pads' profiles.
pub(crate) struct Inputs {
    devs: Vec<Dev>,
    term: Option<Term>,
    profiles: Vec<pad::Profile>,
}

impl Inputs {
    pub(crate) fn new(term: Option<Term>) -> Inputs {
        Inputs { devs: vec![], term, profiles: pad::profiles() }
    }

    /// The profile of the pad that came last.
    pub(crate) fn pad(&self) -> Option<&pad::Profile> {
        self.devs.iter().rev().find_map(|d| d.pad).map(|i| &self.profiles[i])
    }

    /// Opens event devices it does not have yet; true when there were new ones.
    pub(crate) fn scan(&mut self) -> bool {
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
                let stick = pad.and_then(|_| pad::Stick::of(&f));
                self.devs.push(Dev { path: p, kind, file: f, track: Default::default(), pad, stick });
                new = true;
            }
        }
        new
    }

    /// Keys typed on the serial console.
    pub(crate) fn term(&mut self) -> Vec<line::Key> {
        let Some(t) = &mut self.term else { return vec![] };
        let mut b = [0u8; 64];
        match t.file.read(&mut b) {
            Ok(n @ 1..) => t.keys.feed(&b[..n]),
            // Nothing came after what it waits on: an Esc was the key, not the start of an arrow's.
            _ => t.keys.flush(),
        }
    }

    /// Type, code, value, a pad's keys as its profile has them; and what they did to the cursor.
    pub(crate) fn events(&mut self, wait: Duration, cur: &mut Cursor) -> (Vec<(u16, u16, i32)>, Vec<Act>) {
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
                            (Some(_), (EV_ABS, code @ (ABS_X | ABS_Y), v)) => {
                                d.stick.as_mut().and_then(|s| s.event(code, v))
                            }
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
    fn keymap() {
        let t = |codes: &[(u16, bool)]| codes.iter().filter_map(|&(c, s)| typed(c, s)).collect::<String>();
        assert_eq!(t(&[(25, false), (31, false), (48, false), (24, false), (24, false), (20, false)]), "psboot");
        assert_eq!(t(&[(2, true), (57, false), (11, false), (43, false), (43, true), (53, true)]), "! 0\\|?");
        assert_eq!(t(&[(1, false), (28, false), (58, false)]), "");
    }
}
