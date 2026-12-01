//! Unified kernel images: PE files whose .linux, .initrd, .cmdline and
//! .osrel sections kexec_file_load needs apart (it takes bzImages only).
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

struct Section {
    name: String,
    at: u64,
    len: u64,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a UKI: {what}"))
}

fn sections(f: &mut File) -> io::Result<Vec<Section>> {
    let mut head = [0u8; 64];
    f.seek(SeekFrom::Start(0))?;
    f.read_exact(&mut head)?;
    if &head[..2] != b"MZ" {
        return Err(bad("no MZ"));
    }
    let pe = u32_at(&head, 0x3c) as u64;
    let mut coff = [0u8; 24];
    f.seek(SeekFrom::Start(pe))?;
    f.read_exact(&mut coff)?;
    if &coff[..4] != b"PE\0\0" {
        return Err(bad("no PE header"));
    }
    let (count, opt) = (u16_at(&coff, 6) as usize, u16_at(&coff, 20) as u64);
    let mut table = vec![0u8; count.min(96) * 40];
    f.seek(SeekFrom::Start(pe + 24 + opt))?;
    f.read_exact(&mut table)?;
    Ok(table
        .chunks_exact(40)
        .map(|s| {
            let name = String::from_utf8_lossy(&s[..8]).trim_end_matches('\0').to_string();
            // The data is padded to the file alignment; the virtual size is what counts.
            let (virt, raw) = (u32_at(s, 8), u32_at(s, 16));
            let len = if virt == 0 { raw } else { virt.min(raw) };
            Section { name, at: u32_at(s, 20) as u64, len: len as u64 }
        })
        .collect())
}

fn find<'a>(s: &'a [Section], name: &str) -> Option<&'a Section> {
    s.iter().find(|x| x.name == name)
}

fn text(f: &mut File, s: &Section) -> io::Result<String> {
    let mut b = vec![0u8; s.len as usize];
    f.seek(SeekFrom::Start(s.at))?;
    f.read_exact(&mut b)?;
    Ok(String::from_utf8_lossy(&b).trim_end_matches('\0').trim().to_string())
}

/// Its command line and os-release, for the menu and the entry id.
pub struct Info {
    pub cmdline: String,
    pub osrel: String,
}

pub fn info(path: &Path) -> io::Result<Info> {
    let mut f = File::open(path)?;
    let s = sections(&mut f)?;
    if find(&s, ".linux").is_none() {
        return Err(bad("no .linux"));
    }
    let get = |f: &mut File, n| find(&s, n).map_or(Ok(String::new()), |x| text(f, x));
    Ok(Info { cmdline: get(&mut f, ".cmdline")?, osrel: get(&mut f, ".osrel")? })
}

/// An os-release value, unquoted.
pub fn osrel<'a>(osrel: &'a str, key: &str) -> Option<&'a str> {
    osrel.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().trim_matches(['"', '\'']))
}

/// The kernel and initrd as files in `dir`. A UKI without an initrd gets an
/// empty cpio archive: kexec_file_load wants one.
pub fn split(path: &Path, dir: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let mut f = File::open(path)?;
    let s = sections(&mut f)?;
    fs::create_dir_all(dir)?;
    let (kernel, initrd) = (dir.join("linux"), dir.join("initrd"));
    let mut copy = |name: &str, to: &Path| -> io::Result<bool> {
        let Some(x) = find(&s, name) else { return Ok(false) };
        f.seek(SeekFrom::Start(x.at))?;
        let n = io::copy(&mut (&mut f).take(x.len), &mut File::create(to)?)?;
        if n != x.len { Err(bad("section past the end of the file")) } else { Ok(true) }
    };
    if !copy(".linux", &kernel)? {
        return Err(bad("no .linux"));
    }
    if !copy(".initrd", &initrd)? {
        fs::write(&initrd, EMPTY_CPIO)?;
    }
    Ok((kernel, initrd))
}

const EMPTY_CPIO: &[u8] = b"07070100000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000B00000000TRAILER!!!\0\0\0\0";

#[cfg(test)]
mod tests {
    use super::*;

    /// A PE with the sections of a UKI, as ukify lays them out.
    pub fn fake(dir: &Path, parts: &[(&str, &[u8])]) -> PathBuf {
        let mut pe = vec![0u8; 0x80];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        pe[0x46..0x48].copy_from_slice(&(parts.len() as u16).to_le_bytes());
        pe[0x54..0x56].copy_from_slice(&0x20u16.to_le_bytes());
        let table = 0x40 + 24 + 0x20;
        pe.resize(table + parts.len() * 40, 0);
        let mut at = (pe.len() as u32).div_ceil(0x200) * 0x200;
        let mut data = vec![];
        for (i, (name, d)) in parts.iter().enumerate() {
            let e = table + i * 40;
            pe[e..e + name.len()].copy_from_slice(name.as_bytes());
            pe[e + 8..e + 12].copy_from_slice(&(d.len() as u32).to_le_bytes());
            let raw = (d.len() as u32).div_ceil(0x200) * 0x200;
            pe[e + 16..e + 20].copy_from_slice(&raw.to_le_bytes());
            pe[e + 20..e + 24].copy_from_slice(&at.to_le_bytes());
            data.push((at as usize, *d));
            at += raw;
        }
        pe.resize(at as usize, 0);
        for (o, d) in data {
            pe[o..o + d.len()].copy_from_slice(d);
        }
        let p = dir.join("test.efi");
        fs::write(&p, pe).unwrap();
        p
    }

    #[test]
    fn split_and_info() {
        let dir = std::env::temp_dir().join(format!("psboot-uki-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let rel = b"NAME=Fedora\nPRETTY_NAME=\"Fedora Linux 44\"\nVERSION_ID=44\n";
        let p = fake(&dir, &[(".osrel", rel), (".cmdline", b"composefs=abc rw\n\0"), (".linux", b"KERNEL")]);
        let i = info(&p).unwrap();
        assert_eq!(i.cmdline, "composefs=abc rw");
        assert_eq!(osrel(&i.osrel, "PRETTY_NAME"), Some("Fedora Linux 44"));
        assert_eq!(osrel(&i.osrel, "NAME"), Some("Fedora"));
        let (k, r) = split(&p, &dir.join("out")).unwrap();
        assert_eq!(fs::read(k).unwrap(), b"KERNEL");
        assert_eq!(fs::read(r).unwrap(), EMPTY_CPIO);
        assert_eq!(EMPTY_CPIO.len() % 4, 0);
        assert!(info(&dir.join("out/linux")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
