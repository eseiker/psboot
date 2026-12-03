//! Loads a `no_std` shared object into psboot, as GRUB loads its modules: its PT_LOAD segments, its relocations,
//! the symbols it needs from what psboot exports. x86_64 and aarch64 ELF64 only.
use std::ffi::{CStr, c_char, c_void};
use std::io;

const PAGE: usize = 4096;

/// A loaded object; it stays for psboot's life.
pub struct Object {
    base: usize,
    symtab: usize,
    strtab: usize,
    count: usize,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

fn at<const N: usize>(b: &[u8], o: usize) -> io::Result<[u8; N]> {
    b.get(o..o + N).and_then(|s| s.try_into().ok()).ok_or_else(|| bad("truncated"))
}

fn u16_(b: &[u8], o: usize) -> io::Result<usize> {
    Ok(u16::from_le_bytes(at(b, o)?) as usize)
}

fn u32_(b: &[u8], o: usize) -> io::Result<usize> {
    Ok(u32::from_le_bytes(at(b, o)?) as usize)
}

fn u64_(b: &[u8], o: usize) -> io::Result<usize> {
    Ok(u64::from_le_bytes(at(b, o)?) as usize)
}

/// A word in the loaded image.
unsafe fn word(a: usize) -> usize {
    unsafe { *(a as *const usize) }
}

struct Seg {
    kind: usize,
    flags: usize,
    off: usize,
    va: usize,
    file: usize,
    mem: usize,
}

/// Loads `b`; `export` gives the address of a symbol it needs from psboot.
pub fn load(b: &[u8], export: &dyn Fn(&str) -> Option<usize>) -> io::Result<Object> {
    let machine = if cfg!(target_arch = "x86_64") { 62 } else { 183 };
    if b.get(..4) != Some(b"\x7fELF") || b[4] != 2 || u16_(b, 16)? != 3 || u16_(b, 18)? != machine {
        return Err(bad("not a shared object for this machine"));
    }
    let (phoff, phent, phnum) = (u64_(b, 32)?, u16_(b, 54)?, u16_(b, 56)?);
    let segs = (0..phnum)
        .map(|i| {
            let p = phoff + i * phent;
            Ok(Seg {
                kind: u32_(b, p)?,
                flags: u32_(b, p + 4)?,
                off: u64_(b, p + 8)?,
                va: u64_(b, p + 16)?,
                file: u64_(b, p + 32)?,
                mem: u64_(b, p + 40)?,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let loads = || segs.iter().filter(|s| s.kind == 1);
    let span = loads().map(|s| s.va + s.mem).max().ok_or_else(|| bad("nothing to load"))?.div_ceil(PAGE) * PAGE;
    let base = unsafe { libc::mmap(std::ptr::null_mut(), span, 3, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
    if base == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let base = base as usize;
    for s in loads() {
        let from = b.get(s.off..s.off + s.file).filter(|_| s.file <= s.mem).ok_or_else(|| bad("bad segment"))?;
        unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), (base + s.va) as *mut u8, from.len()) };
    }
    let dynamic = segs.iter().find(|s| s.kind == 2).ok_or_else(|| bad("no dynamic section"))?;
    let mut d = std::collections::HashMap::new();
    let mut p = base + dynamic.va;
    while unsafe { word(p) } != 0 {
        d.insert(unsafe { word(p) }, unsafe { word(p + 8) });
        p += 16;
    }
    let addr = |tag: usize| d.get(&tag).map(|&v| base + v);
    let o = Object {
        base,
        symtab: addr(6).ok_or_else(|| bad("no symbols"))?,
        strtab: addr(5).ok_or_else(|| bad("no strings"))?,
        count: 0,
    };
    let count = match (addr(0x6fff_fef5), addr(4)) {
        (Some(h), _) => unsafe { gnu_count(h) },
        (None, Some(h)) => unsafe { *((h + 4) as *const u32) as usize },
        _ => return Err(bad("no symbol hash")),
    };
    let o = Object { count, ..o };
    let relative = if cfg!(target_arch = "x86_64") { 8 } else { 1027 };
    // RELA, then JMPREL.
    for (a, n) in [(addr(7), d.get(&8)), (addr(23), d.get(&2))] {
        let (Some(a), Some(&n)) = (a, n) else { continue };
        for r in (a..a + n).step_by(24) {
            let (off, info, add) = unsafe { (word(r), word(r + 8), word(r + 16)) };
            let v = if info as u32 == relative {
                base.wrapping_add(add)
            } else {
                let sym = o.symtab + (info >> 32) * 24;
                let value = unsafe { word(sym + 8) };
                let target = if unsafe { *((sym + 6) as *const u16) } == 0 {
                    let name = o.name(info >> 32);
                    export(&name).ok_or_else(|| bad(&format!("needs {name}, which psboot does not export")))?
                } else {
                    base + value
                };
                target.wrapping_add(add)
            };
            unsafe { *((base + off) as *mut usize) = v };
        }
    }
    // RELR.
    if let (Some(a), Some(&n)) = (addr(36), d.get(&35)) {
        let mut next = 0;
        for e in (a..a + n).step_by(8) {
            let w = unsafe { word(e) };
            if w & 1 == 0 {
                unsafe { *((base + w) as *mut usize) += base };
                next = base + w + 8;
            } else {
                for k in (0..63).filter(|k| (w >> (k + 1)) & 1 == 1) {
                    unsafe { *((next + k * 8) as *mut usize) += base };
                }
                next += 63 * 8;
            }
        }
    }
    for s in loads() {
        let from = (base + s.va) / PAGE * PAGE;
        let to = (base + s.va + s.mem).div_ceil(PAGE) * PAGE;
        if s.flags & 1 != 0 {
            sync_icache(base + s.va, base + s.va + s.mem);
        }
        let prot = [(4, libc::PROT_READ), (2, libc::PROT_WRITE), (1, libc::PROT_EXEC)]
            .iter()
            .filter(|(f, _)| s.flags & f != 0)
            .fold(0, |p, (_, x)| p | x);
        unsafe { libc::mprotect(from as *mut c_void, to - from, prot) };
    }
    Ok(o)
}

/// The number of symbols, from DT_GNU_HASH: past the last one any bucket starts a chain at, to its chain's end.
unsafe fn gnu_count(h: usize) -> usize {
    let w = |i: usize| unsafe { *((h + i * 4) as *const u32) } as usize;
    let (buckets, first, blooms) = (w(0), w(1), w(2));
    let b = h + 16 + blooms * 8;
    let bucket = |i: usize| unsafe { *((b + i * 4) as *const u32) } as usize;
    let last = (0..buckets).map(bucket).max().unwrap_or(0);
    if last < first {
        return first;
    }
    let chain = b + buckets * 4;
    let mut i = last;
    while unsafe { *((chain + (i - first) * 4) as *const u32) } & 1 == 0 {
        i += 1;
    }
    i + 1
}

/// Cleans the data cache and invalidates the instruction cache over code just written.
#[cfg(target_arch = "aarch64")]
fn sync_icache(from: usize, to: usize) {
    use std::arch::asm;
    let ctr: usize;
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr) };
    let (dline, iline) = (4 << ((ctr >> 16) & 15), 4 << (ctr & 15));
    for a in (from & !(dline - 1)..to).step_by(dline) {
        unsafe { asm!("dc cvau, {}", in(reg) a) };
    }
    unsafe { asm!("dsb ish") };
    for a in (from & !(iline - 1)..to).step_by(iline) {
        unsafe { asm!("ic ivau, {}", in(reg) a) };
    }
    unsafe { asm!("dsb ish", "isb") };
}

#[cfg(not(target_arch = "aarch64"))]
fn sync_icache(_: usize, _: usize) {}

impl Object {
    fn name(&self, i: usize) -> String {
        let at = self.strtab + unsafe { *((self.symtab + i * 24) as *const u32) } as usize;
        unsafe { CStr::from_ptr(at as *const c_char) }.to_string_lossy().into_owned()
    }

    /// The address of a symbol it defines.
    pub fn symbol(&self, name: &str) -> Option<usize> {
        (1..self.count).find_map(|i| {
            let sym = self.symtab + i * 24;
            let defined = unsafe { *((sym + 6) as *const u16) } != 0;
            (defined && self.name(i) == name).then(|| self.base + unsafe { word(sym + 8) })
        })
    }
}
