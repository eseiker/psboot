//! PsbootChain, the EFI variable by which psboot's plugins have psboot-stub start an image after a restart: a CD
//! image in a file (version 1), or a FAT disk made of files (version 2).
#![no_std]
#[cfg(any(test, feature = "alloc"))]
extern crate alloc;

pub const NAME: &str = "PsbootChain";
pub const GUID: &str = "db576f29-6644-409e-b03d-2342b173d529";
const MAGIC: &[u8; 8] = b"PSBCHAIN";
const CD: u32 = 1;
const FILES: u32 = 2;
const BYTES: u8 = 0;
const ON: u8 = 1;
const WIM: u8 = 2;

/// A partition, as a hard drive device path node names it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub n: u32,
    /// GPT: the partition's GUID; MBR: the disk's signature in the first four bytes.
    pub sig: [u8; 16],
    pub gpt: bool,
}

/// Malformed.
#[derive(Debug, PartialEq)]
pub struct Bad;

/// (offset, length) pairs in bytes on a partition, in the file's order.
#[derive(Clone, Copy, Debug)]
pub struct Extents<'a>(&'a [u8]);

impl<'a> Extents<'a> {
    pub const NONE: Extents<'static> = Extents(&[]);

    pub fn iter(&self) -> impl Iterator<Item = (u64, u64)> + 'a {
        self.0.chunks_exact(16).map(|e| (le64(&e[..8]), le64(&e[8..])))
    }
}

/// Bytes with their runs of zeros left out.
#[derive(Clone, Copy, Debug)]
pub struct Runs<'a>(&'a [u8]);

impl Runs<'_> {
    /// Into `out`, zeros where no run reaches.
    pub fn expand(&self, out: &mut [u8]) -> Result<(), Bad> {
        out.fill(0);
        let (mut r, mut at) = (self.0, 0);
        while r.len() >= 4 {
            let lit = u16::from_le_bytes([r[0], r[1]]) as usize;
            let (Some(bytes), Some(z)) = (r.get(2..2 + lit), r.get(2 + lit..4 + lit)) else { break };
            out.get_mut(at..at + lit).ok_or(Bad)?.copy_from_slice(bytes);
            at += lit + u16::from_le_bytes([z[0], z[1]]) as usize;
            r = &r[4 + lit..];
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum Request<'a> {
    /// A CD image of `size` bytes, its file at `file` (offset, length) to start, else its El Torito image.
    Cd { part: Part, size: u64, file: (u64, u64), extents: Extents<'a> },
    /// The files of a FAT disk, the first to start.
    Files(Files<'a>),
}

#[derive(Debug)]
pub struct File<'a> {
    /// With `/` between names.
    pub path: &'a [u8],
    pub size: u64,
    pub source: Source<'a>,
}

#[derive(Debug)]
pub enum Source<'a> {
    Bytes(Runs<'a>),
    On(Part, Extents<'a>),
    /// A WIM whose boot image's winpeshl.exe psboot-stub swaps for a program of this size.
    Wim(Part, Extents<'a>, u64, Runs<'a>),
}

#[derive(Clone, Debug)]
pub struct Files<'a> {
    left: u32,
    rest: Cursor<'a>,
}

impl<'a> Iterator for Files<'a> {
    type Item = Result<File<'a>, Bad>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        let file = self.rest.file().ok_or(Bad);
        self.left = if file.is_ok() { self.left - 1 } else { 0 };
        Some(file)
    }
}

pub fn decode(v: &[u8]) -> Result<Request<'_>, Bad> {
    let mut c = Cursor(v);
    if c.take(8) != Some(MAGIC) {
        return Err(Bad);
    }
    match c.u32() {
        Some(CD) => {
            let part = c.part().ok_or(Bad)?;
            let _block = c.u32();
            let (size, at, len) = (c.u64().ok_or(Bad)?, c.u64().ok_or(Bad)?, c.u64().ok_or(Bad)?);
            let extents = c.extents().ok_or(Bad)?;
            if size == 0 {
                return Err(Bad);
            }
            Ok(Request::Cd { part, size, file: (at, len), extents })
        }
        Some(FILES) => Ok(Request::Files(Files { left: c.u32().ok_or(Bad)?, rest: c })),
        _ => Err(Bad),
    }
}

fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b.try_into().unwrap())
}

#[derive(Clone, Copy, Debug)]
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn part(&mut self) -> Option<Part> {
        let (n, sig, gpt) = (self.u32()?, self.array()?, self.u8()? == 1);
        self.take(3)?;
        Some(Part { n, sig, gpt })
    }

    fn extents(&mut self) -> Option<Extents<'a>> {
        let n = self.u32()? as usize;
        Some(Extents(self.take(n.checked_mul(16)?)?))
    }

    fn runs(&mut self) -> Option<Runs<'a>> {
        let n = self.u32()? as usize;
        Some(Runs(self.take(n)?))
    }

    fn file(&mut self) -> Option<File<'a>> {
        let len = self.u16()? as usize;
        let path = self.take(len)?;
        let size = self.u64()?;
        let source = match self.u8()? {
            BYTES => Source::Bytes(self.runs()?),
            ON => Source::On(self.part()?, self.extents()?),
            WIM => Source::Wim(self.part()?, self.extents()?, self.u64()?, self.runs()?),
            _ => return None,
        };
        Some(File { path, size, source })
    }
}

#[cfg(any(test, feature = "alloc"))]
pub use encode::{Content, cd, files, runs};

#[cfg(any(test, feature = "alloc"))]
pub mod load;

#[cfg(any(test, feature = "alloc"))]
mod encode {
    use super::*;
    use alloc::vec::Vec;

    const CD_BLOCK: u32 = 2048;

