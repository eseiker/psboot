//! Unified kernel images: the kernel, initrd and text sections kexec_file_load needs apart, and building one.
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::chid::{self, Machine};

struct Section {
    name: String,
    at: u64,
    len: u64,
    /// Its size in memory, zeros after `len`.
    virt: u64,
}

/// The most entries of a section table, as Windows' loader allows: a UKI with profiles has a few dozen.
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
    if count > SECTIONS_MAX {
        return Err(bad("too many sections"));
    }
    let mut table = vec![0u8; count * 40];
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

/// The base sections (those before the first `.profile`) and profile `n`'s own, apart.
fn groups(s: &[Section], n: u32) -> [&[Section]; 2] {
    let marks: Vec<usize> = s.iter().enumerate().filter(|(_, x)| x.name == ".profile").map(|(i, _)| i).collect();
    let end = |i: usize| marks.get(i).copied().unwrap_or(s.len());
    let own = marks.get(n as usize).map_or(&s[..0], |&at| &s[at..end(n as usize + 1)]);
    [&s[..end(0)], own]
}

/// The `.dtbauto` systemd-stub picks for `machine` in these groups of sections: in each, the first whose
/// DeviceTree's first compatible is the one wanted, given the group's `.hwids`; a later group's pick wins.
fn dtbauto<'a>(f: &mut (impl Read + Seek), groups: &[&'a [Section]], machine: &Machine) -> Option<&'a Section> {
    let mut picked = None;
    for g in groups.iter().filter(|g| g.iter().any(|x| x.name == ".dtbauto")) {
        let hwids = g.iter().find(|x| x.name == ".hwids").and_then(|x| data(f, x, DTB_MAX).ok());
        let Some(want) = machine.wanted(hwids.as_deref()) else { continue };
        let mut fits = |x: &&Section| data(f, x, DTB_MAX).ok().and_then(|d| chid::compatible(&d)) == Some(want.clone());
        picked = g.iter().filter(|x| x.name == ".dtbauto").find(&mut fits).or(picked);
    }
    picked
}

/// How many profiles a UKI has, from 1.
fn profiles(s: &[Section]) -> u32 {
    (s.iter().filter(|x| x.name == ".profile").count() as u32).max(1)
}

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

