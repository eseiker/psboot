//! PsbootChain version 2: a read-only FAT32 disk of files, whose first file starts (Windows' boot manager, with
//! its BCD, boot.sdi and boot.wim beside it). An MBR and one partition, made up as they are read; a file's bytes
//! come from PsbootChain (runs of zeros expanded) or from its extents on a partition.
use crate::chain::{self, Extents, Fail, num, word};
use crate::pages;
use crate::wim::Wim;
use core::ffi::c_void;
use core::ptr::null;
use uefi_raw::Status;
use uefi_raw::protocol::block::{BlockIoMedia, BlockIoProtocol, Lba};
use uefi_raw::protocol::device_path::DeviceSubType;
use uefi_raw::table::boot::BootServices;

const S: u64 = 512;
/// The partition's first sector.
const PART: u64 = 2048;
const RESERVED: u64 = 32;
const SPC: u64 = 64;
const CLUSTER: u64 = S * SPC;
/// FAT32 has 65525 clusters at least; the rest is free.
const MIN: u64 = 65536;
const MAX: usize = 24;
const EOC: u32 = 0x0fff_ffff;

#[derive(Clone, Copy)]
enum Src {
    Dir,
    Mem(*const u8),
    On(Extents),
    Wim(Wim),
}

#[derive(Clone, Copy)]
struct Node {
    parent: usize,
    name: &'static [u8],
    size: u64,
    first: u64,
    clusters: u64,
    src: Src,
}

const ROOT: Node = Node { parent: 0, name: b"", size: 0, first: 2, clusters: 1, src: Src::Dir };

#[repr(C)]
struct Fat {
    io: BlockIoProtocol,
    media: BlockIoMedia,
    bs: *const BootServices,
    nodes: [Node; MAX],
    n: usize,
    /// Sectors of one FAT, the data's first sector and the partition's sectors.
    fat: u64,
    data: u64,
    sectors: u64,
}

static mut FAT: Fat = Fat {
    io: chain::block_io(read),
    media: chain::media(S as u32, false),
    bs: null(),
    nodes: [ROOT; MAX],
    n: 1,
    fat: 0,
    data: 0,
    sectors: 0,
};

