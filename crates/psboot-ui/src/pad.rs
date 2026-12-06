//! Game pads. A profile says which pads it is for and what their buttons are called, so the hints show them;
//! where a pad's driver gives a button another code than Linux's for its place, it names that code too. A pad
//! with no profile does nothing: profiles are files in /usr/share/psboot/pads, a plugin's, or [`add`]ed by
//! the machine's.
use crate::evdev::{self, *};
use psboot_core::SHARE;
use std::fs::{self, File};
use std::path::Path;
use std::sync::Mutex;

/// The buttons by their place on the pad.
pub(crate) const SOUTH: u16 = BTN_SOUTH;
pub(crate) const EAST: u16 = BTN_EAST;
pub(crate) const NORTH: u16 = BTN_NORTH;
pub(crate) const WEST: u16 = BTN_WEST;
pub(crate) const L1: u16 = BTN_TL;
pub(crate) const R1: u16 = BTN_TR;
pub(crate) const L2: u16 = BTN_TL2;
pub(crate) const R2: u16 = BTN_TR2;
pub(crate) const SELECT: u16 = BTN_SELECT;
pub(crate) const START: u16 = BTN_START;

const PLACES: [(&str, u16); 10] = [
    ("south", SOUTH),
    ("east", EAST),
    ("north", NORTH),
    ("west", WEST),
    ("l1", L1),
    ("r1", R1),
    ("l2", L2),
    ("r2", R2),
    ("select", SELECT),
    ("start", START),
];

/// A pad's buttons and stick switches, and its d-pad when that is buttons.
fn of_a_pad(code: u16) -> bool {
    BTN_PAD.contains(&code) || BTN_DPAD.contains(&code)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Profile {
    /// Vendor and product; None is any.
    ids: Vec<(Option<u16>, Option<u16>)>,
    /// The pad's code, the place's, and the button's name.
    buttons: Vec<(u16, u16, String)>,
}

static ADDED: Mutex<Vec<Profile>> = Mutex::new(vec![]);

fn number(s: &str) -> Option<u16> {
    u16::from_str_radix(s.strip_prefix("0x").unwrap_or(s), 16).ok()
}

/// Lines of `id <vendor>:<product>` (hex; `*` for any product, `id *` for any pad) and
/// `<place> <name> [<code>]`; `#` starts a comment.
fn parse(text: &str) -> Option<Profile> {
    let mut p = Profile::default();
    for l in text.lines() {
        let words: Vec<&str> = l.split('#').next().unwrap_or_default().split_whitespace().collect();
        match words[..] {
            [] => {}
            ["id", "*"] => p.ids.push((None, None)),
            ["id", id] => {
                let (v, d) = id.split_once(':')?;
                p.ids.push((Some(number(v)?), if d == "*" { None } else { Some(number(d)?) }));
            }
            [place, name] | [place, name, _] => {
                let at = PLACES.iter().find(|b| b.0 == place)?.1;
                let code = words.get(2).map_or(Some(at), |c| number(c))?;
                p.buttons.push((code, at, name.to_string()));
            }
            _ => return None,
        }
    }
    (!p.ids.is_empty() && !p.buttons.is_empty()).then_some(p)
}

/// A profile from a machine's plugin, where the files have none that fits a pad as well; false for text
/// that is not one.
pub fn add(text: &str) -> bool {
    let p = parse(text);
    ADDED.lock().unwrap().extend(p.clone());
    p.is_some()
}

/// Every profile there is now: the files, by name, then the added ones.
pub(crate) fn profiles() -> Vec<Profile> {
    let dir = Path::new("/").join(SHARE).join("pads");
    let mut files: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort();
    let read = files.iter().filter_map(|f| psboot_core::read_text(f, 16 << 10).ok()).filter_map(|t| parse(&t));
    read.chain(ADDED.lock().unwrap().iter().cloned()).collect()
}

impl Profile {
    /// How closely it names a pad: its product, its vendor, or any.
    fn fits(&self, vendor: u16, product: u16) -> Option<u8> {
        let fit = |&(v, p): &(Option<u16>, Option<u16>)| match (v, p) {
            (Some(v), Some(p)) => (v == vendor && p == product).then_some(2),
            (Some(v), None) => (v == vendor).then_some(1),
            _ => Some(0),
        };
        self.ids.iter().filter_map(fit).max()
    }

    /// What a key of the pad is for the menu: the code of its place; None for one it does not name.
    pub(crate) fn key(&self, code: u16) -> Option<u16> {
        match self.buttons.iter().find(|b| b.0 == code) {
            Some(b) => Some(b.1),
            None => (!of_a_pad(code) || BTN_DPAD.contains(&code)).then_some(code),
        }
    }

    /// The name of the first of `places` ("r2|start") that the pad has, the d-pad's as it is.
    pub(crate) fn name(&self, places: &str) -> &str {
        let named = |p: &str| {
            let at = PLACES.iter().find(|b| b.0 == p)?.1;
            self.buttons.iter().find(|b| b.1 == at).map(|b| b.2.as_str())
        };
        if places == "dpad" { "dpad" } else { places.split('|').find_map(named).unwrap_or_default() }
    }
}

/// The profile, of `all`, for an event device: the closest one that names a button it has.
pub(crate) fn find(all: &[Profile], f: &File) -> Option<usize> {
    let [_, vendor, product, _] = evdev::id(f);
    let keys = evdev::bits(f, EV_KEY);
    let fit = |p: &Profile| p.fits(vendor, product).filter(|_| p.buttons.iter().any(|b| has(&keys, b.0)));
    let best =
        all.iter().enumerate().filter_map(|(i, p)| Some((fit(p)?, i))).max_by_key(|&(fit, i)| (fit, all.len() - i));
    best.map(|(_, i)| i)
}

/// Whether a device with no profile sent this: nothing of a pad's goes on then.
pub(crate) fn stray(kind: u16, code: u16) -> bool {
    (kind == EV_KEY && of_a_pad(code)) || (kind == EV_ABS && matches!(code, ABS_HAT0X | ABS_HAT0Y))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XBOX: &str = "# Xbox\nid 045e:*\nid *\nsouth A\neast B\nwest X 0x133\nnorth Y 0x134\nl1 LB\nstart Menu\n";

    #[test]
    fn profile() {
        let x = parse(XBOX).unwrap();
        assert_eq!((x.key(0x133), x.key(0x134), x.key(SOUTH)), (Some(WEST), Some(NORTH), Some(SOUTH)));
        // A button it does not name, the d-pad's, a keyboard's key.
        assert_eq!((x.key(R2), x.key(0x220), x.key(28)), (None, Some(0x220), Some(28)));
        assert_eq!((x.name("west"), x.name("r2|start"), x.name("r2"), x.name("dpad")), ("X", "Menu", "", "dpad"));
        assert_eq!((x.fits(0x045e, 1), x.fits(0x054c, 1)), (Some(1), Some(0)));
        let one = parse("id 054c:0ce6\nsouth cross\n").unwrap();
        assert_eq!((one.fits(0x054c, 0x0ce6), one.fits(0x054c, 0x05c4)), (Some(2), None));
        for bad in [
            "south A\n",
            "id 045e:*\n",
            "id 045e\nsouth A\n",
            "id *\nup A\n",
            "id *\nsouth A 0xzz\n",
            "id *\na b c d\n",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        assert!(stray(1, SOUTH) && stray(3, 0x11) && !stray(1, 28) && !stray(3, 0));
    }
}
