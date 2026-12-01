//! Pairings: the loader's copy of the PS5 OS's, and BlueZ's.
use std::fs;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    /// As on air: the address's last byte first.
    pub peer: [u8; 6],
    pub kind: u8,
    pub val: [u8; 16],
}

fn addr(s: &str) -> Option<[u8; 6]> {
    let b: Vec<u8> = s
        .split(':')
        .map(|x| u8::from_str_radix(x, 16).ok())
        .collect::<Option<_>>()?;
    let mut a: [u8; 6] = b.try_into().ok()?;
    a.reverse();
    Some(a)
}

fn hex16(s: &str) -> Option<[u8; 16]> {
    let s = s.trim();
    (s.len() == 32).then_some(())?;
    let b: Vec<u8> = (0..16)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok())
        .collect::<Option<_>>()?;
    b.try_into().ok()
}

/// The string value of "name" in a flat JSON object.
fn field<'a>(obj: &'a str, name: &str) -> Option<&'a str> {
    let rest = &obj[obj.find(&format!("\"{name}\""))? + name.len() + 2..];
    let rest = rest
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    Some(&rest[..rest.find('"')?])
}

/// ps5-bt-sync.json, the loader's copy of the PS5 OS's pairings.
pub fn keys_json(text: &str) -> Vec<Key> {
    let Some(at) = text.find("\"devices\"") else {
        return vec![];
    };
    text[at..]
        .split('{')
        .skip(1)
        .filter_map(|o| {
            let o = &o[..o.find('}')?];
            Some(Key {
                peer: addr(field(o, "peer")?)?,
                kind: 4,
                val: hex16(field(o, "key")?)?,
            })
        })
        .collect()
}

/// BlueZ's store: <adapter>/<peer>/info under each var/lib/bluetooth below `root`.
pub fn keys_bluez(root: &Path) -> Vec<Key> {
    let mut vars = vec![root.join("var")];
    vars.extend(
        fs::read_dir(root.join("ostree/deploy"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|d| d.path().join("var")),
    );
    let mut out = vec![];
    for store in vars.iter().map(|v| v.join("lib/bluetooth")) {
        for peer in fs::read_dir(store)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|a| fs::read_dir(a.path()))
            .flatten()
            .flatten()
        {
            let Ok(info) = fs::read_to_string(peer.path().join("info")) else {
                continue;
            };
            let Some(peer) = addr(&peer.file_name().to_string_lossy()) else {
                continue;
            };
            let sect = info
                .split("\n[")
                .find(|s| s.trim_start_matches('[').starts_with("LinkKey]"));
            let get = |k: &str| {
                sect?
                    .lines()
                    .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
            };
            if let (Some(val), Some(kind)) = (
                get("Key").and_then(hex16),
                get("Type").and_then(|t| t.trim().parse().ok()),
            ) {
                out.push(Key { peer, kind, val });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json() {
        let j = r#"{"version":2,"adapter":null,"devices":[{"peer":"A0:5A:5E:01:02:03","name":"Wireless Controller","class":9480,"type":4,"key":"00112233445566778899AABBCCDDEEFF"},{"peer": "bad","key":"00"}],"skipped":0}"#;
        let k = keys_json(j);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].peer, [3, 2, 1, 0x5e, 0x5a, 0xa0]);
        assert_eq!(k[0].val[0], 0x00);
        assert_eq!(k[0].val[15], 0xff);
        assert!(keys_json("{}").is_empty());
    }

    #[test]
    fn bluez() {
        let d = std::env::temp_dir().join(format!("ps5boot-bt-{}", std::process::id()));
        let p =
            d.join("ostree/deploy/default/var/lib/bluetooth/11:22:33:44:55:66/A0:5A:5E:01:02:03");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("info"), "[General]\nName=Wireless Controller\n\n[LinkKey]\nKey=00112233445566778899AABBCCDDEEFF\nType=4\nPINLength=0\n").unwrap();
        let k = keys_bluez(&d);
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