pub unsafe fn start(bs: &'static BootServices, image: uefi_raw::Handle, v: &'static [u8]) -> Result<Status, Fail> {
    let bad = ("bad PsbootChain", Status::SUCCESS);
    let f = unsafe { (&raw mut FAT).as_mut() }.ok_or(bad)?;
    f.bs = bs;
    let mut at = 16;
    for _ in 0..word(v, 12).ok_or(bad)? {
        let len = v.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize).ok_or(bad)?;
        let path = v.get(at + 2..at + 2 + len).ok_or(bad)?;
        at += 2 + len;
        let size = num(v, at).ok_or(bad)?;
        let src = match v.get(at + 8) {
            Some(0) => {
                let n = word(v, at + 9).ok_or(bad)? as usize;
                let runs = v.get(at + 13..at + 13 + n).ok_or(bad)?;
                at += 13 + n;
                Src::Mem(unsafe { expand(bs, runs, size) }?)
            }
            Some(1) => {
                let parent = unsafe { chain::partition_of(bs, v.get(at + 9..at + 33).ok_or(bad)?) }?;
                let n = word(v, at + 33).ok_or(bad)? as usize;
                let list = v.get(at + 37..at + 37 + 16 * n).ok_or(bad)?.as_ptr();
                at += 37 + 16 * n;
                Src::On(Extents { parent, list, n })
            }
            Some(2) => {
                let parent = unsafe { chain::partition_of(bs, v.get(at + 9..at + 33).ok_or(bad)?) }?;
                let n = word(v, at + 33).ok_or(bad)? as usize;
                let list = v.get(at + 37..at + 37 + 16 * n).ok_or(bad)?.as_ptr();
                at += 37 + 16 * n;
                let len = num(v, at).ok_or(bad)?;
                let k = word(v, at + 8).ok_or(bad)? as usize;
                let runs = v.get(at + 12..at + 12 + k).ok_or(bad)?;
                at += 12 + k;
                let program = unsafe { expand(bs, runs, len) }?;
                let program = unsafe { core::slice::from_raw_parts(program, len as usize) };
                Src::Wim(unsafe { Wim::new(bs, Extents { parent, list, n }, size, program) }?)
            }
            _ => return Err(bad),
        };
        let mut dir = 0;
        let mut names = path.split(|&c| c == b'/').peekable();
        while let Some(name) = names.next() {
            let last = names.peek().is_none();
            let found = (1..f.n).find(|&i| {
                let n = &f.nodes[i];
                n.parent == dir && n.name.eq_ignore_ascii_case(name) && matches!(n.src, Src::Dir) != last
            });
            dir = match found {
                Some(i) if !last => i,
                _ if f.n == MAX => return Err(("too many files", Status::SUCCESS)),
                _ => {
                    let size = if let Src::Wim(w) = src { w.size() } else { size };
                    let (size, src) = if last { (size, src) } else { (0, Src::Dir) };
                    // A directory entry's size has 32 bits.
                    u32::try_from(size).map_err(|_| ("a file of 4 GiB or more", Status::SUCCESS))?;
                    f.nodes[f.n] = Node { parent: dir, name, size, first: 0, clusters: 0, src };
                    f.n += 1;
                    f.n - 1
                }
            };
        }
    }
    let mut next = 2;
    for n in &mut f.nodes[..f.n] {
        n.clusters = if matches!(n.src, Src::Dir) { 1 } else { n.size.div_ceil(CLUSTER) };
        n.first = if n.clusters == 0 { 0 } else { next };
        next += n.clusters;
    }
    let clusters = (next - 2).max(MIN);
    f.fat = ((clusters + 2) * 4).div_ceil(S);
    f.data = RESERVED + 2 * f.fat;
    f.sectors = f.data + clusters * SPC;
    u32::try_from(PART + f.sectors).map_err(|_| ("too much for a FAT32 disk", Status::SUCCESS))?;
    f.media.last_block = PART + f.sectors - 1;
    f.io.media = &raw const f.media;
    unsafe { chain::install(bs, &raw const f.io) }?;
    let first = f.nodes[..f.n].iter().position(|n| !matches!(n.src, Src::Dir)).ok_or(bad)?;
    let file = unsafe { pages(bs, f.nodes[first].size as usize) }.map_err(|s| ("out of memory", s))?;
    let file = unsafe { core::slice::from_raw_parts_mut(file, f.nodes[first].size as usize) };
    ok(unsafe { f.node(first, 0, file) }).map_err(|s| ("cannot read the boot loader", s))?;
    let mut path = [0u8; 128];
    let len = f.path(first, &mut path);
    let path = core::str::from_utf8(&path[..len]).map_err(|_| bad)?;
    unsafe { chain::run(bs, image, chain::path(bs, DeviceSubType::MEDIA_HARD_DRIVE, path)?, Some(file)) }
}

fn ok(s: Status) -> Result<(), Status> {
    if s == Status::SUCCESS { Ok(()) } else { Err(s) }
}

/// Runs of (u16 bytes as they are, those bytes, u16 zero bytes) as `size` bytes.
unsafe fn expand(bs: &BootServices, mut runs: &[u8], size: u64) -> Result<*const u8, Fail> {
    let out = unsafe { pages(bs, size as usize) }.map_err(|s| ("out of memory", s))?;
    let out = unsafe { core::slice::from_raw_parts_mut(out, size as usize) };
    out.fill(0);
    let mut at = 0;
    while runs.len() >= 4 {
        let lit = u16::from_le_bytes([runs[0], runs[1]]) as usize;
        let (Some(b), Some(z)) = (runs.get(2..2 + lit), runs.get(2 + lit..4 + lit)) else { break };
        out.get_mut(at..at + lit).ok_or(("bad PsbootChain", Status::SUCCESS))?.copy_from_slice(b);
        at += lit + u16::from_le_bytes([z[0], z[1]]) as usize;
        runs = &runs[4 + lit..];
    }
    Ok(out.as_ptr())
}