/// Whether `path` is an EFI program that is not Linux: a PE image without a `.linux`.
pub fn program(path: &Path) -> bool {
    let s = crate::open_file(path, 0).and_then(|mut f| sections(&mut f));
    s.is_ok_and(|s| s.iter().all(|x| x.name != ".linux"))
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

/// The sections systemd-stub measures into PCR 11, in its order: its unified sections but .pcrsig; of the
/// .dtbauto, the one it picks.
const MEASURED: [&str; 14] = [
    ".linux", ".osrel", ".cmdline", ".initrd", ".ucode", ".splash", ".dtb", ".uname", ".sbat", ".pcrpkey", ".profile",
    ".dtbauto", ".hwids", ".efifw",
];

/// What systemd-stub measures of profile `n` on `machine`, to `each`: each section's name and its data as it
/// has it in memory.
pub fn measured(
    f: &mut (impl Read + Seek),
    n: u32,
    machine: &Machine,
    mut each: impl FnMut(&str, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let all = sections(f)?;
    let s = profile(&all, n)?;
    let auto = dtbauto(f, &groups(&all, n), machine);
    for name in MEASURED {
        let Some(x) = (if name == ".dtbauto" { auto } else { find(&s, name) }) else { continue };
        f.seek(SeekFrom::Start(x.at))?;
        each(name, &mut f.by_ref().take(x.len).chain(io::repeat(0).take(x.virt.saturating_sub(x.len))))?;
    }
    Ok(())
}

/// A section whole, as systemd-stub has it in memory: zeros after its data to its virtual size.
fn data(f: &mut (impl Read + Seek), x: &Section, max: u64) -> io::Result<Vec<u8>> {
    if x.virt > max {
        return Err(bad(&format!("a {} that large", x.name)));
    }
    let mut b = vec![0; x.len as usize];
    f.seek(SeekFrom::Start(x.at))?;
    f.read_exact(&mut b)?;
    b.resize(x.virt as usize, 0);
    Ok(b)
}

/// Profile `n`'s section `name`, if it has one.
pub fn section(f: &mut (impl Read + Seek), n: u32, name: &str, max: u64) -> io::Result<Option<Vec<u8>>> {
    let all = sections(f)?;
    find(&profile(&all, n)?, name).map(|x| data(f, x, max)).transpose()
}

/// Profile `n`'s DeviceTree as systemd-stub installs it, if it has one: its .dtbauto for `machine`, else its .dtb.
pub fn dtb(path: &Path, n: u32, machine: &Machine) -> io::Result<Option<Vec<u8>>> {
    let f = &mut crate::open_file(path, 0)?;
    let all = sections(f)?;
    match dtbauto(f, &groups(&all, n), machine) {
        Some(x) => data(f, x, DTB_MAX).map(Some),
        None => find(&profile(&all, n)?, ".dtb").map(|x| data(f, x, DTB_MAX)).transpose(),
    }
}

/// What a systemd-stub addon (`*.addon.efi`) brings: a PE with some of a UKI's sections and no kernel.
#[derive(Default, PartialEq, Debug)]
pub struct Addon {
    pub cmdline: Option<String>,
    pub dtb: Option<Vec<u8>>,
    pub ucode: Option<Vec<u8>>,
    pub initrd: Option<Vec<u8>>,
    /// The kernel release it is for, when it names one.
    pub uname: Option<String>,
}

/// The addon in `b`, its DeviceTree its .dtbauto for `machine` else its .dtb; an error for a UKI (it has a
/// .linux), which is none.
pub fn addon(b: &[u8], machine: &Machine) -> io::Result<Addon> {
    let f = &mut io::Cursor::new(b);
    let all = sections(f)?;
    let s: Vec<&Section> = all.iter().collect();
    if find(&s, ".linux").is_some() {
        return Err(bad("a UKI, not an addon"));
    }
    let max = b.len() as u64;
    let mut blob = |name| find(&s, name).map(|x| data(f, x, max)).transpose();
    let (dtb, ucode, initrd) = (blob(".dtb")?, blob(".ucode")?, blob(".initrd")?);
    let dtb = match dtbauto(f, &[&all[..]], machine) {
        Some(x) => Some(data(f, x, max)?),
        None => dtb,
    };
    let mut text = |name| find(&s, name).map(|x| text(f, x)).transpose();
    Ok(Addon { cmdline: text(".cmdline")?, uname: text(".uname")?, dtb, ucode, initrd })
}

/// The kernel and initrd as files in `dir`: its microcode (.ucode) first in the initrd, as systemd-stub puts
/// it. A UKI with neither gets an empty cpio archive: kexec_file_load wants one.
pub fn split(path: &Path, dir: &Path) -> io::Result<(PathBuf, PathBuf)> {
    split_at(&mut crate::open_file(path, 0)?, dir, 0)
}

/// [`split`] of profile `n` of a UKI that is read already.
pub fn split_at(f: &mut (impl Read + Seek), dir: &Path, n: u32) -> io::Result<(PathBuf, PathBuf)> {
    let all = sections(f)?;
    let s = profile(&all, n)?;
    fs::create_dir_all(dir)?;
    let (kernel, initrd) = (dir.join("linux"), dir.join("initrd"));
    let mut copy = |name: &str, to: &mut File| -> io::Result<bool> {
        let Some(x) = find(&s, name) else { return Ok(false) };
        f.seek(SeekFrom::Start(x.at))?;
        let n = io::copy(&mut f.by_ref().take(x.len), to)?;
        if n == x.len { Ok(true) } else { Err(bad("section past the end of the file")) }
    };
    if !copy(".linux", &mut File::create(&kernel)?)? {
        return Err(bad("no .linux"));
    }
    let out = &mut File::create(&initrd)?;
    let ucode = copy(".ucode", out)?;
    let at = out.stream_position()?;
    out.write_all(&[0; 3][..(at.next_multiple_of(4) - at) as usize])?;
    if !copy(".initrd", out)? && !ucode {
        out.write_all(crate::cpio::EMPTY)?;
    }
    Ok((kernel, initrd))
}

/// The section with a psboot.efi's version, text such as `0.1.0+nightly.20261208005747-g1ce357a`: `psbootctl update`
/// puts in only a newer one. Without it, the version is psboot-stub's.
pub const VERSION: &str = ".psbver";

/// The section that holds psbootctl, gzipped. A UKI [`build`] makes with it is a shell script too, which puts
/// psbootctl in /usr/local/bin (as root, else ~/.local/bin, or PSBOOTCTL_DIR) and runs it.
pub const CTL: &str = ".psbctl";

/// How such a UKI starts: a shell sees an assignment whose quote takes in the DOS header.
const SH: &[u8] = b"MZqFpD='\n";

/// What follows the DOS header of such a UKI: the quote closed, and a line that runs the script at `at`, `len`
/// bytes, which is after the section table. U-Boot copies only as much of the headers as there is with the PE
/// header at 0x40, so that cannot move far.
fn boot(at: usize, len: usize) -> String {
    format!("'\neval \"$(head -c{:<5} \"$0\"|tail -c{len:<4})\";exit 1\n", at + len)
}

/// The script that puts psbootctl (gzipped, at `at`, `len` bytes) in place and runs it.
fn script(at: usize, len: usize) -> String {
    format!(
        "d=${{PSBOOTCTL_DIR:-/usr/local/bin}};[ \"$(id -u)\" = 0 ]||d=${{PSBOOTCTL_DIR:-$HOME/.local/bin}};t=$d/.psbootctl.$$\n\
         mkdir -p \"$d\"&&tail -c+{:<10} \"$0\"|head -c{len:<10}|gzip -dc>\"$t\"&&chmod 755 \"$t\"&&\
         mv -f \"$t\" \"$d/psbootctl\"&&PSBOOT_EFI=$0 exec \"$d/psbootctl\" \"$@\"\n\
         rm -f \"$t\";echo \"psboot: psbootctl was not put in $d\" >&2;exit 1\n",
        at + 1
    )
}

/// `stub` with its PE header after room for [`boot`], room in its headers for `more` sections and then for
/// [`script`], and where that goes.
fn rehead(stub: &[u8], more: usize) -> io::Result<(Vec<u8>, usize)> {
    let field = |i: usize| stub.get(i..i + 4).map(|_| u32_at(stub, i) as usize).ok_or_else(|| bad("short stub"));
    let pe = field(0x3c)?;
    if stub.get(pe..pe + 24).is_none_or(|h| &h[..4] != b"PE\0\0") {
        return Err(bad("stub is not a PE32+ file"));
    }
    let (count, opt, optsz) = (u16_at(stub, pe + 6) as usize, pe + 24, u16_at(stub, pe + 20) as usize);
    let end = opt + optsz + count * 40;
    let (falign, headers) = (field(opt + 36)?, field(opt + 60)?);
    let to = (0x40 + boot(0, 0).len()).next_multiple_of(8);
    let sh = to + end - pe + more * 40;
    let size = (sh + script(0, 0).len()).next_multiple_of(falign.max(1)).max(headers);
    let first =
        (0..count).map(|i| field(end - (count - i) * 40 + 12)).try_fold(usize::MAX, |m, v| v.map(|v| m.min(v)))?;
    // U-Boot copies the DOS header, NT headers and section table from where they are with the PE header at 0x40;
    // the uboot-shim looks for the end of a PE file in its first page.
    if to + 24 > 0x40 + 264 || end > headers || size > first || size > 0x1000 || stub.len() < headers {
        return Err(bad("no room for psbootctl's script in the stub's headers"));
    }
    let shift = (size - headers) as u32;
    let mut out = vec![0; size];
    out[..SH.len()].copy_from_slice(SH);
    out[0x3c..0x40].copy_from_slice(&(to as u32).to_le_bytes());
    out[to..to + end - pe].copy_from_slice(&stub[pe..end]);
    let (opt, table) = (to + 24, to + end - pe - count * 40);
    out[opt + 60..opt + 64].copy_from_slice(&(size as u32).to_le_bytes());
    let moved = |at: usize, out: &mut Vec<u8>| {
        let v = u32_at(out, at);
        if v != 0 {
            out[at..at + 4].copy_from_slice(&(v + shift).to_le_bytes());
        }
    };
    for s in (0..count).map(|i| table + i * 40) {
        moved(s + 20, &mut out);
    }
    out.extend_from_slice(&stub[headers..]);
    // The debug directory's entries name their data by file offset too.
    let (rva, len) = match optsz >= 168 {
        true => (u32_at(&out, opt + 160) as usize, u32_at(&out, opt + 164) as usize),
        false => (0, 0),
    };
    let sect = (0..count).map(|i| table + i * 40).find(|&s| {
        let va = u32_at(&out, s + 12) as usize;
        rva >= va && rva + len <= va + u32_at(&out, s + 16) as usize
    });
    if let Some(s) = sect.filter(|_| len > 0) {
        let at = rva - u32_at(&out, s + 12) as usize + u32_at(&out, s + 20) as usize;
        for e in (at..(at + len).min(out.len().saturating_sub(27))).step_by(28) {
            moved(e + 24, &mut out);
        }
    }
    Ok((out, sh))
}

/// A UKI: `stub` (a PE32+ EFI application, unsigned) with `parts` as sections after its own, as ukify lays them out;
/// with [`CTL`] a shell script too.
pub fn build(stub: &[u8], parts: &[(&str, &[u8])]) -> io::Result<Vec<u8>> {
    let ctl = parts.iter().any(|(n, _)| *n == CTL);
    let (moved, sh) = if ctl { rehead(stub, parts.len())? } else { (vec![], 0) };
    let stub = if ctl { &moved[..] } else { stub };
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
    let mut ctl_at = None;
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
        if *name == CTL {
            ctl_at = Some((at, data.len()));
        }
        va += data.len();
    }
    out[pe + 6..pe + 8].copy_from_slice(&sections.to_le_bytes());
    let image = u32::try_from(va.next_multiple_of(salign)).map_err(|_| bad("too big"))?;
    out[opt + 56..opt + 60].copy_from_slice(&image.to_le_bytes());
    out[opt + 64..opt + 68].fill(0);
    if let Some((at, len)) = ctl_at {
        let s = script(at, len);
        out[sh..sh + s.len()].copy_from_slice(s.as_bytes());
        let b = boot(sh, s.len());
        out[0x40..0x40 + b.len()].copy_from_slice(b.as_bytes());
    }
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

    /// A PE32+ with one section and headers with room for three more.
    fn test_stub() -> Vec<u8> {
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
        stub
    }

    #[test]
    fn build_on_a_stub() {
        let stub = test_stub();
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
    fn a_section_table_past_the_most_is_refused() {
        let dir = std::env::temp_dir().join(format!("psboot-uki-sections-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let count = |n| sections(&mut File::open(fake(&dir, &vec![(".x", &b"x"[..]); n])).unwrap()).map(|s| s.len());
        assert_eq!(count(SECTIONS_MAX).unwrap(), SECTIONS_MAX);
        assert!(count(SECTIONS_MAX + 1).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_shell_script_with_psbootctl() {
        use flate2::{Compression, write::GzEncoder};
        let mut gz = GzEncoder::new(vec![], Compression::best());
        gz.write_all(b"#!/bin/sh\necho \"$PSBOOT_EFI:$*\"\n").unwrap();
        let gz = gz.finish().unwrap();
        let parts: [(&str, &[u8]); 3] = [(".initrd", b"CPIO"), (CTL, &gz), (".linux", b"KERNEL")];
        let uki = build(&test_stub(), &parts).unwrap();
        assert!(uki.starts_with(SH) && uki[0x40] == b'\'');
        assert!(!uki[SH.len()..0x40].iter().any(|&b| b == b'\'' || b == b'\n'));
        // U-Boot reads the section table from its copy of 0x40 + 264 + optional header + table bytes.
        assert!(u32_at(&uki, 0x3c) as usize + 24 <= 0x40 + 264);
        let dir = std::env::temp_dir().join(format!("psboot-uki-ctl-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let efi = dir.join("u.efi");
        fs::write(&efi, &uki).unwrap();
        let (k, r) = split(&efi, &dir.join("out")).unwrap();
        assert_eq!((fs::read(k).unwrap(), fs::read(r).unwrap()), (b"KERNEL".to_vec(), b"CPIO".to_vec()));
        assert_eq!(section(&mut File::open(&efi).unwrap(), 0, CTL, 1 << 20).unwrap(), Some(gz));
        let o = std::process::Command::new("sh")
            .arg(&efi)
            .args(["a", "b c"])
            .env("PSBOOTCTL_DIR", dir.join("bin"))
            .output();
        let o = o.unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout), format!("{}:a b c\n", efi.display()), "{o:?}");
        assert!(dir.join("bin/psbootctl").is_file());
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

    #[test]
    fn microcode_and_addons() {
        let dir = std::env::temp_dir().join(format!("psboot-uki-more-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Microcode goes first, the initrd at the next multiple of 4 after it.
        let p = fake(&dir, &[(".ucode", b"UCODE"), (".linux", b"KERNEL"), (".initrd", b"CPIO"), (".pcrsig", b"{}")]);
        let (k, r) = split(&p, &dir.join("out")).unwrap();
        assert_eq!((fs::read(k).unwrap(), fs::read(r).unwrap()), (b"KERNEL".to_vec(), b"UCODE\0\0\0CPIO".to_vec()));
        let f = &mut File::open(&p).unwrap();
        assert_eq!(section(f, 0, ".pcrsig", 2).unwrap(), Some(b"{}".to_vec()));
        assert!(section(f, 0, ".pcrpkey", 2).unwrap().is_none() && section(f, 0, ".pcrsig", 1).is_err());
        let p = fake(&dir, &[(".ucode", b"UCODE"), (".linux", b"KERNEL")]);
        assert_eq!(fs::read(split(&p, &dir.join("out")).unwrap().1).unwrap(), b"UCODE\0\0\0");
        // An addon has some of the sections, and no kernel.
        let none = &Machine::Ids(vec![]);
        assert!(addon(&fs::read(p).unwrap(), none).is_err() && addon(b"MZ", none).is_err());
        let auto = tree("vendor,a");
        let a = fake(&dir, &[(".cmdline", b" a=1\tb\n\0"), (".uname", b"6.1\0"), (".dtb", b"DT"), (".dtbauto", &auto)]);
        let mut want = Addon {
            cmdline: Some("a=1\tb".into()),
            uname: Some("6.1".into()),
            dtb: Some(b"DT".to_vec()),
            ..Default::default()
        };
        let a = fs::read(a).unwrap();
        assert_eq!(addon(&a, none).unwrap(), want);
        want.dtb = Some(auto);
        assert_eq!(addon(&a, &Machine::Tree(b"vendor,a".to_vec())).unwrap(), want);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A DeviceTree with a root and its compatible.
    fn tree(compatible: &str) -> Vec<u8> {
        let props = vec![("compatible".to_string(), [compatible.as_bytes(), b"\0vendor,soc\0"].concat())];
        crate::fdt::Fdt { reserved: vec![], boot_cpu: 0, root: crate::fdt::Node { props, ..Default::default() } }
            .write()
    }

    #[test]
    fn dtbauto_as_systemd_stub() {
        let dir = std::env::temp_dir().join(format!("psboot-uki-auto-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b, c) = (tree("vendor,a"), tree("test,device-2"), tree("vendor,c"));
        // systemd's test .hwids: on "Second Vendor"'s machine, Device 2.
        let hwids = crate::chid::tests::hwids(&[
            (chid::DEVICETREE, "Device 1", "test,device-1", &["75caebc1-5b41-5d33-a262-154720304180"]),
            (chid::DEVICETREE, "Device 2", "test,device-2", &["6ff16153-a32f-548a-9cd7-3574a5d0caa4"]),
        ]);
        let second = ["Second Vendor", "Laptop 2", "Device 2", "KD02", "Second ODM", "SODM2"];
        let ids = Machine::Ids(crate::chid::tests::fields(second, None).chids());
        let tree_of = |c: &str| Machine::Tree(c.as_bytes().to_vec());
        let parts: [(&str, &[u8]); 6] = [
            (".linux", b"K"),
            (".dtb", b"PLAIN"),
            (".dtbauto", &a),
            (".dtbauto", &b),
            (".dtbauto", &c),
            (".hwids", &hwids),
        ];
        let p = fake(&dir, &parts);
        // By the tree's compatible, else by hardware ID, else the .dtb.
        assert_eq!(dtb(&p, 0, &tree_of("vendor,c")).unwrap(), Some(c.clone()));
        assert_eq!(dtb(&p, 0, &ids).unwrap(), Some(b.clone()));
        assert_eq!(dtb(&p, 0, &tree_of("vendor,x")).unwrap(), Some(b"PLAIN".to_vec()));
        assert_eq!(dtb(&p, 0, &Machine::Ids(vec![])).unwrap(), Some(b"PLAIN".to_vec()));
        // Measured: the one picked, after .profile and before .hwids.
        let measure = |p: &Path, n, m: &Machine| {
            let mut v = vec![];
            measured(&mut File::open(p).unwrap(), n, m, |name, d| {
                let mut b = vec![];
                d.read_to_end(&mut b)?;
                v.push((name.to_string(), b));
                Ok(())
            })
            .unwrap();
            v
        };
        let names = |v: Vec<(String, Vec<u8>)>| v.into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(names(measure(&p, 0, &tree_of("vendor,x"))), [".linux", ".dtb", ".hwids"]);
        let v = measure(&p, 0, &ids);
        assert_eq!(v[2], (".dtbauto".to_string(), b.clone()));
        assert_eq!(names(v), [".linux", ".dtb", ".dtbauto", ".hwids"]);
        // A .hwids that is not one: no match, and no panic.
        for bad in [&hwids[..30], &hwids[..hwids.len() - 1], &[0xff; 64][..]] {
            let p = fake(&dir, &[(".linux", b"K"), (".dtbauto", &b), (".hwids", bad)]);
            assert_eq!(dtb(&p, 0, &ids).unwrap(), None);
        }
        // Profiles: the base sections' .hwids is for the base's .dtbauto, the profile's own for its own,
        // and a profile's own that fits wins.
        let parts: [(&str, &[u8]); 7] = [
            (".linux", b"K"),
            (".dtbauto", &a),
            (".hwids", &hwids),
            (".dtbauto", &b),
            (".profile", b"ID=one"),
            (".profile", b"ID=two"),
            (".dtbauto", &c),
        ];
        let p = fake(&dir, &parts);
        assert_eq!(dtb(&p, 0, &tree_of("vendor,c")).unwrap(), None);
        assert_eq!(dtb(&p, 1, &tree_of("vendor,c")).unwrap(), Some(c.clone()));
        assert_eq!(dtb(&p, 1, &tree_of("vendor,a")).unwrap(), Some(a));
        assert_eq!(dtb(&p, 1, &ids).unwrap(), Some(b));
        assert_eq!(names(measure(&p, 1, &tree_of("vendor,c"))), [".linux", ".profile", ".dtbauto", ".hwids"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
