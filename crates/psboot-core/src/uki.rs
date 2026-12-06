//! Unified kernel images: PE files whose .linux, .initrd, .cmdline and
//! .osrel sections kexec_file_load needs apart (it takes bzImages only).
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

struct Section {
    name: String,
    at: u64,
    len: u64,
    /// Its size in memory, zeros after `len`.
    virt: u64,
}

/// The most entries of a section table read: a UKI with profiles has a few dozen.
const SECTIONS_MAX: usize = 96;
/// The largest text section read (.cmdline, .osrel, .profile): one of a megabyte is no command line.
const TEXT_MAX: u64 = 1 << 20;
/// The largest .dtb read.
pub const DTB_MAX: u64 = 8 << 20;

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a UKI: {what}"))
}

fn sections(f: &mut (impl Read + Seek)) -> io::Result<Vec<Section>> {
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
    let mut table = vec![0u8; count.min(SECTIONS_MAX) * 40];
    f.seek(SeekFrom::Start(pe + 24 + opt))?;
    f.read_exact(&mut table)?;
    Ok(table
        .chunks_exact(40)
        .map(|s| {
            let name = String::from_utf8_lossy(&s[..8]).trim_end_matches('\0').to_string();
            // The data is padded to the file alignment; the virtual size is what counts.
            let (virt, raw) = (u32_at(s, 8), u32_at(s, 16));
            let len = if virt == 0 { raw } else { virt.min(raw) };
            Section { name, at: u32_at(s, 20) as u64, len: len as u64, virt: if virt == 0 { raw } else { virt } as u64 }
        })
        .collect())
}

fn find<'a>(s: &[&'a Section], name: &str) -> Option<&'a Section> {
    s.iter().find(|x| x.name == name).copied()
}

/// The sections of profile `n` of a multi-profile UKI, with its `.profile` first: its own, and the base ones
/// (those before the first `.profile`) it has none of by name. A UKI without profiles has the one, 0.
fn profile(s: &[Section], n: u32) -> io::Result<Vec<&Section>> {
    let marks: Vec<usize> = s.iter().enumerate().filter(|(_, x)| x.name == ".profile").map(|(i, _)| i).collect();
    let Some(&first) = marks.first() else {
        return if n == 0 { Ok(s.iter().collect()) } else { Err(bad("no profiles")) };
    };
    let at = *marks.get(n as usize).ok_or_else(|| bad("no such profile"))?;
    let own = &s[at..marks.get(n as usize + 1).copied().unwrap_or(s.len())];
    let base = s[..first].iter().filter(|b| !own.iter().any(|o| o.name == b.name));
    Ok(own.iter().chain(base).collect())
}

/// How many profiles a UKI has, from 1.
fn profiles(s: &[Section]) -> u32 {
    (s.iter().filter(|x| x.name == ".profile").count() as u32).max(1)
}

/// A section of text.
fn text(f: &mut (impl Read + Seek), s: &Section) -> io::Result<String> {
    if s.len > TEXT_MAX {
        return Err(bad("a text section that large"));
    }
    let mut b = vec![0u8; s.len as usize];
    f.seek(SeekFrom::Start(s.at))?;
    f.read_exact(&mut b)?;
    Ok(String::from_utf8_lossy(&b).trim_end_matches('\0').trim().to_string())
}

/// Its command line and os-release, for the menu and the entry id, of one profile; how many it has, and that
/// profile's own `.profile` (ID=, TITLE=).
pub struct Info {
    pub cmdline: String,
    pub osrel: String,
    pub profiles: u32,
    pub profile: String,
}

/// [`info_at`] profile 0, as a firmware boots it.
pub fn info(path: &Path) -> io::Result<Info> {
    info_at(&mut crate::open_file(path, 0)?, 0)
}

/// [`info`] of profile `n` of a UKI that is read already.
pub fn info_at(f: &mut (impl Read + Seek), n: u32) -> io::Result<Info> {
    let all = sections(f)?;
    let s = profile(&all, n)?;
    if find(&s, ".linux").is_none() {
        return Err(bad("no .linux"));
    }
    let mut get = |n| find(&s, n).map_or(Ok(String::new()), |x| text(f, x));
    let (cmdline, osrel, profile) = (get(".cmdline")?, get(".osrel")?, get(".profile")?);
    Ok(Info { cmdline, osrel, profiles: profiles(&all), profile })
}

/// An os-release value, unquoted; the last, when a key is given twice.
pub fn osrel<'a>(osrel: &'a str, key: &str) -> Option<&'a str> {
    let v = osrel.lines().filter_map(|l| l.strip_prefix(key)?.strip_prefix('=')).next_back()?;
    Some(v.trim().trim_matches(['"', '\'']))
}