    /// A file's bytes, for [`files`].
    pub enum Content<'a> {
        Bytes(&'a [u8]),
        On(Part, &'a [(u64, u64)]),
        Wim(Part, &'a [(u64, u64)], &'a [u8]),
    }

    fn head(b: &mut Vec<u8>, version: u32) {
        b.extend(MAGIC);
        b.extend(version.to_le_bytes());
    }

    fn part(b: &mut Vec<u8>, p: &Part) {
        b.extend(p.n.to_le_bytes());
        b.extend(p.sig);
        b.extend([p.gpt as u8, 0, 0, 0]);
    }

    fn extents(b: &mut Vec<u8>, e: &[(u64, u64)]) {
        b.extend((e.len() as u32).to_le_bytes());
        for (at, len) in e {
            b.extend(at.to_le_bytes());
            b.extend(len.to_le_bytes());
        }
    }

    fn bytes(b: &mut Vec<u8>, d: &[u8]) {
        let r = runs(d);
        b.extend((r.len() as u32).to_le_bytes());
        b.extend(r);
    }

    /// A CD image of `size` bytes in a file whose bytes are `extents` on `part`; `file` is the program in it to
    /// start, (0, 0) for its El Torito image.
    pub fn cd(p: &Part, size: u64, file: (u64, u64), e: &[(u64, u64)]) -> Vec<u8> {
        let mut b = Vec::new();
        head(&mut b, CD);
        part(&mut b, p);
        b.extend(CD_BLOCK.to_le_bytes());
        for v in [size, file.0, file.1] {
            b.extend(v.to_le_bytes());
        }
        extents(&mut b, e);
        b
    }

    /// A FAT disk of `files` (paths with `/`, of 8.3 names or longer ones of letters); the first starts.
    pub fn files(files: &[(&str, Content)]) -> Vec<u8> {
        let mut b = Vec::new();
        head(&mut b, FILES);
        b.extend((files.len() as u32).to_le_bytes());
        for (path, content) in files {
            b.extend((path.len() as u16).to_le_bytes());
            b.extend(path.bytes());
            match content {
                Content::Bytes(d) => {
                    b.extend((d.len() as u64).to_le_bytes());
                    b.push(BYTES);
                    bytes(&mut b, d);
                }
                Content::On(p, e) | Content::Wim(p, e, _) => {
                    b.extend(e.iter().map(|e| e.1).sum::<u64>().to_le_bytes());
                    b.push(if let Content::Wim(..) = content { WIM } else { ON });
                    part(&mut b, p);
                    extents(&mut b, e);
                    if let Content::Wim(.., program) = content {
                        b.extend((program.len() as u64).to_le_bytes());
                        bytes(&mut b, program);
                    }
                }
            }
        }
        b
    }

    /// `d` as runs: u16 bytes as they are, those bytes, u16 zero bytes; the zeros of hives and such need no room.
    pub fn runs(d: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < d.len() {
            let lit = d[at..].windows(8).position(|w| w == [0; 8]).unwrap_or(d.len() - at).min(0xffff);
            let z = d[at + lit..].iter().take_while(|&&c| c == 0).count().min(0xffff);
            out.extend((lit as u16).to_le_bytes());
            out.extend(&d[at..at + lit]);
            out.extend((z as u16).to_le_bytes());
            at += lit + z;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// psboot-efiboot's encoders as they were before this crate, to hold the format to.
    mod before {
        use alloc::vec::Vec;

        pub fn id(n: u32, sig: [u8; 16], gpt: bool) -> Vec<u8> {
            let mut b = n.to_le_bytes().to_vec();
            b.extend(sig);
            b.extend([gpt as u8, 0, 0, 0]);
            b
        }

        pub fn chain(id: &[u8], size: u64, file: (u64, u64), extents: &[(u64, u64)]) -> Vec<u8> {
            let mut b = b"PSBCHAIN".to_vec();
            b.extend(1u32.to_le_bytes());
            b.extend(id);
            b.extend(2048u32.to_le_bytes());
            for v in [size, file.0, file.1] {
                b.extend(v.to_le_bytes());
            }
            b.extend((extents.len() as u32).to_le_bytes());
            for (at, len) in extents {
                b.extend(at.to_le_bytes());
                b.extend(len.to_le_bytes());
            }
            b
        }

        pub enum Source<'a> {
            Bytes(&'a [u8]),
            On(&'a [u8], &'a [(u64, u64)]),
            Wim(&'a [u8], &'a [(u64, u64)], &'a [u8]),
        }

        pub fn files(files: &[(&str, Source)]) -> Vec<u8> {
            let mut b = b"PSBCHAIN".to_vec();
            b.extend(2u32.to_le_bytes());
            b.extend((files.len() as u32).to_le_bytes());
            for (path, from) in files {
                b.extend((path.len() as u16).to_le_bytes());
                b.extend(path.bytes());
                match from {
                    Source::Bytes(d) => {
                        let z = zeros(d);
                        b.extend((d.len() as u64).to_le_bytes());
                        b.push(0);
                        b.extend((z.len() as u32).to_le_bytes());
                        b.extend(z);
                    }
                    Source::On(id, extents) | Source::Wim(id, extents, _) => {
                        b.extend(extents.iter().map(|e| e.1).sum::<u64>().to_le_bytes());
                        b.push(if let Source::Wim(..) = from { 2 } else { 1 });
                        b.extend(*id);
                        b.extend((extents.len() as u32).to_le_bytes());
                        for (at, len) in *extents {
                            b.extend(at.to_le_bytes());
                            b.extend(len.to_le_bytes());
                        }
                        if let Source::Wim(.., program) = from {
                            let z = zeros(program);
                            b.extend((program.len() as u64).to_le_bytes());
                            b.extend((z.len() as u32).to_le_bytes());
                            b.extend(z);
                        }
                    }
                }
            }
            b
        }

        fn zeros(d: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut at = 0;
            while at < d.len() {
                let lit = d[at..].windows(8).position(|w| w == [0; 8]).unwrap_or(d.len() - at).min(0xffff);
                let z = d[at + lit..].iter().take_while(|&&c| c == 0).count().min(0xffff);
                out.extend((lit as u16).to_le_bytes());
                out.extend(&d[at..at + lit]);
                out.extend((z as u16).to_le_bytes());
                at += lit + z;
            }
            out
        }
    }

    const GPT: Part =
        Part { n: 1, sig: [0x7a, 0x2c, 0x7e, 0x0b, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16], gpt: true };
    const MBR: Part = Part { n: 2, sig: [0xcd, 0xab, 0x34, 0x12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], gpt: false };

    fn hive() -> Vec<u8> {
        [b"regf".to_vec(), vec![0; 4092], b"hbin".to_vec(), vec![0; 100], vec![7; 70000], vec![0; 140000]].concat()
    }

    fn expanded(r: Runs, size: u64) -> Vec<u8> {
        let mut out = vec![0xaa; size as usize];
        r.expand(&mut out).unwrap();
        out
    }

    #[test]
    fn cd_as_before() {
        let e = [(1 << 20, 4096), (3 << 20, 96)];
        for p in [GPT, MBR] {
            let b = cd(&p, 4192, (2048, 100), &e);
            assert_eq!(b, before::chain(&before::id(p.n, p.sig, p.gpt), 4192, (2048, 100), &e));
            let Ok(Request::Cd { part, size, file, extents }) = decode(&b) else { panic!() };
            assert_eq!((part, size, file), (p, 4192, (2048, 100)));
            assert_eq!(extents.iter().collect::<Vec<_>>(), e);
        }
        assert!(decode(&cd(&GPT, 0, (0, 0), &[])).is_err());
    }

    #[test]
    fn files_as_before() {
        let (h, program) = (hive(), [b"MZ".to_vec(), vec![0; 300], vec![1; 9]].concat());
        let (e, w) = ([(1 << 20, 4000), (3 << 20, 96)], [(5 << 20, 1 << 20)]);
        let b = files(&[
            ("EFI/BOOT/BOOTX64.EFI", Content::On(GPT, &e)),
            ("BCD", Content::Bytes(&h)),
            ("empty", Content::Bytes(&[])),
            ("sources/boot.wim", Content::Wim(MBR, &w, &program)),
        ]);
        let (g, m) = (before::id(GPT.n, GPT.sig, GPT.gpt), before::id(MBR.n, MBR.sig, MBR.gpt));
        let old = before::files(&[
            ("EFI/BOOT/BOOTX64.EFI", before::Source::On(&g, &e)),
            ("BCD", before::Source::Bytes(&h)),
            ("empty", before::Source::Bytes(&[])),
            ("sources/boot.wim", before::Source::Wim(&m, &w, &program)),
        ]);
        assert_eq!(b, old);

        let Ok(Request::Files(f)) = decode(&b) else { panic!() };
        let f: Vec<File> = f.map(Result::unwrap).collect();
        assert_eq!(
            f.iter().map(|f| f.path).collect::<Vec<_>>(),
            [&b"EFI/BOOT/BOOTX64.EFI"[..], b"BCD", b"empty", b"sources/boot.wim"]
        );
        let Source::On(p, x) = &f[0].source else { panic!() };
        assert_eq!((f[0].size, *p, x.iter().collect::<Vec<_>>()), (4096, GPT, e.to_vec()));
        let Source::Bytes(r) = f[1].source else { panic!() };
        assert_eq!(expanded(r, f[1].size), h);
        let Source::Bytes(r) = f[2].source else { panic!() };
        assert_eq!((f[2].size, expanded(r, 0)), (0, vec![]));
        let Source::Wim(p, x, n, r) = &f[3].source else { panic!() };
        assert_eq!((f[3].size, *p, x.iter().collect::<Vec<_>>()), (1 << 20, MBR, w.to_vec()));
        assert_eq!(expanded(*r, *n), program);
    }

    /// Cut short anywhere, or with a field out of range: an error, never a panic.
    #[test]
    fn malformed() {
        let h = hive();
        let b = files(&[("BCD", Content::Bytes(&h)), ("a/b", Content::Wim(GPT, &[(0, 10)], b"MZ\0\0\0\0\0\0\0\0x"))]);
        for n in 0..b.len() {
            match decode(&b[..n]) {
                Ok(Request::Files(f)) => assert!(f.last().is_none_or(|f| f.is_err())),
                Ok(Request::Cd { .. }) => panic!(),
                Err(Bad) => {}
            }
        }
        let c = cd(&GPT, 10, (0, 0), &[(0, 10)]);
        assert!((0..c.len()).all(|n| decode(&c[..n]).is_err()));
        let mut v = b.clone();
        v[8] = 3;
        assert!(decode(&v).is_err());
        // A run past the file's end.
        let Ok(Request::Files(mut f)) = decode(&b) else { panic!() };
        let Ok(File { source: Source::Bytes(r), .. }) = f.next().unwrap() else { panic!() };
        assert_eq!(r.expand(&mut [0; 10]), Err(Bad));
    }
}
