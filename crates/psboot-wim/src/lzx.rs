//! LZX as WIM uses it: 32 KiB chunks, each on its own, E8 translation always on.

use crate::Error;

/// 256 literals and 8 lengths for each of 30 offset slots.
const MAIN: usize = 256 + 8 * SLOTS;
const SLOTS: usize = 30;
const LENGTHS: usize = 249;
const ALIGNED: usize = 8;

/// Bits read most significant first from 16-bit little-endian words.
struct Bits<'a> {
    src: &'a [u8],
    /// The next word to load.
    at: usize,
    buf: u64,
    n: u32,
}

impl Bits<'_> {
    fn fill(&mut self) {
        while self.n <= 48 {
            let w = match self.src.get(self.at..self.at + 2) {
                Some(w) => u16::from_le_bytes([w[0], w[1]]),
                None => 0,
            };
            self.at += 2;
            self.buf |= (w as u64) << (48 - self.n);
            self.n += 16;
        }
    }

    fn read(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        self.fill();
        let v = (self.buf >> (64 - k)) as u32;
        self.buf <<= k;
        self.n -= k;
        v
    }

    fn bit(&mut self) -> u32 {
        self.read(1)
    }

    /// To the next word, or past a whole one when at a word's start: the byte to read raw from.
    fn align(&mut self) -> usize {
        let used = self.at * 8 - self.n as usize;
        let next = if used.is_multiple_of(16) { used + 16 } else { used.next_multiple_of(16) };
        self.buf = 0;
        self.n = 0;
        self.at = next / 8;
        self.at
    }
}

/// A canonical Huffman code, decoded a bit at a time.
struct Huff<const N: usize> {
    count: [u16; 17],
    symbol: [u16; N],
}

