//! WIM images, as far as psboot-stub needs them to start Windows' installer from an ISO: the boot image's
//! `Windows\System32\winpeshl.exe` swapped for another program, with what it replaces after it ([`Patch`]). The
//! metadata and lookup table are rewritten past the WIM's end; the rest of the file stays as it is.
#![no_std]
pub mod lzx;
mod sha1;
pub use sha1::{Sha1, sha1};

pub const HEADER: usize = 208;
const CHUNK: usize = 32768;
const COMPRESSED: u8 = 0x04;
const METADATA: u8 = 0x02;
const LZX: u32 = 0x0004_0000;
/// Lookup table entries: resource, part, references, hash.
const ENTRY: usize = 50;

#[derive(Debug, PartialEq)]
pub enum Error {
    Read,
    NotWim,
    /// Not LZX in 32 KiB chunks, or a packed or compressed table.
    Compression,
    Corrupt,
    NoFile,
}

/// Where a WIM's bytes are.
pub trait Read {
    fn read(&mut self, at: u64, buf: &mut [u8]) -> bool;
}

/// A resource header: its bytes in the file, flags, where, and how long unpacked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Res {
    pub size: u64,
    pub flags: u8,
    pub at: u64,
    pub raw: u64,
}

impl Res {
    fn parse(b: &[u8]) -> Res {
        let w = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap_or_default());
        Res { size: w(0) & 0x00ff_ffff_ffff_ffff, flags: b[7], at: w(8), raw: w(16) }
    }

    fn put(&self, b: &mut [u8]) {
        b[..8].copy_from_slice(&(self.size | (self.flags as u64) << 56).to_le_bytes());
        b[8..16].copy_from_slice(&self.at.to_le_bytes());
        b[16..24].copy_from_slice(&self.raw.to_le_bytes());
    }
}

pub struct Header(pub [u8; HEADER]);

impl Header {
    pub fn read(r: &mut dyn Read) -> Result<Header, Error> {
        let mut h = [0; HEADER];
        if !r.read(0, &mut h) {
            return Err(Error::Read);
        }
        if &h[..8] != b"MSWIM\0\0\0" {
            return Err(Error::NotWim);
        }
        Ok(Header(h))
    }

    fn word(&self, i: usize) -> u32 {
        u32::from_le_bytes(self.0[i..i + 4].try_into().unwrap_or_default())
    }

    pub fn lookup(&self) -> Res {
        Res::parse(&self.0[48..72])
    }

    /// The boot image's metadata.
    pub fn boot(&self) -> Res {
        Res::parse(&self.0[96..120])
    }

    /// Reads all of `res` into `dst` (its unpacked length), `chunk` a buffer for a compressed chunk.
    pub fn resource(&self, r: &mut dyn Read, res: &Res, dst: &mut [u8], chunk: &mut [u8]) -> Result<(), Error> {
        if dst.len() as u64 != res.raw {
            return Err(Error::Corrupt);
        }
        if res.flags & COMPRESSED == 0 {
            return r.read(res.at, dst).then_some(()).ok_or(Error::Read);
        }
        if res.flags & !(COMPRESSED | METADATA | 0x01) != 0
            || self.word(16) & LZX == 0
            || self.word(20) as usize != CHUNK
        {
            return Err(Error::Compression);
        }
        let chunks = res.raw.div_ceil(CHUNK as u64);
        let wide = if res.raw > u32::MAX as u64 { 8 } else { 4 };
        let table = (chunks - 1) * wide;
        let start = |r: &mut dyn Read, i: u64| -> Result<u64, Error> {
            if i == 0 {
                return Ok(table);
            }
            let mut b = [0u8; 8];
            if !r.read(res.at + (i - 1) * wide, &mut b[..wide as usize]) {
                return Err(Error::Read);
            }
            Ok(table + u64::from_le_bytes(b))
        };
        for (i, out) in dst.chunks_mut(CHUNK).enumerate() {
            let i = i as u64;
            let (from, to) = (start(r, i)?, if i + 1 == chunks { res.size } else { start(r, i + 1)? });
            let len = to.checked_sub(from).filter(|&l| l as usize <= chunk.len()).ok_or(Error::Corrupt)? as usize;
            if !r.read(res.at + from, &mut chunk[..len]) {
                return Err(Error::Read);
            }
            if len == out.len() {
                out.copy_from_slice(&chunk[..len]);
            } else {
                lzx::decompress(&chunk[..len], out)?;
            }
        }
        Ok(())
    }
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

fn u16_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize)
}

/// The root directory entry, after the security data.
fn root(meta: &[u8]) -> Option<usize> {
    let security = u32::from_le_bytes(meta.get(..4)?.try_into().ok()?) as usize;
    Some(if security == 0 { 8 } else { security.next_multiple_of(8) })
}

/// The directory entry at `path` in an image's metadata, by its offset; names compared ignoring ASCII case.
pub fn find(meta: &[u8], path: &[&str]) -> Option<usize> {
    let mut at = root(meta)?;
    for name in path {
        let mut child = u64_at(meta, at + 16)? as usize;
        at = loop {
            let len = u64_at(meta, child)? as usize;
            if len == 0 {
                return None;
            }
            let n = u16_at(meta, child + 100)?;
            let utf16 = meta.get(child + 102..child + 102 + n)?;
            if utf16.len() == 2 * name.len()
                && utf16.chunks(2).zip(name.bytes()).all(|(c, a)| c[1] == 0 && c[0].eq_ignore_ascii_case(&a))
            {
                break child;
            }
            child += len.next_multiple_of(8);
            for _ in 0..u16_at(meta, child - len.next_multiple_of(8) + 96)? {
                child += (u64_at(meta, child)? as usize).next_multiple_of(8);
            }
        };
    }
    Some(at)
}

