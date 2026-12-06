//! Keyboard layouts: what a key types. US's, or `psboot.keymap=<name>`'s from `/usr/share/psboot/keymaps/<name>`
//! (psboot's initramfs or a plugin, never a disk's other files) or a plugin's [`add`].
use crate::evdev::*;
use crate::osk;
use psboot_core::{SHARE, log, option};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

/// Plain, with Shift, with AltGr, with both.
type Chars = [Option<char>; 4];

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Keymap {
    keys: Vec<(u16, Chars)>,
    /// Right Alt is AltGr: it has characters for it.
    altgr: bool,
}

/// The keys by name, a row at a time from its first code.
const NAMES: [(u16, &str); 6] = [
    (KEY_1, "1 2 3 4 5 6 7 8 9 0 MINUS EQUAL"),
    (KEY_Q, "Q W E R T Y U I O P LEFTBRACE RIGHTBRACE"),
    (KEY_A, "A S D F G H J K L SEMICOLON APOSTROPHE GRAVE"),
    (KEY_BACKSLASH, "BACKSLASH Z X C V B N M COMMA DOT SLASH"),
    (KEY_SPACE, "SPACE"),
    (KEY_102ND, "102ND"),
];

/// A key by its name without KEY_, else its code.
fn code(name: &str) -> Option<u16> {
    let named = NAMES.iter().find_map(|(first, names)| Some(first + names.split(' ').position(|n| n == name)? as u16));
    named.or_else(|| name.parse().ok())
}

/// `-` for none, `U+<hex>`, or the character.
fn char_of(w: &str) -> Option<Option<char>> {
    if w == "-" {
        return Some(None);
    }
    if let Some(hex) = w.strip_prefix("U+") {
        return Some(Some(char::from_u32(u32::from_str_radix(hex, 16).ok()?)?));
    }
    let mut c = w.chars();
    let one = c.next()?;
    c.next().is_none().then_some(Some(one))
}

/// Lines of a key then what it types plain, with Shift, AltGr, and Shift and AltGr; `#` starts a comment line.
fn parse(text: &str) -> Option<Keymap> {
    let mut m = Keymap::default();
    for l in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let words: Vec<&str> = l.split_whitespace().collect();
        let Some((key, typed)) = words.split_first() else { continue };
        if typed.is_empty() || typed.len() > 4 {
            return None;
        }
        let mut c = [None; 4];
        for (to, w) in c.iter_mut().zip(typed) {
            *to = char_of(w)?;
        }
        m.altgr |= c[2].is_some() || c[3].is_some();
        m.keys.push((code(key)?, c));
    }
    (!m.keys.is_empty()).then_some(m)
}

/// The keyboard on the screen's rows, as a US keyboard has them.
static US: LazyLock<Keymap> = LazyLock::new(|| {
    let rows = [KEY_1, KEY_Q, KEY_A, KEY_BACKSLASH].into_iter().zip(osk::ROWS);
    let keys = rows.flat_map(|(first, (plain, shifted))| {
        let both = plain.chars().zip(shifted.chars()).enumerate();
        both.map(move |(i, (p, s))| (first + i as u16, [Some(p), Some(s), None, None]))
    });
    Keymap { keys: keys.collect(), altgr: false }
});

static ADDED: Mutex<Vec<(String, Keymap)>> = Mutex::new(vec![]);

/// The option's name and its keymap; None for US.
static NOW: Mutex<(String, Option<Keymap>)> = Mutex::new((String::new(), None));

/// A keymap from a machine's plugin, by name, before the files' of that name; false for text that is not one.
pub fn add(name: &str, text: &str) -> bool {
    let m = parse(text);
    ADDED.lock().unwrap().extend(m.clone().map(|m| (name.to_string(), m)));
    m.is_some()
}

/// The keymap `psboot.keymap=` names, from now on. One it cannot find is US's, until it can.
pub(crate) fn load() {
    let name = option("keymap").unwrap_or_default();
    let mut now = NOW.lock().unwrap();
    if now.0 == name && (now.1.is_some() || name.is_empty() || name == "us") {
        return;
    }
    let added = || ADDED.lock().unwrap().iter().find(|a| a.0 == name).map(|a| a.1.clone());
    let file = || {
        let plain = !name.is_empty() && !name.starts_with('.') && !name.contains('/');
        let f = Path::new("/").join(SHARE).join("keymaps").join(&name);
        plain.then(|| psboot_core::read_text(&f, 16 << 10).ok()).flatten().and_then(|t| parse(&t))
    };
    let m = if name.is_empty() || name == "us" { None } else { added().or_else(file) };
    if m.is_none() && !name.is_empty() && name != "us" && now.0 != name {
        log!("psboot.keymap={name}: no such keymap; a US keyboard's keys");
    }
    *now = (name, m);
}