impl Fat {
    /// `buf` from node `i`'s bytes at `at`; zeros past its end.
    unsafe fn node(&self, i: usize, at: u64, buf: &mut [u8]) -> Status {
        let n = &self.nodes[i];
        match n.src {
            Src::On(e) => unsafe { e.read(&*self.bs, at, buf) },
            Src::Wim(w) => unsafe { w.read(&*self.bs, at, buf) },
            Src::Mem(p) => {
                buf.fill(0);
                let len = (n.size.saturating_sub(at) as usize).min(buf.len());
                if len > 0 {
                    unsafe { core::ptr::copy_nonoverlapping(p.add(at as usize), buf.as_mut_ptr(), len) };
                }
                Status::SUCCESS
            }
            Src::Dir => {
                buf.fill(0);
                let mut e = 0;
                let mut put = |entry: [u8; 32]| {
                    let o = (e * 32) as i64 - at as i64;
                    if o >= 0 && (o as usize) < buf.len() {
                        buf[o as usize..o as usize + 32].copy_from_slice(&entry);
                    }
                    e += 1;
                };
                if i != 0 {
                    put(entry(*b".          ", true, n.first, 0));
                    let up = if n.parent == 0 { 0 } else { self.nodes[n.parent].first };
                    put(entry(*b"..         ", true, up, 0));
                }
                for c in (1..self.n).filter(|&c| self.nodes[c].parent == i) {
                    let c = &self.nodes[c];
                    let (short, long) = short(c.name);
                    if long {
                        let sum = short.iter().fold(0u8, |s, &b| s.rotate_right(1).wrapping_add(b));
                        let parts = c.name.len().div_ceil(13);
                        for k in (1..=parts).rev() {
                            put(lfn(c.name, k, k == parts, sum));
                        }
                    }
                    put(entry(short, matches!(c.src, Src::Dir), c.first, c.size as u32));
                }
                Status::SUCCESS
            }
        }
    }

    /// Node `i`'s path from the top.
    fn path(&self, i: usize, out: &mut [u8]) -> usize {
        let mut len = if self.nodes[i].parent == 0 { 0 } else { self.path(self.nodes[i].parent, out) };
        if len > 0 {
            out[len] = b'/';
            len += 1;
        }
        let name = self.nodes[i].name;
        let end = (len + name.len()).min(out.len());
        out[len..end].copy_from_slice(&name[..end - len]);
        end
    }

    /// Sector `s` of the partition, unless in a file: how many sectors it filled.
    fn sector(&self, s: u64, buf: &mut [u8]) -> u64 {
        buf[..S as usize].fill(0);
        let put = |buf: &mut [u8], at: usize, b: &[u8]| buf[at..at + b.len()].copy_from_slice(b);
        if s == 0 || s == 6 {
            put(buf, 0, &[0xeb, 0x58, 0x90]);
            put(buf, 3, b"MSWIN4.1");
            put(buf, 11, &(S as u16).to_le_bytes());
            buf[13] = SPC as u8;
            put(buf, 14, &(RESERVED as u16).to_le_bytes());
            buf[16] = 2;
            buf[21] = 0xf8;
            put(buf, 24, &[63, 0, 255, 0]);
            for (at, w) in [(28, PART), (32, self.sectors), (36, self.fat), (44, 2), (48, 6 << 16 | 1)] {
                put(buf, at, &(w as u32).to_le_bytes());
            }
            put(buf, 64, &[0x80, 0, 0x29, 0x50, 0x53, 0x42, 0x54]);
            put(buf, 71, b"PSBOOT     FAT32   ");
            put(buf, 510, &[0x55, 0xaa]);
        } else if s == 1 || s == 7 {
            put(buf, 0, b"RRaA");
            put(buf, 484, b"rrAa");
            put(buf, 488, &[0xff; 8]);
            put(buf, 508, &[0, 0, 0x55, 0xaa]);
        } else if (RESERVED..self.data).contains(&s) {
            let k = (s - RESERVED) % self.fat;
            for e in 0..S / 4 {
                let c = k * (S / 4) + e;
                let v = match c {
                    0 => 0x0fff_fff8,
                    1 => EOC,
                    _ => self.nodes[..self.n]
                        .iter()
                        .find(|n| (n.first..n.first + n.clusters).contains(&c))
                        .map_or(0, |n| if c + 1 == n.first + n.clusters { EOC } else { c as u32 + 1 }),
                };
                put(buf, 4 * e as usize, &v.to_le_bytes());
            }
        }
        1
    }
}

