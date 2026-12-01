//! newc cpio from a list of entries, so device nodes need no root. Lines on stdin: `file <path> <source> <mode>`,
//! `dir <path> <mode>`, `nod <path> <mode> c <major> <minor>`, `slink <path> <target>`.

use crate::Result;
use std::io::{BufRead, Write};

pub fn run() -> Result {
    let mut out = Vec::new();
    let mut ino = 1;
    let oct = |s: &str| u32::from_str_radix(s, 8).map_err(|e| format!("{s}: {e}"));
    let num = |s: &str| s.parse::<u32>().map_err(|e| format!("{s}: {e}"));
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let w: Vec<&str> = line.split_whitespace().collect();
        let (name, mode, data, rdev) = match w[..] {
            [] => continue,
            ["file", path, src, mode] => {
                (path, 0o100000 | oct(mode)?, std::fs::read(src).map_err(|e| format!("{src}: {e}"))?, (0, 0))
            }
            ["dir", path, mode] => (path, 0o040000 | oct(mode)?, vec![], (0, 0)),
            ["nod", path, mode, "c", major, minor] => (path, 0o020000 | oct(mode)?, vec![], (num(major)?, num(minor)?)),
            ["slink", path, target] => (path, 0o120777, target.as_bytes().to_vec(), (0, 0)),
            _ => return Err(format!("cpio: {line}")),
        };
        entry(&mut out, ino, name, mode, &data, rdev);
        ino += 1;
    }
    entry(&mut out, ino, "TRAILER!!!", 0, &[], (0, 0));
    std::io::stdout().write_all(&out).map_err(|e| e.to_string())
}

fn entry(out: &mut Vec<u8>, ino: u32, name: &str, mode: u32, data: &[u8], rdev: (u32, u32)) {
    let name = name.trim_start_matches('/');
    let fields = [ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, rdev.0, rdev.1, name.len() as u32 + 1, 0];
    out.extend(b"070701");
    fields.iter().for_each(|f| out.extend(format!("{f:08X}").as_bytes()));
    out.extend(name.as_bytes());
    out.push(0);
    pad(out);
    out.extend(data);
    pad(out);
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}