/// Whether Right Alt is AltGr, not Alt.
pub(crate) fn altgr() -> bool {
    NOW.lock().unwrap().1.as_ref().is_some_and(|m| m.altgr)
}

/// What a key types with the keymap of now.
pub(crate) fn typed(code: u16, shift: bool, altgr: bool, caps: bool) -> Option<char> {
    NOW.lock().unwrap().1.as_ref().unwrap_or(&US).typed(code, shift, altgr, caps)
}

impl Keymap {
    /// Caps Lock is Shift for a key whose shifted character is its plain one in capitals. Space is a space
    /// where the keymap does not say.
    fn typed(&self, code: u16, shift: bool, altgr: bool, caps: bool) -> Option<char> {
        let Some((_, c)) = self.keys.iter().find(|k| k.0 == code) else {
            return (code == KEY_SPACE).then_some(' ');
        };
        let at = if altgr && self.altgr { 2 } else { 0 };
        let letter = matches!((c[at], c[at + 1]), (Some(l), Some(u)) if l != u && l.to_uppercase().eq([u]));
        c[at + usize::from(shift != (caps && letter))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> Keymap {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../psboot-build/sets/keymap/files").join(SHARE);
        parse(&std::fs::read_to_string(dir.join("keymaps").join(name)).unwrap()).unwrap()
    }

    /// What `keys` type: a key's name, `+` before it for Shift, `^` for AltGr.
    fn typing(m: &Keymap, caps: bool, keys: &str) -> String {
        let one = |k: &str| {
            let (altgr, k) = k.strip_prefix('^').map_or((false, k), |k| (true, k));
            let (shift, k) = k.strip_prefix('+').map_or((false, k), |k| (true, k));
            m.typed(code(k).unwrap(), shift, altgr, caps)
        };
        keys.split(' ').filter_map(one).collect()
    }

    #[test]
    fn parses() {
        let m = parse("# A comment\n  # and another\n\nQ a A æ Æ\n1 & U+0031\n86 < > |\nSPACE U+0020\nEQUAL # -\n")
            .unwrap();
        assert!(m.altgr);
        assert_eq!(m.keys[0], (KEY_Q, [Some('a'), Some('A'), Some('æ'), Some('Æ')]));
        assert_eq!(m.keys[1], (KEY_1, [Some('&'), Some('1'), None, None]));
        assert_eq!(m.keys[2], (KEY_102ND, [Some('<'), Some('>'), Some('|'), None]));
        assert_eq!(typing(&m, false, "Q +Q ^Q ^+Q SPACE 1 +1 ^1 EQUAL +EQUAL 102ND ^102ND ^+102ND"), "aAæÆ &1#<|");
        assert!(!parse("Q a A\n").unwrap().altgr);
        for bad in ["", "# nothing\n", "Q\n", "Q a b c d e\n", "Q ab\n", "NOKEY a\n", "Q U+zz\n", "Q U+D800\n"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn us() {
        assert_eq!(typing(&US, false, "P S B O O T SPACE +1 0 BACKSLASH +BACKSLASH +SLASH ^A"), "psboot !0\\|?a");
        assert_eq!(typing(&US, true, "Q +Q 1 SEMICOLON 102ND"), "Qq1;");
    }

    #[test]
    fn layouts() {
        let de = file("de");
        assert_eq!(typing(&de, false, "Y Z +Y ^Q ^E +2 +3 +7 ^7 ^MINUS ^102ND GRAVE"), "zyZ@€\"§/{\\|^");
        assert_eq!(typing(&de, true, "SEMICOLON +SEMICOLON MINUS 1"), "Ööß1");
        let fr = file("fr");
        assert_eq!(typing(&fr, false, "Q A W Z SEMICOLON M"), "aqzwm,");
        assert_eq!(typing(&fr, false, "1 2 3 4 5 6 7 8 9 0 ^0 ^3 ^4 ^5"), "&é\"'(-è_çà@#{[");
        assert_eq!(typing(&fr, false, "+1 +2 +3 +4 +5 +6 +7 +8 +9 +0 +M"), "1234567890?");
        assert_eq!(typing(&fr, true, "Q 2"), "Aé");
        let gb = file("gb");
        assert_eq!(typing(&gb, false, "+2 +3 +APOSTROPHE BACKSLASH +BACKSLASH 102ND ^4"), "\"£@#~\\€");
        let es = file("es");
        assert_eq!(typing(&es, false, "SEMICOLON +SEMICOLON ^2 ^3 BACKSLASH EQUAL +MINUS"), "ñÑ@#ç¡?");
        let it = file("it");
        assert_eq!(typing(&it, false, "LEFTBRACE +LEFTBRACE ^SEMICOLON ^APOSTROPHE GRAVE +3"), "èé@#\\£");
        let dvorak = file("dvorak");
        assert!(!dvorak.altgr);
        assert_eq!(typing(&dvorak, false, "J D K MINUS +MINUS Q E ^A"), "het[{'.a");
    }
}
