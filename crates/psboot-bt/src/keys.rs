//! Pairings, as link keys.

#[derive(Clone, PartialEq)]
pub struct Key {
    /// As on air: the address's last byte first.
    pub peer: [u8; 6],
    pub kind: u8,
    pub val: [u8; 16],
    /// What the pad calls itself, where the pairing says.
    pub name: String,
}

/// Without the link key: a log line must not have it.
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Key").field("peer", &self.peer).field("kind", &self.kind).field("name", &self.name).finish()
    }
}

fn addr(s: &str) -> Option<[u8; 6]> {
    let b: Vec<u8> = s.split(':').map(|x| u8::from_str_radix(x, 16).ok()).collect::<Option<_>>()?;
    let mut a: [u8; 6] = b.try_into().ok()?;
    a.reverse();
    Some(a)
}

fn hex16(s: &str) -> Option<[u8; 16]> {
    let s = s.trim();
    (s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())?;
    let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect::<Option<_>>()?;
    b.try_into().ok()
}

/// P-256 authenticated: the kernel refuses all the keys of a LOAD_LINK_KEYS that has one of a later type.
const MAX_KIND: u8 = 8;

impl Key {
    /// From an address as printed (AA:BB:..) and the key in hex.
    pub fn parse(peer: &str, key: &str, kind: u8, name: &str) -> Option<Key> {
        (kind <= MAX_KIND).then_some(())?;
        Some(Key { peer: addr(peer)?, kind, val: hex16(key)?, name: name.into() })
    }
}

/// An address as printed: AA:BB:...
pub fn show(a: [u8; 6]) -> String {
    a.iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        let k = Key::parse("A0:5A:5E:01:02:03", "00112233445566778899AABBCCDDEEFF", 4, "").unwrap();
        assert_eq!((k.peer, k.val[15]), ([3, 2, 1, 0x5e, 0x5a, 0xa0], 0xff));
        assert_eq!(show(k.peer), "A0:5A:5E:01:02:03");
        assert!(!format!("{k:?}").contains("255") && format!("{k:?}").contains("peer"));
        assert!(Key::parse("bad", "00", 4, "").is_none());
        assert!(Key::parse("A0:5A:5E:01:02:03", "00112233445566778899AABBCCDDEEFF", 9, "").is_none());
        // 32 bytes, not 32 hex digits.
        assert!(Key::parse("A0:5A:5E:01:02:03", &format!("0{}0", "é".repeat(15)), 4, "").is_none());
        assert!(Key::parse("A0:5A:5E:01:02:03", &"+1".repeat(16), 4, "").is_none());
    }
}
