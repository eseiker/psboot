//! What a keyboard's keys and a game pad's buttons do on each screen, and the hints along the bottom that say
//! so: one table a screen, read to know what a key does and to show it.
use crate::evdev::*;
use crate::input::Key;
use crate::keymap;
use crate::line::Key as T;
use crate::osk::Press;
use crate::pad::{EAST, L1, L2, NORTH, Profile, R1, R2, SELECT, SOUTH, START, WEST};

/// Keys and a pad's buttons (by place, the d-pad's as `BTN_DPAD_*`) that do `act`; `typed`: the key that types
/// that character in the keymap does it too.
pub(crate) struct Bind<A> {
    on: &'static [u16],
    typed: Option<char>,
    act: A,
}

const fn bind<A>(on: &'static [u16], act: A) -> Bind<A> {
    Bind { on, typed: None, act }
}

/// A hint: what the keys for `acts` are called and what they do. For each act it shows the pad's button of the
/// first bind that does it (the first of them the pad has). Shown in a screen's state with all of `when` and
/// none of `unless`.
pub(crate) struct Hint<A: 'static> {
    acts: &'static [A],
    key: &'static str,
    what: &'static str,
    when: u8,
    unless: u8,
}

const fn hint<A>(acts: &'static [A], key: &'static str, what: &'static str) -> Hint<A> {
    Hint { acts, key, what, when: 0, unless: 0 }
}

impl<A> Hint<A> {
    const fn when(self, state: u8) -> Hint<A> {
        Hint { when: state, ..self }
    }

    const fn unless(self, state: u8) -> Hint<A> {
        Hint { unless: state, ..self }
    }
}

/// What the keys and buttons do on a screen, and its hints.
pub(crate) struct Screen<A: 'static> {
    /// Its own, then ones it shares.
    binds: &'static [&'static [Bind<A>]],
    hints: &'static [Hint<A>],
}

/// A hint to draw: for each of what it does, the buttons that do it; the keys; what they do.
pub(crate) struct Shown {
    pad: Vec<&'static [u16]>,
    key: &'static str,
    what: &'static str,
}

impl<A: Copy + PartialEq> Screen<A> {
    fn all(&self) -> impl Iterator<Item = &'static Bind<A>> {
        self.binds.iter().flat_map(|b| b.iter())
    }

    fn code(&self, code: u16) -> Option<A> {
        self.all().find(|b| b.on.contains(&code)).map(|b| b.act)
    }

    fn char(&self, c: char) -> Option<A> {
        self.all().find(|b| b.typed == Some(c)).map(|b| b.act)
    }

    /// What an event does: a key or button pressed or repeated (a pad's as its profile has it), the d-pad.
    pub(crate) fn event(&self, kind: u16, code: u16, value: i32) -> Option<A> {
        let code = match (kind, code, value) {
            (EV_ABS, ABS_HAT0Y, -1) => BTN_DPAD_UP,
            (EV_ABS, ABS_HAT0Y, 1) => BTN_DPAD_DOWN,
            (EV_ABS, ABS_HAT0X, -1) => BTN_DPAD_LEFT,
            (EV_ABS, ABS_HAT0X, 1) => BTN_DPAD_RIGHT,
            (EV_KEY, c, 1 | 2) if !BTN_MOUSE.contains(&c) => c,
            _ => return None,
        };
        self.code(code).or_else(|| self.char(keymap::typed(code, false, false, false)?))
    }

    /// What a key typed on a terminal does.
    pub(crate) fn term(&self, k: T) -> Option<A> {
        let code = match k {
            T::Char(c) => return self.char(c),
            T::Up => KEY_UP,
            T::Down => KEY_DOWN,
            T::Left => KEY_LEFT,
            T::Right => KEY_RIGHT,
            T::Home => KEY_HOME,
            T::End => KEY_END,
            T::PageUp => KEY_PAGEUP,
            T::PageDown => KEY_PAGEDOWN,
            T::Enter => KEY_ENTER,
            T::Esc => KEY_ESC,
            _ => return None,
        };
        self.code(code)
    }

    /// The keys and buttons of the first bind that does `act`.
    pub(crate) fn on(&self, act: A) -> &'static [u16] {
        self.all().find(|b| b.act == act).map_or(&[], |b| b.on)
    }

    /// The hints for the screen in `state`.
    pub(crate) fn hints(&self, state: u8) -> Vec<Shown> {
        let now = |h: &&Hint<A>| h.when & !state == 0 && h.unless & state == 0;
        let shown = |h: &Hint<A>| Shown { pad: h.acts.iter().map(|&a| self.on(a)).collect(), key: h.key, what: h.what };
        self.hints.iter().filter(now).map(shown).collect()
    }
}