/// A directory entry.
fn entry(name: [u8; 11], dir: bool, first: u64, size: u32) -> [u8; 32] {
    let mut e = [0; 32];
    e[..11].copy_from_slice(&name);
    e[11] = if dir { 0x10 } else { 0x01 };
    e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
    // 2024-01-01.
    e[24..26].copy_from_slice(&0x5821u16.to_le_bytes());
    e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
    e
}

/// The 8.3 name, and whether a long name goes with it.
fn short(name: &[u8]) -> ([u8; 11], bool) {
    let ok = |c: &u8| c.is_ascii_alphanumeric() || b"_-~$".contains(c);
    let (base, ext) = match name.iter().rposition(|&c| c == b'.') {
        Some(d) => (&name[..d], &name[d + 1..]),
        None => (name, &b""[..]),
    };
    let fits = (1..=8).contains(&base.len()) && ext.len() <= 3 && base.iter().chain(ext).all(ok);
    let mut s = [b' '; 11];
    let base: &[u8] = if fits { base } else { &base[..base.len().min(6)] };
    let mut i = 0;
    for &c in base.iter().filter(|c| ok(c)) {
        s[i] = c.to_ascii_uppercase();
        i += 1;
    }
    if !fits {
        s[i..i + 2].copy_from_slice(b"~1");
    }
    for (j, &c) in ext.iter().filter(|c| ok(c)).take(3).enumerate() {
        s[8 + j] = c.to_ascii_uppercase();
    }
    (s, !fits)
}

/// Part `k` (from 1) of `name`'s long name entries.
fn lfn(name: &[u8], k: usize, last: bool, sum: u8) -> [u8; 32] {
    let mut e = [0; 32];
    e[0] = k as u8 | if last { 0x40 } else { 0 };
    e[11] = 0x0f;
    e[13] = sum;
    let at = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    for (j, &o) in at.iter().enumerate() {
        let i = (k - 1) * 13 + j;
        let c = match name.get(i) {
            Some(&c) => c as u16,
            None if i == name.len() => 0,
            None => 0xffff,
        };
        e[o..o + 2].copy_from_slice(&c.to_le_bytes());
    }
    e
}

unsafe extern "efiapi" fn read(
    this: *const BlockIoProtocol,
    id: u32,
    lba: Lba,
    len: usize,
    buf: *mut c_void,
) -> Status {
    let f = unsafe { &*(this as *const Fat) };
    if let Err(s) = chain::check(&f.media, id, lba, len, buf) {
        return s;
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(buf as *mut u8, len) };
    let mut done = 0;
    while done < buf.len() {
        let s = lba + (done as u64) / S;
        let out = &mut buf[done..];
        let n = if s < PART {
            out[..S as usize].fill(0);
            if s == 0 {
                out[440..444].copy_from_slice(b"PSBT");
                out[446..462]
                    .copy_from_slice(&[0x80, 0xfe, 0xff, 0xff, 0x0c, 0xfe, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0]);
                out[454..458].copy_from_slice(&(PART as u32).to_le_bytes());
                out[458..462].copy_from_slice(&(f.sectors as u32).to_le_bytes());
                out[510..512].copy_from_slice(&[0x55, 0xaa]);
            }
            1
        } else if s - PART < f.data {
            f.sector(s - PART, out)
        } else {
            let d = s - PART - f.data;
            let c = 2 + d / SPC;
            let i = f.nodes[..f.n].iter().position(|n| (n.first..n.first + n.clusters).contains(&c));
            match i {
                Some(i) => {
                    let n = &f.nodes[i];
                    let at = d - (n.first - 2) * SPC;
                    let run = (n.clusters * SPC - at).min((out.len() as u64) / S);
                    let st = unsafe { f.node(i, at * S, &mut out[..(run * S) as usize]) };
                    if st != Status::SUCCESS {
                        return st;
                    }
                    run
                }
                None => {
                    out[..S as usize].fill(0);
                    1
                }
            }
        };
        done += (n * S) as usize;
    }
    Status::SUCCESS
}
