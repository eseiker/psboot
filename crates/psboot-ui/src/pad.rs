//! Game pads. A profile says which pads it is for and what their buttons are called, so the hints show them;
//! where a pad's driver gives a button another code than Linux's for its place, it names that code too. A pad
//! with no profile does nothing: profiles are files in /usr/share/psboot/pads, a plugin's, or [`add`]ed by
//! the machine's.
use crate::pointer::{bits, has, ior};
use psboot_core::SHARE;
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Mutex;

/// The buttons by their place on the pad, as Linux's codes for them.
pub const SOUTH: u16 = 0x130;
pub const EAST: u16 = 0x131;
pub const NORTH: u16 = 0x133;
pub const WEST: u16 = 0x134;
pub const L1: u16 = 0x136;
pub const R1: u16 = 0x137;
pub const L2: u16 = 0x138;
pub const R2: u16 = 0x139;
pub const SELECT: u16 = 0x13a;
pub const START: u16 = 0x13b;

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
    (0x120..=0x13f).contains(&code) || (0x220..=0x223).contains(&code)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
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
pub fn profiles() -> Vec<Profile> {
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
    pub fn key(&self, code: u16) -> Option<u16> {
        match self.buttons.iter().find(|b| b.0 == code) {
            Some(b) => Some(b.1),
            None => (!of_a_pad(code) || code >= 0x220).then_some(code),
        }
    }

    /// The name of the first of `places` ("r2|start") that the pad has, the d-pad's as it is.
    pub fn name(&self, places: &str) -> &str {
        let named = |p: &str| {
            let at = PLACES.iter().find(|b| b.0 == p)?.1;
            self.buttons.iter().find(|b| b.1 == at).map(|b| b.2.as_str())
        };
        if places == "dpad" { "dpad" } else { places.split('|').find_map(named).unwrap_or_default() }
    }
}

/// The profile, of `all`, for an event device: the closest one that names a button it has.
pub fn find(all: &[Profile], f: &File) -> Option<usize> {
    // EVIOCGID: bus, vendor, product, version.
    let mut id = [0u16; 4];
    unsafe { libc::ioctl(f.as_raw_fd(), ior(0x02, 8), id.as_mut_ptr()) };
    // EVIOCGBIT for EV_KEY.
    let keys = bits(f, 0x21, 96);
    let fit = |p: &Profile| p.fits(id[1], id[2]).filter(|_| p.buttons.iter().any(|b| has(&keys, b.0.into())));
    let best =
        all.iter().enumerate().filter_map(|(i, p)| Some((fit(p)?, i))).max_by_key(|&(fit, i)| (fit, all.len() - i));
    best.map(|(_, i)| i)
}

/// Whether a device with no profile sent this: nothing of a pad's goes on then.
pub fn stray(kind: u16, code: u16) -> bool {
    (kind == 1 && of_a_pad(code)) || (kind == 3 && matches!(code, 0x10 | 0x11))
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