/// What the pad calls the first of `on` that it has; nothing without a pad.
pub(crate) fn name<'a>(pad: Option<&'a Profile>, on: &[u16]) -> &'a str {
    pad.and_then(|p| on.iter().map(|&c| p.button(c)).find(|n| !n.is_empty())).unwrap_or_default()
}

/// Hints as drawn with `pad`: its buttons' names, the keys, what they do. One with neither buttons nor keys is
/// for a pad that is not there.
pub(crate) fn lines(hints: &[Shown], pad: Option<&Profile>) -> Vec<(String, &'static str, &'static str)> {
    let line = |h: &Shown| {
        let mut names: Vec<&str> = h.pad.iter().map(|on| name(pad, on)).filter(|n| !n.is_empty()).collect();
        names.dedup();
        (names.join(" "), h.key, h.what)
    };
    hints.iter().map(line).filter(|h| !(h.0.is_empty() && h.1.is_empty())).collect()
}

/// The boot menu's states: Esc goes back; the entry picked has options to change.
pub(crate) const BACK: u8 = 1;
pub(crate) const EDIT: u8 = 2;

pub(crate) const MENU: Screen<Key> = Screen {
    binds: &[&[
        bind(&[KEY_UP, BTN_DPAD_UP], Key::Up),
        bind(&[KEY_DOWN, BTN_DPAD_DOWN], Key::Down),
        bind(&[KEY_LEFT, BTN_DPAD_LEFT], Key::Left),
        bind(&[KEY_RIGHT, BTN_DPAD_RIGHT], Key::Right),
        bind(&[KEY_HOME, KEY_PAGEUP], Key::First),
        bind(&[KEY_END, KEY_PAGEDOWN], Key::Last),
        bind(&[KEY_ENTER, KEY_KPENTER, SOUTH], Key::Boot),
        bind(&[START], Key::Boot),
        Bind { typed: Some('c'), ..bind(&[WEST], Key::Shell) },
        Bind { typed: Some('e'), ..bind(&[NORTH], Key::Edit) },
        bind(&[KEY_ESC, KEY_BACK, EAST], Key::Back),
        Bind { typed: Some('k'), ..bind(&[], Key::Up) },
        Bind { typed: Some('j'), ..bind(&[], Key::Down) },
    ]],
    hints: &[
        hint(&[Key::Up, Key::Down, Key::Left, Key::Right], "← →", "choose"),
        hint(&[Key::Boot], "Enter", "start").unless(BACK),
        hint(&[Key::Boot], "Enter", "pick").when(BACK),
        hint(&[Key::Edit], "E", "edit").when(EDIT),
        hint(&[Key::Back], "Esc", "back").when(BACK),
        hint(&[Key::Shell], "C", "commands").unless(BACK),
    ],
};

/// What a character typed in the boot menu does, as in systemd-boot's menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hot {
    Preferred,
    Default,
    Longer,
    Shorter,
    Version,
    Status,
    Help,
    Firmware,
    Off,
    Restart,
    /// The entry of that place, from 0.
    Entry(usize),
    /// The next entry of a kind: `l` Linux, `w` Windows, `a` macOS, `s` an EFI shell.
    Next(char),
}

