//! newc cpio from a list of entries, so device nodes need no root. Lines on stdin: `file <path> <source> <mode>`,
//! `dir <path> <mode>`, `nod <path> <mode> c <major> <minor>`, `slink <path> <target>`.

use crate::Result;
use psboot_core::cpio::{CHR, DIR, Entry, FILE, LINK, write};
use std::io::{BufRead, Write};

pub fn run() -> Result {
    let lines: Vec<String> =
        std::io::stdin().lock().lines().collect::<std::io::Result<_>>().map_err(|e| e.to_string())?;
    let oct = |s: &str| u32::from_str_radix(s, 8).map_err(|e| format!("{s}: {e}"));
    let num = |s: &str| s.parse::<u32>().map_err(|e| format!("{s}: {e}"));
    let mut files = vec![];
    for line in &lines {
        if let ["file", _, src, _] = line.split_whitespace().collect::<Vec<_>>()[..] {
            files.push(std::fs::read(src).map_err(|e| format!("{src}: {e}"))?);
        }
    }
    let mut data = files.iter();
    let mut entries = vec![];
    for line in &lines {
        let e = match line.split_whitespace().collect::<Vec<_>>()[..] {
            [] => continue,
            ["file", path, _, mode] => Entry::new(path, FILE | oct(mode)?, data.next().unwrap()),
            ["dir", path, mode] => Entry::new(path, DIR | oct(mode)?, &[]),
            ["nod", path, mode, "c", major, minor] => {
                Entry { rdev: (num(major)?, num(minor)?), ..Entry::new(path, CHR | oct(mode)?, &[]) }
            }
            ["slink", path, target] => Entry::new(path, LINK | 0o777, target.as_bytes()),
            _ => return Err(format!("cpio: {line}")),
        };
        entries.push(e);
    }
    let c = write(entries).map_err(|e| e.to_string())?;
    std::io::stdout().write_all(&c).map_err(|e| e.to_string())
}
