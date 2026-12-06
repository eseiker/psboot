//! UCS-2 text with its NUL, made a piece at a time; what does not fit is cut.
#[derive(Clone, Copy)]
pub struct Ucs2<const N: usize> {
    c: [u16; N],
    n: usize,
    cut: bool,
}

pub type Text = Ucs2<128>;
/// A file's path.
pub type Path = Ucs2<256>;

impl<const N: usize> Ucs2<N> {
    pub const fn new() -> Self {
        Ucs2 { c: [0; N], n: 0, cut: false }
    }

    pub fn push(&mut self, c: u16) -> &mut Self {
        if self.n + 1 < N {
            self.c[self.n] = c;
            self.n += 1;
        } else {
            self.cut = true;
        }
        self
    }

    pub fn extend(&mut self, s: impl IntoIterator<Item = u16>) -> &mut Self {
        s.into_iter().for_each(|c| _ = self.push(c));
        self
    }

    pub fn ascii(&mut self, s: &[u8]) -> &mut Self {
        self.extend(s.iter().map(|&c| c as u16))
    }

    /// Up to its NUL.
    pub unsafe fn ucs2(&mut self, s: *const u16) -> &mut Self {
        let mut p = s;
        while !p.is_null() && unsafe { *p } != 0 && self.n + 1 < N {
            self.push(unsafe { *p });
            p = unsafe { p.add(1) };
        }
        self
    }

    /// `v` in decimal, at least `width` digits.
    pub fn num(&mut self, v: u64, width: usize) -> &mut Self {
        let mut d = [0u8; 20];
        let (mut v, mut i) = (v, 0);
        while v > 0 || i < width.max(1) {
            d[i] = b'0' + (v % 10) as u8;
            (v, i) = (v / 10, i + 1);
        }
        d[..i].iter().rev().for_each(|&c| _ = self.push(c as u16));
        self
    }

    /// The low `digits` hex digits of `v`.
    pub fn hex(&mut self, v: u64, digits: usize) -> &mut Self {
        (0..digits).rev().for_each(|i| _ = self.push(b"0123456789abcdef"[(v >> (4 * i)) as usize & 15] as u16));
        self
    }

    /// A version as UEFI packs one: major in the high half, minor in the low one.
    pub fn version(&mut self, v: u32) -> &mut Self {
        self.num((v >> 16) as u64, 1).push(b'.' as u16).num((v & 0xffff) as u64, 2)
    }

    /// Whether nothing was cut.
    pub fn whole(&self) -> bool {
        !self.cut
    }

    pub fn chars(&self) -> &[u16] {
        &self.c[..self.n]
    }

    /// With its NUL.
    pub fn get(&self) -> &[u16] {
        &self.c[..=self.n]
    }
}