/// The hash of a directory entry's data: its own, else its unnamed stream's.
pub fn hash(meta: &[u8], at: usize) -> Option<[u8; 20]> {
    let own: [u8; 20] = meta.get(at + 64..at + 84)?.try_into().ok()?;
    if own != [0; 20] {
        return Some(own);
    }
    let mut s = at + (u64_at(meta, at)? as usize).next_multiple_of(8);
    for _ in 0..u16_at(meta, at + 96)? {
        if u16_at(meta, s + 36)? == 0 {
            return meta.get(s + 16..s + 36)?.try_into().ok();
        }
        s += (u64_at(meta, s)? as usize).next_multiple_of(8);
    }
    None
}

/// Nesting deeper than any Windows image's, to stop a cycle of directories.
const DEPTH: u32 = 256;

/// In the directory entries from `at` to the list's end and all below them, their hashes and their streams' that
/// are `old` made `new`; `budget` bounds the entries visited.
fn rehash(
    meta: &mut [u8],
    mut at: usize,
    depth: u32,
    budget: &mut usize,
    old: &[u8; 20],
    new: &[u8; 20],
) -> Option<()> {
    if depth > DEPTH {
        return None;
    }
    let swap = |meta: &mut [u8], i: usize| {
        let h = meta.get_mut(i..i.checked_add(20)?)?;
        if h == old {
            h.copy_from_slice(new);
        }
        Some(())
    };
    loop {
        let len = u64_at(meta, at)? as usize;
        if len == 0 {
            return Some(());
        }
        *budget = budget.checked_sub(1)?;
        swap(meta, at + 64)?;
        let mut next = at.checked_add(len.checked_next_multiple_of(8)?)?;
        for _ in 0..u16_at(meta, at + 96)? {
            swap(meta, next.checked_add(16)?)?;
            let len = (u64_at(meta, next)? as usize).checked_next_multiple_of(8)?;
            next = next.checked_add(len)?;
        }
        let sub = u64_at(meta, at + 16)? as usize;
        if sub != 0 {
            rehash(meta, sub, depth + 1, budget, old, new)?;
        }
        at = next;
    }
}

/// The resource in the lookup table named by `hash`.
pub fn entry(lookup: &[u8], hash: &[u8; 20]) -> Option<Res> {
    lookup.chunks_exact(ENTRY).find(|e| &e[30..50] == hash).map(Res::parse)
}

/// The WIM as it is served: its own bytes up to `size` with [`Patch::header`] over its header, then `tail` at
/// [`Patch::tail`]: the boot image's metadata, the lookup table, and the new program's bytes, in that order.
pub struct Patch {
    pub header: [u8; HEADER],
    pub tail: u64,
}

/// Where each part of the tail starts in it.
pub fn layout(meta: usize, lookup: usize) -> (usize, usize) {
    let l = meta.next_multiple_of(8);
    (l, (l + lookup).next_multiple_of(8))
}

/// Makes the boot image's file at `at` in `tail`'s metadata (filled as [`layout`] says, its program last) the
/// program, which ends `tail`. The WIM was `size` bytes.
pub fn patch(h: &Header, size: u64, tail: &mut [u8], at: usize) -> Result<Patch, Error> {
    let (meta_len, lookup_len) = (h.boot().raw as usize, h.lookup().raw as usize);
    let (lookup_at, program_at) = layout(meta_len, lookup_len);
    let start = size.next_multiple_of(8);
    let old = hash(&tail[..meta_len], at).ok_or(Error::NoFile)?;
    let new = sha1(tail.get(program_at..).ok_or(Error::Corrupt)?);
    let len = (tail.len() - program_at) as u64;
    let program = Res { size: len, flags: 0, at: start + program_at as u64, raw: len };
    // Each entry of that data, also under other names.
    let meta = &mut tail[..meta_len];
    let mut budget = meta_len / 8;
    rehash(meta, root(meta).ok_or(Error::Corrupt)?, 0, &mut budget, &old, &new).ok_or(Error::Corrupt)?;
    let meta_res = Res { size: meta_len as u64, flags: METADATA, at: start, raw: meta_len as u64 };
    let meta_hash = sha1(&tail[..meta_len]);
    let boot = h.boot();
    let (mut found_file, mut found_meta) = (false, false);
    for e in tail[lookup_at..lookup_at + lookup_len].chunks_exact_mut(ENTRY) {
        let r = Res::parse(e);
        if e[30..50] == old {
            program.put(e);
            e[30..50].copy_from_slice(&new);
            found_file = true;
        } else if r.flags & METADATA != 0 && r.at == boot.at {
            meta_res.put(e);
            e[30..50].copy_from_slice(&meta_hash);
            found_meta = true;
        }
    }
    if !found_file || !found_meta {
        return Err(Error::Corrupt);
    }
    let mut header = h.0;
    Res { size: lookup_len as u64, flags: 0, at: start + lookup_at as u64, raw: lookup_len as u64 }
        .put(&mut header[48..72]);
    meta_res.put(&mut header[96..120]);
    // No integrity table: it would no longer match.
    header[124..148].fill(0);
    Ok(Patch { header, tail: start })
}

#[cfg(test)]
mod tests;
