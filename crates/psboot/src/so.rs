//! Loads a `no_std` shared object into psboot, as GRUB loads its modules: its PT_LOAD segments, its relocations,
//! the symbols it needs from what psboot exports. x86_64 and aarch64 ELF64 only.
use std::ffi::c_void;
use std::io;

/// More than a plugin is.
const MOST: usize = 1 << 30;

const ET_DYN: usize = 3;
const PT_LOAD: usize = 1;
const PT_DYNAMIC: usize = 2;
const PF_X: usize = 1;
const PF_W: usize = 2;
const PF_R: usize = 4;

const DT_NULL: usize = 0;
const DT_PLTRELSZ: usize = 2;
const DT_HASH: usize = 4;
const DT_STRTAB: usize = 5;
const DT_SYMTAB: usize = 6;
const DT_RELA: usize = 7;
const DT_RELASZ: usize = 8;
const DT_JMPREL: usize = 23;
const DT_RELRSZ: usize = 35;
const DT_RELR: usize = 36;
const DT_GNU_HASH: usize = 0x6fff_fef5;

#[cfg(target_arch = "x86_64")]
mod arch {
    pub const EM: usize = 62; // EM_X86_64
    pub const R_NONE: u32 = 0;
    pub const R_RELATIVE: u32 = 8;
    /// R_X86_64_64, _GLOB_DAT, _JUMP_SLOT: the symbol's address plus the addend.
    pub const R_SYMBOL: [u32; 3] = [1, 6, 7];
}

#[cfg(not(target_arch = "x86_64"))]
mod arch {
    pub const EM: usize = 183; // EM_AARCH64
    pub const R_NONE: u32 = 0;
    pub const R_RELATIVE: u32 = 1027;
    /// R_AARCH64_ABS64, _GLOB_DAT, _JUMP_SLOT: the symbol's address plus the addend.
    pub const R_SYMBOL: [u32; 3] = [257, 1025, 1026];
}

