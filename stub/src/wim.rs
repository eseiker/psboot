//! A WIM served with its boot image's `Windows\System32\winpeshl.exe` swapped for a program that PsbootChain
//! brings (psboot's installer helper), which gets the real one after it ([`psboot_wim`]).
use crate::chain::{Extents, Fail};
use crate::efi::pages;
use psboot_wim::{self as wim, Error, HEADER, Header};
use uefi_raw::Status;
use uefi_raw::table::boot::BootServices;

const MAGIC: &[u8; 8] = b"PSBOOTPE";

#[derive(Clone, Copy)]
pub struct Wim {
    pub file: Extents,
    header: *const u8,
    tail: *const u8,
    at: u64,
    len: u64,
}

struct On<'a>(&'a BootServices, Extents);

impl wim::Read for On<'_> {
    fn read(&mut self, at: u64, buf: &mut [u8]) -> bool {
        unsafe { self.1.read(self.0, at, buf) == Status::SUCCESS }
    }
}

fn why(e: Error) -> Fail {
    let s = match e {
        Error::Read => "cannot read boot.wim",
        Error::NotWim => "boot.wim is not a WIM",
        Error::Compression => "boot.wim is compressed in a way psboot does not read (LZX only)",
        Error::Corrupt => "boot.wim is damaged",
        Error::NoFile => "boot.wim has no Windows\\System32\\winpeshl.exe",
    };
    (s, Status::SUCCESS)
}

fn alloc(bs: &BootServices, len: usize) -> Result<&'static mut [u8], Fail> {
    let p = unsafe { pages(bs, len) }.map_err(|s| ("out of memory", s))?;
    Ok(unsafe { core::slice::from_raw_parts_mut(p, len) })
}

/// A resource's size, which the tail keeps in 32 bits.
fn len32(raw: u64) -> Result<u32, Fail> {
    u32::try_from(raw).map_err(|_| ("boot.wim has a part of 4 GiB or more", Status::SUCCESS))
}

impl Wim {
    /// The WIM `size` bytes in `file`, `program` in it.
    pub unsafe fn new(bs: &'static BootServices, file: Extents, size: u64, program: &[u8]) -> Result<Wim, Fail> {
        let r = &mut On(bs, file);
        let h = Header::read(r).map_err(why)?;
        let (boot, lookup) = (h.boot(), h.lookup());
        let (meta_len, lookup_len) = (len32(boot.raw)? as usize, len32(lookup.raw)? as usize);
        let (lookup_at, program_at) = wim::layout(meta_len, lookup_len);
        let chunk = alloc(bs, 32768)?;
        let first = alloc(bs, program_at)?;
        h.resource(r, &boot, &mut first[..meta_len], chunk).map_err(why)?;
        h.resource(r, &lookup, &mut first[lookup_at..lookup_at + lookup_len], chunk).map_err(why)?;
        let at = wim::find(&first[..meta_len], &["Windows", "System32", "winpeshl.exe"]).ok_or(why(Error::NoFile))?;
        let hash = wim::hash(&first[..meta_len], at).ok_or(why(Error::Corrupt))?;
        let orig = wim::entry(&first[lookup_at..lookup_at + lookup_len], &hash).ok_or(why(Error::Corrupt))?;
        let orig_len = len32(orig.raw)?;
        let orig_at = program_at + program.len();
        let len = orig_at + orig_len as usize + 12;
        let tail = alloc(bs, len)?;
        tail[..program_at].copy_from_slice(first);
        tail[program_at..orig_at].copy_from_slice(program);
        h.resource(r, &orig, &mut tail[orig_at..len - 12], chunk).map_err(why)?;
        tail[len - 12..len - 8].copy_from_slice(&orig_len.to_le_bytes());
        tail[len - 8..].copy_from_slice(MAGIC);
        let p = wim::patch(&h, size, tail, at).map_err(why)?;
        let header = alloc(bs, HEADER)?;
        header.copy_from_slice(&p.header);
        Ok(Wim { file, header: header.as_ptr(), tail: tail.as_ptr(), at: p.tail, len: len as u64 })
    }

    pub fn size(&self) -> u64 {
        self.at + self.len
    }

    /// `buf` from the WIM as served, at `at`.
    pub unsafe fn read(&self, bs: &BootServices, at: u64, buf: &mut [u8]) -> Status {
        let s = unsafe { self.file.read(bs, at, buf) };
        if s != Status::SUCCESS {
            return s;
        }
        for (from, len, p) in [(0, HEADER as u64, self.header), (self.at, self.len, self.tail)] {
            let (a, b) = (at.max(from), (at + buf.len() as u64).min(from + len));
            if a < b {
                let src = unsafe { core::slice::from_raw_parts(p.add((a - from) as usize), (b - a) as usize) };
                buf[(a - at) as usize..(b - at) as usize].copy_from_slice(src);
            }
        }
        Status::SUCCESS
    }
}
