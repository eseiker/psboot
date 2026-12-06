extern crate std;
use super::*;
use std::vec;
use std::vec::Vec;

/// wimlib's: image 1 a readme, image 2 (boot) Windows/System32/{winpeshl.exe (/usr/bin/true), count.txt (seq 1
/// 9000)} and sources/same.exe, a copy of winpeshl.exe.
const WIM: &[u8] = include_bytes!("test.wim");

struct Mem<'a>(&'a [u8]);

impl Read for Mem<'_> {
    fn read(&mut self, at: u64, buf: &mut [u8]) -> bool {
        let at = at as usize;
        match self.0.get(at..at + buf.len()) {
            Some(b) => {
                buf.copy_from_slice(b);
                true
            }
            None => false,
        }
    }
}

fn read(wim: &[u8], h: &Header, res: &Res) -> Vec<u8> {
    let mut out = vec![0; res.raw as usize];
    h.resource(&mut Mem(wim), res, &mut out, &mut [0; CHUNK]).unwrap();
    out
}

/// The file at `path` in the boot image, checked against its hash.
fn file(wim: &[u8], path: &[&str]) -> Vec<u8> {
    let h = Header::read(&mut Mem(wim)).unwrap();
    let meta = read(wim, &h, &h.boot());
    let lookup = read(wim, &h, &h.lookup());
    let hash = hash(&meta, find(&meta, path).unwrap()).unwrap();
    let data = read(wim, &h, &entry(&lookup, &hash).unwrap());
    assert_eq!(sha1(&data), hash);
    data
}

#[test]
fn sha1_known() {
    assert_eq!(sha1(b"abc")[..4], [0xa9, 0x99, 0x3e, 0x36]);
    assert_eq!(sha1(&[b'a'; 1000])[..4], [0x29, 0x1e, 0x9a, 0x6c]);
}

#[test]
fn reads_files() {
    let count: Vec<u8> = (1..=9000).flat_map(|n| std::format!("{n}\n").into_bytes()).collect();
    assert_eq!(file(WIM, &["windows", "SYSTEM32", "count.txt"]), count);
    assert_eq!(file(WIM, &["Windows", "System32", "winpeshl.exe"]).len(), 26936);
    let h = Header::read(&mut Mem(WIM)).unwrap();
    let meta = read(WIM, &h, &h.boot());
    assert_eq!(find(&meta, &["Windows", "nothing"]), None);
}

/// The WIM with winpeshl.exe made `program`, after `edit` had the tail's metadata.
fn patched(program: &[u8], edit: impl FnOnce(&mut [u8])) -> Vec<u8> {
    let h = Header::read(&mut Mem(WIM)).unwrap();
    let (boot, lookup) = (h.boot(), h.lookup());
    let (lookup_at, program_at) = layout(boot.raw as usize, lookup.raw as usize);
    let mut tail = vec![0; program_at + program.len()];
    h.resource(&mut Mem(WIM), &boot, &mut tail[..boot.raw as usize], &mut [0; CHUNK]).unwrap();
    h.resource(&mut Mem(WIM), &lookup, &mut tail[lookup_at..lookup_at + lookup.raw as usize], &mut [0; CHUNK]).unwrap();
    tail[program_at..].copy_from_slice(program);
    edit(&mut tail[..boot.raw as usize]);
    let at = find(&tail[..boot.raw as usize], &["Windows", "System32", "winpeshl.exe"]).unwrap();
    let p = patch(&h, WIM.len() as u64, &mut tail, at).unwrap();
    let mut out = WIM.to_vec();
    out[..HEADER].copy_from_slice(&p.header);
    out.resize(p.tail as usize, 0);
    out.extend(&tail);
    out
}

#[test]
fn patches() {
    let program = b"MZ the helper".to_vec();
    let out = patched(&program, |_| {});
    assert_eq!(file(&out, &["Windows", "System32", "winpeshl.exe"]), program);
    assert_eq!(file(&out, &["sources", "same.exe"]), program);
    assert_eq!(file(&out, &["Windows", "System32", "count.txt"]), file(WIM, &["Windows", "System32", "count.txt"]));
    // wimlib agrees, where it is.
    let path = std::env::temp_dir().join("psboot-wim-patched.wim");
    std::fs::write(&path, &out).unwrap();
    if let Ok(o) = std::process::Command::new("wimlib-imagex").arg("verify").arg(&path).output() {
        assert!(o.status.success(), "{}", std::string::String::from_utf8_lossy(&o.stderr));
    }
}

/// The old hash's bytes where they are no hash (here a file's times) stay as they are.
#[test]
fn patches_only_hashes() {
    let program = b"MZ the helper";
    let mut times = [0; 20];
    let out = patched(program, |meta| {
        let old = hash(meta, find(meta, &["Windows", "System32", "winpeshl.exe"]).unwrap()).unwrap();
        let count = find(meta, &["Windows", "System32", "count.txt"]).unwrap();
        meta[count + 40..count + 60].copy_from_slice(&old);
        times = old;
    });
    let h = Header::read(&mut Mem(&out)).unwrap();
    let meta = read(&out, &h, &h.boot());
    let count = find(&meta, &["Windows", "System32", "count.txt"]).unwrap();
    assert_eq!(meta[count + 40..count + 60], times);
    assert_eq!(file(&out, &["Windows", "System32", "winpeshl.exe"]), program);
}

/// Every resource of `wim` read back to its hash; PSBOOT_WIM=<file> checks another.
#[test]
fn all_resources() {
    let other = std::env::var("PSBOOT_WIM").ok().map(|p| std::fs::read(p).unwrap());
    for wim in [Some(WIM.to_vec()), other].into_iter().flatten() {
        let h = Header::read(&mut Mem(&wim)).unwrap();
        let lookup = read(&wim, &h, &h.lookup());
        for e in lookup.chunks_exact(ENTRY) {
            let data = read(&wim, &h, &Res::parse(e));
            assert_eq!(sha1(&data), e[30..50]);
        }
    }
}