/// A loaded object; it stays for psboot's life. `symtab` and `strtab` are offsets in its `span` bytes at `base`.
pub struct Object {
    base: usize,
    span: usize,
    symtab: usize,
    strtab: usize,
    count: usize,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

fn at<const N: usize>(b: &[u8], o: usize) -> io::Result<[u8; N]> {
    b.get(o..o.saturating_add(N)).and_then(|s| s.try_into().ok()).ok_or_else(|| bad("truncated"))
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

struct Seg {
    kind: usize,
    flags: usize,
    off: usize,
    va: usize,
    file: usize,
    mem: usize,
    align: usize,
}

/// Loads `b`; `export` gives the address of a symbol it needs from psboot.
pub fn load(b: &[u8], export: &dyn Fn(&str) -> Option<usize>) -> io::Result<Object> {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    if b.get(..5) != Some(b"\x7fELF\x02") || u16_(b, 16)? != ET_DYN || u16_(b, 18)? != arch::EM {
        return Err(bad("not a shared object for this machine"));
    }
    let (phent, phnum) = (u16_(b, 54)?, u16_(b, 56)?);
    let ph = b.get(u64_(b, 32)?..).ok_or_else(|| bad("truncated"))?;
    let segs = (0..phnum)
        .map(|i| {
            let p = i * phent;
            let (kind, flags) = (u32_(ph, p)?, u32_(ph, p + 4)?);
            let (va, file, mem) = (u64_(ph, p + 16)?, u64_(ph, p + 32)?, u64_(ph, p + 40)?);
            // Within what is mapped, and not both written to and run.
            if va.checked_add(mem).is_none_or(|e| e > MOST)
                || file > mem
                || (kind == PT_LOAD && flags & (PF_W | PF_X) == (PF_W | PF_X))
            {
                return Err(bad("bad segment"));
            }
            Ok(Seg { kind, flags, off: u64_(ph, p + 8)?, va, file, mem, align: u64_(ph, p + 48)? })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let loads = || segs.iter().filter(|s| s.kind == PT_LOAD);
    // Two segments in one page would share what the last of them may do.
    if loads().any(|s| s.align < page) {
        return Err(bad("built for smaller pages than this kernel's"));
    }
    let mut pages: Vec<(usize, usize)> = loads().map(|s| (s.va / page, (s.va + s.mem).div_ceil(page))).collect();
    pages.sort_unstable();
    if pages.windows(2).any(|w| w[1].0 < w[0].1) {
        return Err(bad("overlapping segments"));
    }
    let span = loads().map(|s| s.va + s.mem).max().ok_or_else(|| bad("nothing to load"))?.next_multiple_of(page);
    let base = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            span,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if base == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let mut o = Object { base: base as usize, span, symtab: 0, strtab: 0, count: 0 };
    let linked = o.link(b, &segs, page, export);
    if linked.is_err() {
        unsafe { libc::munmap(base, span) };
    }
    linked.map(|()| o)
}

impl Object {
    /// Fills the mapping: the segments, the relocations, then what each segment may do.
    fn link(&mut self, b: &[u8], segs: &[Seg], page: usize, export: &dyn Fn(&str) -> Option<usize>) -> io::Result<()> {
        let (base, span) = (self.base, self.span);
        let o = self;
        let loads = || segs.iter().filter(|s| s.kind == PT_LOAD);
        for s in loads() {
            let from = b.get(s.off..s.off.saturating_add(s.file)).ok_or_else(|| bad("bad segment"))?;
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), (base + s.va) as *mut u8, from.len()) };
        }
        let dynamic = segs.iter().find(|s| s.kind == PT_DYNAMIC).ok_or_else(|| bad("no dynamic section"))?;
        let mut d = std::collections::HashMap::new();
        for p in (dynamic.va..dynamic.va.saturating_add(dynamic.mem)).step_by(16) {
            match o.word(p)? {
                DT_NULL => break,
                tag => d.insert(tag, o.word(p + 8)?),
            };
        }
        let get = |tag: usize| d.get(&tag).copied();
        (o.symtab, o.strtab) =
            (get(DT_SYMTAB).ok_or_else(|| bad("no symbols"))?, get(DT_STRTAB).ok_or_else(|| bad("no strings"))?);
        o.count = match (get(DT_GNU_HASH), get(DT_HASH)) {
            (Some(h), _) => o.gnu_count(h)?,
            (None, Some(h)) => o.half(h.saturating_add(4))?,
            _ => return Err(bad("no symbol hash")),
        };
        if o.count.checked_mul(24).and_then(|n| n.checked_add(o.symtab)).is_none_or(|e| e > span) {
            return Err(bad("symbols outside the object"));
        }
        for (a, n) in [(get(DT_RELA), get(DT_RELASZ)), (get(DT_JMPREL), get(DT_PLTRELSZ))] {
            let (Some(a), Some(n)) = (a, n) else { continue };
            for r in (0..n / 24).map(|i| a.saturating_add(i * 24)) {
                let (off, info, add) = (o.word(r)?, o.word(r + 8)?, o.word(r + 16)?);
                let v = match info as u32 {
                    arch::R_NONE => continue,
                    arch::R_RELATIVE => base.wrapping_add(add),
                    t if arch::R_SYMBOL.contains(&t) => {
                        let (name, defined, value) = o.sym(info >> 32)?;
                        let target = if defined {
                            base.wrapping_add(value)
                        } else {
                            let name = o.name(name)?;
                            export(&name).ok_or_else(|| bad(&format!("needs {name}, which psboot does not export")))?
                        };
                        target.wrapping_add(add)
                    }
                    t => return Err(bad(&format!("relocation type {t}, which psboot does not apply"))),
                };
                o.put(off, v)?;
            }
        }
        if let (Some(a), Some(n)) = (get(DT_RELR), get(DT_RELRSZ)) {
            let rebase = |p: usize| o.put(p, o.word(p)?.wrapping_add(base));
            let mut next = 0usize;
            for e in (0..n / 8).map(|i| a.saturating_add(i * 8)) {
                let w = o.word(e)?;
                if w & 1 == 0 {
                    rebase(w)?;
                    next = w.saturating_add(8);
                } else {
                    for k in (0..63).filter(|k| (w >> (k + 1)) & 1 == 1) {
                        rebase(next.saturating_add(k * 8))?;
                    }
                    next = next.saturating_add(63 * 8);
                }
            }
        }
        for s in loads() {
            let (from, to) = (base + s.va / page * page, base + (s.va + s.mem).next_multiple_of(page));
            if s.flags & PF_X != 0 {
                sync_icache(base + s.va, base + s.va + s.mem);
            }
            let prot = [(PF_R, libc::PROT_READ), (PF_W, libc::PROT_WRITE), (PF_X, libc::PROT_EXEC)]
                .iter()
                .filter(|(f, _)| s.flags & f != 0)
                .fold(0, |p, (_, x)| p | x);
            if unsafe { libc::mprotect(from as *mut c_void, to - from, prot) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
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
    /// `N` bytes at offset `o`, when they are in the object.
    fn at<const N: usize>(&self, o: usize) -> io::Result<[u8; N]> {
        if o.checked_add(N).is_none_or(|e| e > self.span) {
            return Err(bad("an address outside the object"));
        }
        Ok(unsafe { *((self.base + o) as *const [u8; N]) })
    }

    fn half(&self, o: usize) -> io::Result<usize> {
        Ok(u32::from_le_bytes(self.at(o)?) as usize)
    }

    fn word(&self, o: usize) -> io::Result<usize> {
        Ok(usize::from_le_bytes(self.at(o)?))
    }

    fn put(&self, o: usize, v: usize) -> io::Result<()> {
        self.at::<8>(o)?;
        unsafe { ((self.base + o) as *mut usize).write_unaligned(v) };
        Ok(())
    }

    /// The number of symbols, from DT_GNU_HASH: past the last one any bucket starts a chain at, to its chain's end.
    fn gnu_count(&self, h: usize) -> io::Result<usize> {
        let (buckets, first, blooms) =
            (self.half(h)?, self.half(h.saturating_add(4))?, self.half(h.saturating_add(8))?);
        let b = h.saturating_add(16 + blooms * 8);
        let mut last = 0;
        for i in 0..buckets {
            last = last.max(self.half(b + i * 4)?);
        }
        if last < first {
            return Ok(first);
        }
        let chain = b + buckets * 4;
        let mut i = last;
        while self.half(chain + (i - first) * 4)? & 1 == 0 {
            i += 1;
        }
        Ok(i + 1)
    }

    /// Symbol `i`: where its name is in the strings, whether the object defines it, its value.
    fn sym(&self, i: usize) -> io::Result<(usize, bool, usize)> {
        let s: [u8; 24] = self.at(i.saturating_mul(24).saturating_add(self.symtab))?;
        Ok((u32_(&s, 0)?, u16_(&s, 6)? != 0, u64_(&s, 8)?))
    }

    fn name(&self, at: usize) -> io::Result<String> {
        let mut s = vec![];
        for p in self.strtab.saturating_add(at).. {
            match self.at::<1>(p)?[0] {
                0 => break,
                c => s.push(c),
            }
        }
        Ok(String::from_utf8_lossy(&s).into_owned())
    }

    /// The address of a symbol it defines.
    pub fn symbol(&self, name: &str) -> Option<usize> {
        (1..self.count).find_map(|i| {
            let (at, defined, value) = self.sym(i).ok()?;
            (defined && value < self.span && self.name(at).ok()? == name).then(|| self.base + value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One segment with a dynamic section, a hash and the symbol `f` at 0x10.
    fn object(change: &[(usize, u64, usize)]) -> Vec<u8> {
        let mut b = vec![0u8; 352];
        let head =
            [(0, 0x0001_0102_464c_457f, 8), (16, 3, 2), (18, arch::EM as u64, 2), (32, 64, 8), (54, 56, 2), (56, 2, 2)];
        let load = [(64, 1, 4), (68, 6, 4), (96, 352, 8), (104, 352, 8), (112, 0x10000, 8)];
        let dynamic = [(120, 2, 4), (124, 6, 4), (128, 176, 8), (136, 176, 8), (152, 96, 8), (160, 96, 8)];
        let tags = [(176, 6, 8), (184, 256, 8), (192, 5, 8), (200, 304, 8), (208, 4, 8), (216, 312, 8)];
        let symbol = [(280, 1, 4), (286, 1, 2), (288, 0x10, 8), (305, b'f' as u64, 1), (316, 2, 4)];
        for &(at, v, n) in head.iter().chain(&load).chain(&dynamic).chain(&tags).chain(&symbol).chain(change) {
            b[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
        }
        b
    }

    #[test]
    fn offsets_outside_the_object() {
        let o = load(&object(&[]), &|_| None).unwrap();
        assert_eq!((o.symbol("f"), o.symbol("g")), (Some(o.base + 0x10), None));
        assert!(load(&object(&[])[..4], &|_| None).is_err());
        // The segment's size and address, a segment to write and run, pages too small, the tables' addresses.
        let bad = [(104, !0, 8), (80, !0, 8), (68, 7, 4), (112, 1024, 8), (136, 1 << 20, 8), (184, !0, 8)];
        for bad in bad.into_iter().chain([(216, 1 << 40, 8)]) {
            assert!(load(&object(&[bad]), &|_| None).is_err(), "{bad:?}");
        }
        assert_eq!(load(&object(&[(200, 1 << 20, 8)]), &|_| None).unwrap().symbol("f"), None);
        // A relocation that writes outside it, and one within.
        let rela = [(224, 7, 8), (232, 328, 8), (240, 8, 8), (248, 24, 8), (336, arch::R_RELATIVE as u64, 8)];
        assert!(load(&object(&[&rela[..], &[(328, 1 << 20, 8)]].concat()), &|_| None).is_err());
        let o = load(&object(&[&rela[..], &[(328, 320, 8), (344, 5, 8)]].concat()), &|_| None).unwrap();
        assert_eq!(o.word(320).unwrap(), o.base + 5);
        let err = |change: &[(usize, u64, usize)]| load(&object(change), &|_| None).err().unwrap().to_string();
        assert!(err(&[&rela[..4], &[(328, 320, 8), (336, 0x7fff, 8)]].concat()).starts_with("relocation type 32767"));
        // The dynamic section's header made a second PT_LOAD, in the first one's page.
        assert_eq!(err(&[(120, 1, 4), (168, 0x10000, 8)]), "overlapping segments");
    }
}