/// The characters, what they do, and what the help says of it.
const HOT: &[(&str, Hot, &str)] = &[
    ("d", Hot::Preferred, "boot the entry by default unless it failed (again: no longer)"),
    ("D", Hot::Default, "boot the entry by default even if it failed (again: no longer)"),
    ("t+", Hot::Longer, "a longer countdown"),
    ("T-", Hot::Shorter, "a shorter countdown; after 1 s no menu unless a key is held, then one that waits"),
    ("v", Hot::Version, "versions"),
    ("pP", Hot::Status, "status"),
    ("hH?", Hot::Help, "this page (F1 too)"),
    ("fF", Hot::Firmware, "restart into the firmware's setup"),
    ("O", Hot::Off, "shut down"),
    ("B", Hot::Restart, "restart"),
];

/// What `c` does when no bind of [`MENU`] has it.
pub(crate) fn hot(c: char) -> Option<Hot> {
    match c {
        '1'..='9' => Some(Hot::Entry(c as usize - '1' as usize)),
        'l' | 'w' | 'a' | 's' => Some(Hot::Next(c)),
        _ => HOT.iter().find(|h| h.0.contains(c)).map(|h| h.1),
    }
}

/// The boot menu's keys, a line each, for its help.
pub fn keys() -> String {
    let fixed = [
        ("↑ ↓ ← → k j", "choose (Home, End: the first, the last)"),
        ("Enter", "boot the entry"),
        ("e", "edit the entry for this boot"),
        ("c", "the command line"),
        ("1 … 9", "the entry of that place"),
        ("l w a s", "the next Linux, Windows, macOS, EFI shell"),
    ];
    let hot = HOT.iter().map(|(keys, _, what)| (keys.chars().map(String::from).collect::<Vec<_>>().join(" "), *what));
    let all = fixed.iter().map(|(k, w)| (k.to_string(), *w)).chain(hot);
    all.map(|(k, w)| format!("{k:<12} {w}\n")).collect()
}

/// A message's and a question's answers: Boot is yes, Back no.
const ANSWER: &[Bind<Key>] = &[
    bind(&[KEY_ENTER, KEY_KPENTER, SOUTH], Key::Boot),
    bind(&[START], Key::Boot),
    bind(&[KEY_ESC, KEY_BACK, EAST], Key::Back),
];

/// A message to read.
pub(crate) const TELL: Screen<Key> =
    Screen { binds: &[ANSWER], hints: &[hint(&[Key::Boot], "Enter", "OK"), hint(&[Key::Back], "Esc", "back")] };

/// A question before something boots.
pub(crate) const CONFIRM: Screen<Key> =
    Screen { binds: &[ANSWER], hints: &[hint(&[Key::Boot], "Enter", "boot"), hint(&[Key::Back], "Esc", "back")] };

/// What is done with text to read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Read {
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
    Done,
}

pub(crate) const READ: Screen<Read> = Screen {
    binds: &[&[
        bind(&[KEY_UP, BTN_DPAD_UP], Read::Up),
        bind(&[KEY_DOWN, BTN_DPAD_DOWN], Read::Down),
        bind(&[KEY_PAGEUP, L1], Read::PageUp),
        bind(&[KEY_PAGEDOWN, R1], Read::PageDown),
        bind(&[KEY_HOME], Read::First),
        bind(&[KEY_END], Read::Last),
        bind(&[KEY_ENTER, KEY_KPENTER, SOUTH], Read::Done),
        bind(&[KEY_ESC, KEY_BACK, EAST, START, R2], Read::Done),
    ]],
    hints: &[
        hint(&[Read::Up, Read::Down], "↑ ↓", "scroll"),
        hint(&[Read::PageUp, Read::PageDown], "", "page"),
        hint(&[Read::Done], "Enter", "OK"),
    ],
};