impl<const N: usize> Huff<N> {
    fn new(lens: &[u8]) -> Huff<N> {
        let mut h = Huff { count: [0; 17], symbol: [0; N] };
        for &l in lens {
            h.count[l as usize] += 1;
        }
        h.count[0] = 0;
        let mut offs = [0u16; 17];
        for l in 1..16 {
            offs[l + 1] = offs[l] + h.count[l];
        }
        for (s, &l) in lens.iter().enumerate() {
            if l != 0 {
                h.symbol[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        h
    }

    fn decode(&self, b: &mut Bits) -> Result<usize, Error> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..=16 {
            code |= b.bit() as i32;
            let count = self.count[len] as i32;
            if code - first < count {
                return Ok(self.symbol[(index + code - first) as usize] as usize);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(Error::Corrupt)
    }
}

/// Code lengths `lens` as deltas from what they were, through a pretree.
fn lengths(b: &mut Bits, lens: &mut [u8]) -> Result<(), Error> {
    let mut pre = [0u8; 20];
    for l in &mut pre {
        *l = b.read(4) as u8;
    }
    let pre = Huff::<20>::new(&pre);
    let mut i = 0;
    while i < lens.len() {
        let (n, v) = match pre.decode(b)? {
            17 => (4 + b.read(4) as usize, 0),
            18 => (20 + b.read(5) as usize, 0),
            19 => {
                let n = 4 + b.read(1) as usize;
                let s = pre.decode(b)?;
                if s > 17 {
                    return Err(Error::Corrupt);
                }
                (n, ((lens[i] as usize + 17 - s) % 17) as u8)
            }
            s => (1, ((lens[i] as usize + 17 - s) % 17) as u8),
        };
        lens.get_mut(i..i + n).ok_or(Error::Corrupt)?.fill(v);
        i += n;
    }
    Ok(())
}

/// The extra bits of each offset slot, and the offset it starts at.
const fn slots() -> ([u32; SLOTS], [u32; SLOTS]) {
    let (mut extra, mut base) = ([0; SLOTS], [0; SLOTS]);
    let mut s = 0;
    while s < SLOTS {
        extra[s] = if s < 4 { 0 } else { s as u32 / 2 - 1 };
        if s > 0 {
            base[s] = base[s - 1] + (1 << extra[s - 1]);
        }
        s += 1;
    }
    (extra, base)
}

const SLOT: ([u32; SLOTS], [u32; SLOTS]) = slots();

/// Decompresses a chunk `src` into all of `dst`.
pub fn decompress(src: &[u8], dst: &mut [u8]) -> Result<(), Error> {
    let mut b = Bits { src, at: 0, buf: 0, n: 0 };
    let (mut main, mut len) = ([0u8; MAIN], [0u8; LENGTHS]);
    let mut r = [1usize; 3];
    let mut pos = 0;
    while pos < dst.len() {
        let ty = b.read(3);
        let size = if b.bit() == 1 { 32768 } else { b.read(16) as usize };
        let end = (pos + size).min(dst.len());
        if size == 0 {
            return Err(Error::Corrupt);
        }
        match ty {
            1 | 2 => {
                let mut al = [0u8; ALIGNED];
                if ty == 2 {
                    for l in &mut al {
                        *l = b.read(3) as u8;
                    }
                }
                let al = Huff::<ALIGNED>::new(&al);
                lengths(&mut b, &mut main[..256])?;
                lengths(&mut b, &mut main[256..])?;
                lengths(&mut b, &mut len)?;
                let (m, l) = (Huff::<MAIN>::new(&main), Huff::<LENGTHS>::new(&len));
                while pos < end {
                    let s = m.decode(&mut b)?;
                    if s < 256 {
                        dst[pos] = s as u8;
                        pos += 1;
                        continue;
                    }
                    let (slot, mut n) = ((s - 256) >> 3, (s - 256) & 7);
                    if n == 7 {
                        n += l.decode(&mut b)?;
                    }
                    n += 2;
                    let off = match slot {
                        0 => r[0],
                        1 | 2 => {
                            r.swap(0, slot);
                            r[0]
                        }
                        _ => {
                            let extra = SLOT.0[slot];
                            let v = if ty == 2 && extra >= 3 {
                                (b.read(extra - 3) << 3) | al.decode(&mut b)? as u32
                            } else {
                                b.read(extra)
                            };
                            let off = (SLOT.1[slot] + v - 2) as usize;
                            r = [off, r[0], r[1]];
                            off
                        }
                    };
                    if off == 0 || off > pos || n > end - pos {
                        return Err(Error::Corrupt);
                    }
                    for i in pos..pos + n {
                        dst[i] = dst[i - off];
                    }
                    pos += n;
                }
            }
            3 => {
                let at = b.align();
                let raw = src.get(at..at + 12 + (end - pos)).ok_or(Error::Corrupt)?;
                for (i, v) in r.iter_mut().enumerate() {
                    *v = u32::from_le_bytes(raw[4 * i..4 * i + 4].try_into().map_err(|_| Error::Corrupt)?) as usize;
                }
                dst[pos..end].copy_from_slice(&raw[12..]);
                b.at = at + 12 + (end - pos) + (end - pos) % 2;
                pos = end;
            }
            _ => return Err(Error::Corrupt),
        }
    }
    e8(dst);
    Ok(())
}

/// Undoes the E8 (x86 call) translation.
fn e8(d: &mut [u8]) {
    const SIZE: i32 = 12_000_000;
    if d.len() <= 10 {
        return;
    }
    let mut i = 0;
    while i < d.len() - 10 {
        if d[i] == 0xe8 {
            let abs = i32::from_le_bytes(d[i + 1..i + 5].try_into().unwrap_or_default());
            if abs >= -(i as i32) && abs < SIZE {
                let rel = if abs >= 0 { abs - i as i32 } else { abs + SIZE };
                d[i + 1..i + 5].copy_from_slice(&rel.to_le_bytes());
            }
            i += 5;
        } else {
            i += 1;
        }
    }
}
