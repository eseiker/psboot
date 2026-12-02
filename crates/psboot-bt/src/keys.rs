//! Pairings: BlueZ's (read only), psboot's own, and others a platform brings.
use std::fs;
use std::path::Path;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    /// As on air: the address's last byte first.
    pub peer: [u8; 6],
    pub kind: u8,
    pub val: [u8; 16],
}

fn addr(s: &str) -> Option<[u8; 6]> {
    let b: Vec<u8> = s.split(':').map(|x| u8::from_str_radix(x, 16).ok()).collect::<Option<_>>()?;
    let mut a: [u8; 6] = b.try_into().ok()?;
    a.reverse();
    Some(a)
}

fn hex16(s: &str) -> Option<[u8; 16]> {
    let s = s.trim();
    (s.len() == 32).then_some(())?;
    let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect::<Option<_>>()?;
    b.try_into().ok()
}

impl Key {
    /// From an address as printed (AA:BB:..) and the key in hex.
    pub fn parse(peer: &str, key: &str, kind: u8) -> Option<Key> {
        Some(Key { peer: addr(peer)?, kind, val: hex16(key)? })
    }
}

/// BlueZ's store: <adapter>/<peer>/info under each var/lib/bluetooth below `root`, and when each was written.
pub fn keys_bluez(root: &Path) -> Vec<(Key, SystemTime)> {
    let mut vars = vec![root.join("var")];
    vars.extend(fs::read_dir(root.join("ostree/deploy")).into_iter().flatten().flatten().map(|d| d.path().join("var")));
    let mut out = vec![];
    for store in vars.iter().map(|v| v.join("lib/bluetooth")) {
        for peer in
            fs::read_dir(store).into_iter().flatten().flatten().flat_map(|a| fs::read_dir(a.path())).flatten().flatten()
        {
            let f = peer.path().join("info");
            let Ok(info) = fs::read_to_string(&f) else {
                continue;
            };
            let Some(peer) = addr(&peer.file_name().to_string_lossy()) else {
                continue;
            };
            let sect = info.split("\n[").find(|s| s.trim_start_matches('[').starts_with("LinkKey]"));
            let get = |k: &str| sect?.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
            if let (Some(val), Some(kind)) =
                (get("Key").and_then(hex16), get("Type").and_then(|t| t.trim().parse().ok()))
            {
                out.push((Key { peer, kind, val }, written(&f)));
            }
        }
    }
    out
}

fn written(f: &Path) -> SystemTime {
    fs::metadata(f).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// psboot's own store, `psboot/bluetooth`: a line a pad, its address, the key's type, the key and its name.
pub fn keys_psboot(f: &Path) -> Vec<(Key, SystemTime)> {
    let text = fs::read_to_string(f).unwrap_or_default();
    let when = written(f);
    text.lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            Key::parse(w.first()?, w.get(2)?, w.get(1)?.parse().ok()?)
        })
        .map(|k| (k, when))
        .collect()
}

/// That store with `k` in it, in place of the pad's line before.
pub fn keep_psboot(text: &str, k: &Key, name: &str) -> String {
    let peer = show(k.peer);
    let mut out: String = text.lines().filter(|l| !l.starts_with(&peer)).map(|l| format!("{l}\n")).collect();
    let val: String = k.val.iter().map(|x| format!("{x:02X}")).collect();
    out += &format!("{peer} {} {val} {name}\n", k.kind);
    out
}

fn show(a: [u8; 6]) -> String {
    a.iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psboot() {
        let k = Key { peer: [3, 2, 1, 0x5e, 0x5a, 0xa0], kind: 4, val: [0xab; 16] };
        let old = "A0:5A:5E:01:02:03 4 00112233445566778899AABBCCDDEEFF Old\n11:22:33:44:55:66 5 FF00FF00FF00FF00FF00FF00FF00FF00 X\n";
        let text = keep_psboot(old, &k, "Wireless Controller");
        assert_eq!(text.lines().count(), 2);
        let f = std::env::temp_dir().join(format!("psboot-bt-own-{}", std::process::id()));
        fs::write(&f, &text).unwrap();
        let keys: Vec<Key> = keys_psboot(&f).into_iter().map(|(k, _)| k).collect();
        fs::remove_file(&f).unwrap();
        assert_eq!(keys[1], k);
        assert_eq!(keys[0].kind, 5);
    }

    #[test]
    fn bluez() {
        let d = std::env::temp_dir().join(format!("psboot-bt-{}", std::process::id()));
        let p = d.join("ostree/deploy/default/var/lib/bluetooth/11:22:33:44:55:66/A0:5A:5E:01:02:03");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("info"), "[General]\nName=Wireless Controller\n\n[LinkKey]\nKey=00112233445566778899AABBCCDDEEFF\nType=4\nPINLength=0\n").unwrap();
        let k: Vec<Key> = keys_bluez(&d).into_iter().map(|(k, _)| k).collect();
        fs::remove_dir_all(&d).unwrap();
        assert_eq!(
            k,
            [Key {
                peer: [3, 2, 1, 0x5e, 0x5a, 0xa0],
                kind: 4,
                val: hex16("00112233445566778899AABBCCDDEEFF").unwrap()
            }]
        );
    }
}