/// What a pad's button does where text is typed; a keyboard's keys are the line's own ([`crate::line::keyboard`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Act {
    Line(T),
    /// What the keyboard on the screen's Done does there.
    Done,
    /// On the keyboard on the screen: the key picked, Shift, a move.
    Press,
    Shift,
    Step(Key),
}

/// Every screen's that types: the keyboard on the screen's (its wide keys show their buttons) and Esc.
const OSK: &[Bind<Act>] = &[
    bind(&[SOUTH], Act::Press),
    bind(&[L2], Act::Shift),
    bind(&[NORTH], Act::Line(T::Char(' '))),
    bind(&[WEST], Act::Line(T::Backspace)),
    bind(&[R2, START], Act::Done),
    bind(&[EAST, KEY_BACK], Act::Line(T::Esc)),
    bind(&[BTN_DPAD_UP], Act::Step(Key::Up)),
    bind(&[BTN_DPAD_DOWN], Act::Step(Key::Down)),
    bind(&[BTN_DPAD_LEFT], Act::Step(Key::Left)),
    bind(&[BTN_DPAD_RIGHT], Act::Step(Key::Right)),
];

/// The buttons of a wide key of the keyboard on the screen: the ones that do the same.
pub(crate) fn wide(p: Press) -> &'static [u16] {
    let act = match p {
        Press::Shift => Act::Shift,
        Press::Char(' ') => Act::Line(T::Char(' ')),
        Press::Delete => Act::Line(T::Backspace),
        Press::Done => Act::Done,
        Press::Char(_) => return &[],
    };
    Screen { binds: &[OSK], hints: &[] }.on(act)
}

/// A screen that types, and what Done is there.
pub(crate) struct Typing {
    pub screen: Screen<Act>,
    pub done: T,
}

/// A line to type; its state: text to change, with a caret to move.
pub(crate) const CHANGE: u8 = 1;

pub(crate) const LINE: Typing = Typing {
    screen: Screen {
        binds: &[&[bind(&[L1], Act::Line(T::Left)), bind(&[R1], Act::Line(T::Right))], OSK],
        hints: &[
            hint(&[Act::Press], "", "type"),
            hint(&[Act::Line(T::Left), Act::Line(T::Right)], "← →", "move").when(CHANGE),
            hint(&[Act::Done], "Enter", "OK"),
            hint(&[Act::Line(T::Esc)], "Esc", "skip").unless(CHANGE),
            hint(&[Act::Line(T::Esc)], "Esc", "back").when(CHANGE),
        ],
    },
    done: T::Enter,
};

/// An entry's lines to change; its state: the command line is a key away.
pub(crate) const SHELL: u8 = 1;

pub(crate) const ENTRY: Typing = Typing {
    screen: Screen {
        binds: &[
            &[
                bind(&[L1], Act::Line(T::Left)),
                bind(&[R1], Act::Line(T::Right)),
                bind(&[SELECT], Act::Line(T::PageDown)),
            ],
            OSK,
        ],
        hints: &[
            hint(&[Act::Press], "", "type"),
            hint(&[Act::Line(T::Left), Act::Line(T::Right)], "← →", "move"),
            hint(&[Act::Line(T::PageDown)], "↑ ↓", "line"),
            hint(&[Act::Done], "Ctrl-X", "boot"),
            hint(&[Act::Line(T::Shell)], "Ctrl-C", "commands").when(SHELL),
            hint(&[Act::Line(T::Esc)], "Esc", "discard"),
        ],
    },
    done: T::Boot,
};

