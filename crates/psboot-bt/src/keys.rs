//! Pairings: BlueZ's, and others a platform brings.
use super::sdp::{De, de, get, uint};
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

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

/// A pairing made here, for the OS to keep.
#[derive(Clone)]
pub struct Paired {
    pub adapter: [u8; 6],
    pub key: Key,
    pub name: String,
    pub class: u32,
    /// Its SDP records (HID, PnP), each as its bytes.
    pub records: Vec<Vec<u8>>,
}

/// The var directories below `root`: its own, and its ostree deployments'.
fn vars(root: &Path) -> Vec<PathBuf> {
    let mut vars = vec![root.join("var")];
    vars.extend(fs::read_dir(root.join("ostree/deploy")).into_iter().flatten().flatten().map(|d| d.path().join("var")));
    vars
}

/// BlueZ's store: <adapter>/<peer>/info under each var/lib/bluetooth below `root`.
pub fn keys_bluez(root: &Path) -> Vec<Key> {
    let mut out = vec![];
    for store in vars(root).iter().map(|v| v.join("lib/bluetooth")) {
        for peer in
            fs::read_dir(store).into_iter().flatten().flatten().flat_map(|a| fs::read_dir(a.path())).flatten().flatten()
        {
            let Ok(info) = fs::read_to_string(peer.path().join("info")) else {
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
                out.push(Key { peer, kind, val });
            }
        }
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn show(a: [u8; 6]) -> String {
    a.iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Writes `p` into BlueZ's store below `root`, where bluetoothd and [`keys_bluez`] read it; returns how many
/// stores took it.
pub fn save_bluez(root: &Path, p: &Paired) -> io::Result<usize> {
    let recs: Vec<(De, &[u8])> = p.records.iter().filter_map(|r| Some((de(r)?.0, &r[..]))).collect();
    let class = |d: &De, uuid: u32| matches!(get(d, 1), Some(De::List(l)) if l.contains(&De::Uuid(uuid)));
    let services: String = [0x1124, 0x1200]
        .iter()
        .filter(|&&u| recs.iter().any(|(d, _)| class(d, u)))
        .map(|u| format!("0000{u:04x}-0000-1000-8000-00805f9b34fb;"))
        .collect();
    let (name, k) = (&p.name, &p.key);
    let mut info = format!(
        "[General]\nName={name}\nClass=0x{:06x}\nSupportedTechnologies=BR/EDR;\nTrusted=true\nBlocked=false\n\
         Services={services}\n\n[LinkKey]\nKey={}\nType={}\nPINLength=0\n",
        p.class,
        hex(&k.val),
        k.kind
    );
    if let Some((d, _)) = recs.iter().find(|(d, _)| class(d, 0x1200)) {
        let v = |a| uint(get(d, a));
        info += &format!(
            "\n[DeviceID]\nSource={}\nVendor={}\nProduct={}\nVersion={}\n",
            v(0x205),
            v(0x201),
            v(0x202),
            v(0x203)
        );
    }
    let mut cache = format!("[General]\nName={name}\n\n[ServiceRecords]\n");
    for (d, raw) in &recs {
        cache += &format!("0x{:08X}={}\n", uint(get(d, 0)), hex(raw));
    }
    let mut n = 0;
    for var in vars(root).into_iter().filter(|v| v.join("lib").is_dir()) {
        let at = var.join("lib/bluetooth").join(show(p.adapter));
        for d in [show(k.peer), "cache".into()] {
            DirBuilder::new().recursive(true).mode(0o700).create(at.join(d))?;
        }
        fs::write(at.join(show(k.peer)).join("info"), &info)?;
        fs::write(at.join("cache").join(show(k.peer)), &cache)?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved() {
        let d = std::env::temp_dir().join(format!("psboot-bt-save-{}", std::process::id()));
        fs::create_dir_all(d.join("ostree/deploy/default/var/lib")).unwrap();
        let key = Key { peer: [3, 2, 1, 0x5e, 0x5a, 0xa0], kind: 4, val: [0xab; 16] };
        // A PnP record: handle 0x10001, class 0x1200, vendor 0x054c.
        let rec = vec![
            0x35, 22, 0x09, 0, 0, 0x0a, 0, 1, 0, 1, 0x09, 0, 1, 0x35, 3, 0x19, 0x12, 0x00, 0x09, 2, 1, 0x09, 5, 0x4c,
        ];
        let p = Paired {
            adapter: [6, 5, 4, 3, 2, 1],
            key: key.clone(),
            name: "Pad".into(),
            class: 0x2508,
            records: vec![rec],
        };
        assert_eq!(save_bluez(&d, &p).unwrap(), 1);
        let at = d.join("ostree/deploy/default/var/lib/bluetooth/01:02:03:04:05:06");
        let info = fs::read_to_string(at.join("A0:5A:5E:01:02:03/info")).unwrap();
        let cache = fs::read_to_string(at.join("cache/A0:5A:5E:01:02:03")).unwrap();
        let k = keys_bluez(&d);
        fs::remove_dir_all(&d).unwrap();
        assert_eq!(k, [key]);
        assert!(info.contains("Services=00001200-0000-1000-8000-00805f9b34fb;\n"), "{info}");
        assert!(info.contains("Vendor=1356\n"), "{info}");
        assert!(cache.contains("\n0x00010001=3516"), "{cache}");
    }

    #[test]
    fn bluez() {
        let d = std::env::temp_dir().join(format!("psboot-bt-{}", std::process::id()));
        let p = d.join("ostree/deploy/default/var/lib/bluetooth/11:22:33:44:55:66/A0:5A:5E:01:02:03");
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