/// The sections systemd-stub measures into PCR 11, in its order: its unified sections but .pcrsig, and
/// .dtbauto, which psboot does not choose.
const MEASURED: [&str; 13] = [
    ".linux", ".osrel", ".cmdline", ".initrd", ".ucode", ".splash", ".dtb", ".uname", ".sbat", ".pcrpkey", ".profile",
    ".hwids", ".efifw",
];

/// What systemd-stub measures of profile `n`, to `each`: each section's name and its data as it has it in memory.
pub fn measured(
    f: &mut (impl Read + Seek),
    n: u32,
    mut each: impl FnMut(&str, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let all = sections(f)?;
    let s = profile(&all, n)?;
    for name in MEASURED {
        let Some(x) = find(&s, name) else { continue };
        f.seek(SeekFrom::Start(x.at))?;
        each(name, &mut f.by_ref().take(x.len).chain(io::repeat(0).take(x.virt.saturating_sub(x.len))))?;
    }
    Ok(())
}

/// Profile `n`'s DeviceTree (.dtb), if it has one.
pub fn dtb(path: &Path, n: u32) -> io::Result<Option<Vec<u8>>> {
    let mut f = crate::open_file(path, 0)?;
    let all = sections(&mut f)?;
    let Some(x) = find(&profile(&all, n)?, ".dtb") else { return Ok(None) };
    if x.len > DTB_MAX {
        return Err(bad("a .dtb that large"));
    }
    let mut b = vec![0; x.len as usize];
    f.seek(SeekFrom::Start(x.at))?;
    f.read_exact(&mut b)?;
    Ok(Some(b))
}

/// The kernel and initrd as files in `dir`. A UKI without an initrd gets an
/// empty cpio archive: kexec_file_load wants one.
pub fn split(path: &Path, dir: &Path) -> io::Result<(PathBuf, PathBuf)> {
    split_at(&mut crate::open_file(path, 0)?, dir, 0)
}

/// [`split`] of profile `n` of a UKI that is read already.
pub fn split_at(f: &mut (impl Read + Seek), dir: &Path, n: u32) -> io::Result<(PathBuf, PathBuf)> {
    let all = sections(f)?;
    let s = profile(&all, n)?;
    fs::create_dir_all(dir)?;
    let (kernel, initrd) = (dir.join("linux"), dir.join("initrd"));
    let mut copy = |name: &str, to: &Path| -> io::Result<bool> {
        let Some(x) = find(&s, name) else { return Ok(false) };
        f.seek(SeekFrom::Start(x.at))?;
        let n = io::copy(&mut f.by_ref().take(x.len), &mut File::create(to)?)?;
        if n == x.len { Ok(true) } else { Err(bad("section past the end of the file")) }
    };
    if !copy(".linux", &kernel)? {
        return Err(bad("no .linux"));
    }
    if !copy(".initrd", &initrd)? {
        fs::write(&initrd, crate::cpio::EMPTY)?;
    }
    Ok((kernel, initrd))
}

/// A UKI: `stub` (a PE32+ EFI application, unsigned) with `parts` as sections after its own, as ukify lays them out.
pub fn build(stub: &[u8], parts: &[(&str, &[u8])]) -> io::Result<Vec<u8>> {
    let field = |i: usize| stub.get(i..i + 4).map(|_| u32_at(stub, i) as usize).ok_or_else(|| bad("short stub"));
    let pe = field(0x3c)?;
    if stub.get(pe..pe + 4) != Some(b"PE\0\0") || stub.get(pe + 24..pe + 26) != Some(&[0x0b, 2]) {
        return Err(bad("stub is not a PE32+ file"));
    }
    let (count, opt) = (u16_at(stub, pe + 6) as usize, pe + 24);
    let table = opt + u16_at(stub, pe + 20) as usize;
    let (salign, falign, headers) = (field(opt + 32)?, field(opt + 36)?, field(opt + 60)?);
    // Up to the security directory (its certificates), which must be empty.
    if table < opt + 152 || salign == 0 || falign == 0 {
        return Err(bad("stub's optional header is short, or has no alignment"));
    }
    if table + (count + parts.len()) * 40 > headers || field(opt + 144)? != 0 {
        return Err(bad("no room in the stub's headers, or the stub is signed"));
    }
    let sections = u16::try_from(count + parts.len()).map_err(|_| bad("too many sections"))?;
    let (mut va, mut raw) = (0, 0);
    for s in (0..count).map(|i| table + i * 40) {
        va = va.max(field(s + 12)? + field(s + 8)?);
        raw = raw.max(field(s + 20)? + field(s + 16)?);
    }
    let mut out = stub.get(..raw.max(headers)).ok_or_else(|| bad("stub shorter than its headers say"))?.to_vec();
    for (i, (name, data)) in parts.iter().enumerate() {
        let s = table + (count + i) * 40;
        va = va.next_multiple_of(salign);
        let at = out.len().next_multiple_of(falign);
        let size = data.len().next_multiple_of(falign);
        out[s..s + 40].fill(0);
        out[s..s + name.len().min(8)].copy_from_slice(&name.as_bytes()[..name.len().min(8)]);
        for (o, v) in [(8, data.len()), (12, va), (16, size), (20, at), (36, 0x4000_0040)] {
            out[s + o..s + o + 4].copy_from_slice(&u32::try_from(v).map_err(|_| bad("too big"))?.to_le_bytes());
        }
        out.resize(at, 0);
        out.extend_from_slice(data);
        out.resize(at + size, 0);
        va += data.len();
    }
    out[pe + 6..pe + 8].copy_from_slice(&sections.to_le_bytes());
    let image = u32::try_from(va.next_multiple_of(salign)).map_err(|_| bad("too big"))?;
    out[opt + 56..opt + 60].copy_from_slice(&image.to_le_bytes());
    out[opt + 64..opt + 68].fill(0);
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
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
    fn build_on_a_stub() {
        // A PE32+ with one section and headers with room for three more.
        let mut stub = vec![0u8; 0x400];
        stub[..2].copy_from_slice(b"MZ");
        stub[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        stub[0x40..0x44].copy_from_slice(b"PE\0\0");
        stub[0x46] = 1;
        stub[0x54] = 0xf0;
        stub[0x58..0x5a].copy_from_slice(&[0x0b, 2]);
        for (o, v) in [(32, 0x1000u32), (36, 0x200), (56, 0x2000), (60, 0x200)] {
            stub[0x58 + o..0x5c + o].copy_from_slice(&v.to_le_bytes());
        }
        let s = 0x58 + 0xf0;
        stub[s..s + 5].copy_from_slice(b".text");
        for (o, v) in [(8, 0x10u32), (12, 0x1000), (16, 0x200), (20, 0x400)] {
            stub[s + o..s + o + 4].copy_from_slice(&v.to_le_bytes());
        }
        stub.resize(0x600, 0xcc);
        let parts: [(&str, &[u8]); 3] = [(".cmdline", b"quiet\0"), (".initrd", b"CPIO"), (".linux", b"KERNEL")];
        let uki = build(&stub, &parts).unwrap();
        assert_eq!((&uki[0x400..0x600], u16_at(&uki, 0x46)), (&stub[0x400..0x600], 4));
        assert_eq!(u32_at(&uki, 0x58 + 56), 0x5000);
        let dir = std::env::temp_dir().join(format!("psboot-uki-build-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("u.efi"), &uki).unwrap();
        assert_eq!(info(&dir.join("u.efi")).unwrap().cmdline, "quiet");
        let (k, r) = split(&dir.join("u.efi"), &dir.join("out")).unwrap();
        assert_eq!((fs::read(k).unwrap(), fs::read(r).unwrap()), (b"KERNEL".to_vec(), b"CPIO".to_vec()));
        assert!(build(&uki, &parts).is_err(), "no room for three more");
        // Cut short: in its headers, where the new sections' entries go, and in its own section.
        assert!(build(&stub[..0x1c0], &parts).is_err() && build(&stub[..0x5ff], &parts).is_err());
        let mut odd = stub.clone();
        odd[0x58 + 36..0x58 + 40].fill(0);
        assert!(build(&odd, &parts).is_err(), "no file alignment");
        odd = stub.clone();
        odd[0x54] = 0x40;
        assert!(build(&odd, &parts).is_err(), "an optional header without a security directory");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn split_and_info() {
        let dir = std::env::temp_dir().join(format!("psboot-uki-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let rel = b"NAME=Fedora\nPRETTY_NAME=\"Fedora Linux 44\"\nVERSION_ID=44\n";
        let p = fake(&dir, &[(".osrel", rel), (".cmdline", b"root=LABEL=os rw\n\0"), (".linux", b"KERNEL")]);
        let i = info(&p).unwrap();
        assert_eq!(i.cmdline, "root=LABEL=os rw");
        assert_eq!(osrel(&i.osrel, "PRETTY_NAME"), Some("Fedora Linux 44"));
        assert_eq!(osrel(&i.osrel, "NAME"), Some("Fedora"));
        let (k, r) = split(&p, &dir.join("out")).unwrap();
        assert_eq!(fs::read(k).unwrap(), b"KERNEL");
        assert_eq!(fs::read(r).unwrap(), crate::cpio::EMPTY);
        assert_eq!(crate::cpio::EMPTY.len() % 4, 0);
        assert!(info(&dir.join("out/linux")).is_err());
        // A command line of 4 GiB in a file with holes.
        let mut pe = fs::read(&p).unwrap();
        let e = 0x40 + 24 + 0x20 + 40;
        pe[e + 8..e + 12].fill(0xff);
        pe[e + 16..e + 20].fill(0xff);
        fs::write(&p, pe).unwrap();
        File::options().write(true).open(&p).unwrap().set_len(5 << 30).unwrap();
        assert!(info(&p).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