pub(crate) const CONSOLE: Typing = Typing {
    screen: Screen {
        binds: &[
            &[
                bind(&[L1], Act::Line(T::PageUp)),
                bind(&[R1], Act::Line(T::PageDown)),
                bind(&[SELECT], Act::Line(T::Tab)),
            ],
            OSK,
        ],
        hints: &[
            hint(&[Act::Press], "", "type"),
            hint(&[Act::Line(T::Tab)], "Tab", "complete"),
            hint(&[Act::Line(T::Up), Act::Line(T::Down)], "↑ ↓", "earlier"),
            hint(&[Act::Line(T::PageUp), Act::Line(T::PageDown)], "PgUp PgDn", "scroll"),
            hint(&[Act::Done], "Enter", "run"),
            hint(&[Act::Line(T::Esc)], "Esc", "menu"),
        ],
    },
    done: T::Enter,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pad;

    fn pad(name: &str) -> Profile {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../psboot-build/sets/pad/files");
        pad::parse(&std::fs::read_to_string(dir.join(psboot_core::SHARE).join("pads").join(name)).unwrap()).unwrap()
    }

    /// The hints with a keyboard, and with `with`: a `|` between two, the pad's buttons before a `:`.
    fn shown<A: Copy + PartialEq>(s: &Screen<A>, state: u8, with: &Profile) -> [String; 2] {
        let line = |(b, k, w): (String, &str, &str)| {
            let keys = [k, w].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            if b.is_empty() { keys } else { format!("{b}: {keys}") }
        };
        [None, Some(with)].map(|p| lines(&s.hints(state), p).into_iter().map(line).collect::<Vec<_>>().join(" | "))
    }

    #[test]
    fn hints() {
        let ds = &pad("playstation");
        assert_eq!(
            shown(&MENU, 0, ds),
            ["← → choose | Enter start | C commands", "dpad: ← → choose | cross: Enter start | square: C commands"]
        );
        assert_eq!(
            shown(&MENU, BACK | EDIT, ds),
            [
                "← → choose | Enter pick | E edit | Esc back",
                "dpad: ← → choose | cross: Enter pick | triangle: E edit | circle: Esc back"
            ]
        );
        assert_eq!(shown(&TELL, 0, ds), ["Enter OK | Esc back", "cross: Enter OK | circle: Esc back"]);
        assert_eq!(shown(&CONFIRM, 0, ds), ["Enter boot | Esc back", "cross: Enter boot | circle: Esc back"]);
        assert_eq!(shown(&READ, 0, ds), ["↑ ↓ scroll | Enter OK", "dpad: ↑ ↓ scroll | L1 R1: page | cross: Enter OK"]);
        assert_eq!(
            shown(&LINE.screen, 0, ds),
            ["Enter OK | Esc skip", "cross: type | R2: Enter OK | circle: Esc skip"]
        );
        assert_eq!(
            shown(&LINE.screen, CHANGE, ds),
            ["← → move | Enter OK | Esc back", "cross: type | L1 R1: ← → move | R2: Enter OK | circle: Esc back"]
        );
        assert_eq!(
            shown(&ENTRY.screen, SHELL, ds),
            [
                "← → move | ↑ ↓ line | Ctrl-X boot | Ctrl-C commands | Esc discard",
                "cross: type | L1 R1: ← → move | Share: ↑ ↓ line | R2: Ctrl-X boot | Ctrl-C commands | circle: Esc discard"
            ]
        );
        assert_eq!(shown(&ENTRY.screen, 0, ds)[0], "← → move | ↑ ↓ line | Ctrl-X boot | Esc discard");
        assert_eq!(
            shown(&CONSOLE.screen, 0, ds),
            [
                "Tab complete | ↑ ↓ earlier | PgUp PgDn scroll | Enter run | Esc menu",
                "cross: type | Share: Tab complete | ↑ ↓ earlier | L1 R1: PgUp PgDn scroll | R2: Enter run | circle: Esc menu"
            ]
        );
        // A pad without r2 shows start; one without l2 shows no Shift on the keyboard on the screen.
        let xbox = &pad("xbox");
        assert_eq!(shown(&LINE.screen, 0, xbox)[1], "A: type | Menu: Enter OK | B: Esc skip");
        let wides = [Press::Shift, Press::Char(' '), Press::Delete, Press::Done, Press::Char('a')];
        assert_eq!(wides.map(|p| name(Some(ds), wide(p))), ["L2", "triangle", "square", "R2", ""]);
        assert_eq!(wides.map(|p| name(Some(xbox), wide(p))), ["", "Y", "X", "Menu", ""]);
    }

    #[test]
    fn acts() {
        let line = |s: &Typing, code| s.screen.event(EV_KEY, code, 1);
        assert_eq!(
            [L1, R1, SELECT].map(|c| line(&LINE, c)),
            [Some(Act::Line(T::Left)), Some(Act::Line(T::Right)), None]
        );
        assert_eq!(line(&ENTRY, SELECT), Some(Act::Line(T::PageDown)));
        assert_eq!([L1, SELECT].map(|c| line(&CONSOLE, c)), [Some(Act::Line(T::PageUp)), Some(Act::Line(T::Tab))]);
        assert_eq!(
            [R2, START, KEY_BACK].map(|c| line(&ENTRY, c)),
            [Some(Act::Done), Some(Act::Done), Some(Act::Line(T::Esc))]
        );
        // A keyboard's keys are the line's own; the d-pad moves on the keyboard on the screen.
        assert_eq!((line(&CONSOLE, KEY_ENTER), line(&CONSOLE, KEY_A)), (None, None));
        assert_eq!(CONSOLE.screen.event(EV_ABS, ABS_HAT0X, 1), Some(Act::Step(Key::Right)));
        assert_eq!(CONSOLE.screen.event(EV_KEY, SOUTH, 0), None);
        assert_eq!(READ.event(EV_KEY, R1, 2), Some(Read::PageDown));
        assert_eq!(
            [KEY_ESC, R2, KEY_HOME].map(|c| READ.event(EV_KEY, c, 1)),
            [Some(Read::Done), Some(Read::Done), Some(Read::First)]
        );
        assert_eq!(
            [START, EAST, KEY_UP].map(|c| CONFIRM.event(EV_KEY, c, 1)),
            [Some(Key::Boot), Some(Key::Back), None]
        );
        assert_eq!((CONFIRM.term(T::Enter), CONFIRM.term(T::Char('c'))), (Some(Key::Boot), None));
        assert_eq!((MENU.on(Key::Boot), MENU.on(Key::Other)), (&[KEY_ENTER, KEY_KPENTER, SOUTH][..], &[][..]));
    }

    #[test]
    fn typed_keys_are_systemd_boots() {
        assert_eq!(
            ['d', 'D', 't', '+', 'T', '-'].map(hot),
            [Hot::Preferred, Hot::Default, Hot::Longer, Hot::Longer, Hot::Shorter, Hot::Shorter].map(Some)
        );
        assert_eq!(
            ['h', '?', 'p', 'v', 'f', 'B', 'O'].map(hot),
            [Hot::Help, Hot::Help, Hot::Status, Hot::Version, Hot::Firmware, Hot::Restart, Hot::Off].map(Some)
        );
        // Restart and shut down only in capitals; e and c are the menu's own, and there is nothing to quit to.
        assert_eq!(['b', 'o', 'e', 'c', 'q', 'Q', '0'].map(hot), [None; 7]);
        assert_eq!(['1', '9', 'w'].map(hot), [Hot::Entry(0), Hot::Entry(8), Hot::Next('w')].map(Some));
        // No character is a bind's and a typed key's.
        assert!(MENU.all().filter_map(|b| b.typed).all(|c| hot(c).is_none()));
        assert_eq!([T::Char('k'), T::Char('j')].map(|k| MENU.term(k)), [Some(Key::Up), Some(Key::Down)]);
        assert!(keys().contains("\nO            shut down\n") && keys().lines().count() == 16);
    }
}
