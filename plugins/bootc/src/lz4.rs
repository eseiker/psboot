//! LZ4's block format, compressing: what squashfs's lz4 holds and the kernel's LZ4_decompress_safe reads.

const MIN_MATCH: usize = 4;
/// The last literals and where the last match may start, from the end: the format's rules.
const LAST_LITERALS: usize = 5;
const MF_LIMIT: usize = 12;
const HASH_LOG: u32 = 14;

fn length(out: &mut alloc::vec::Vec<u8>, mut n: usize) {
    while n >= 255 {
        out.push(255);
        n -= 255;
    }
    out.push(n as u8);
}

fn sequence(out: &mut alloc::vec::Vec<u8>, literals: &[u8], m: Option<(usize, usize)>) {
    let lit = literals.len();
    let ml = m.map_or(0, |(_, l)| l - MIN_MATCH);
    out.push(((lit.min(15) as u8) << 4) | ml.min(15) as u8);
    if lit >= 15 {
        length(out, lit - 15);
    }
    out.extend_from_slice(literals);
    if let Some((offset, _)) = m {
        out.extend_from_slice(&(offset as u16).to_le_bytes());
        if ml >= 15 {
            length(out, ml - 15);
        }
    }
}

/// `src` compressed onto `out` (cleared first), greedily; `table` is scratch of 1 << HASH_LOG entries.
pub fn compress(src: &[u8], out: &mut alloc::vec::Vec<u8>, table: &mut alloc::vec::Vec<u32>) {
    out.clear();
    table.clear();
    table.resize(1 << HASH_LOG, 0);
    let n = src.len();
    let word = |i: usize| u32::from_le_bytes([src[i], src[i + 1], src[i + 2], src[i + 3]]);
    let (mut anchor, mut i) = (0, 0);
    while n > MF_LIMIT && i < n - MF_LIMIT {
        let h = (word(i).wrapping_mul(2654435761) >> (32 - HASH_LOG)) as usize;
        // Positions are kept plus one: 0 is none.
        let c = table[h] as usize;
        table[h] = i as u32 + 1;
        if c > 0 && i - (c - 1) <= 0xffff && word(c - 1) == word(i) {
            let c = c - 1;
            let mut len = MIN_MATCH;
            while i + len < n - LAST_LITERALS && src[c + len] == src[i + len] {
                len += 1;
            }
            sequence(out, &src[anchor..i], Some((i - c, len)));
            i += len;
            anchor = i;
        } else {
            i += 1;
        }
    }
    sequence(out, &src[anchor..], None);
}

#[cfg(test)]
pub fn decompress(mut src: &[u8]) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec::Vec::new();
    let more = |s: &mut &[u8], mut n: usize| {
        loop {
            let b = s[0];
            *s = &s[1..];
            n += b as usize;
            if b != 255 {
                return n;
            }
        }
    };
    loop {
        let t = src[0];
        src = &src[1..];
        let mut lit = (t >> 4) as usize;
        if lit == 15 {
            lit = more(&mut src, lit);
        }
        out.extend_from_slice(&src[..lit]);
        src = &src[lit..];
        if src.is_empty() {
            return out;
        }
        let off = u16::from_le_bytes([src[0], src[1]]) as usize;
        src = &src[2..];
        let mut ml = (t & 15) as usize;
        if ml == 15 {
            ml = more(&mut src, ml);
        }
        for _ in 0..ml + MIN_MATCH {
            out.push(out[out.len() - off]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut text = alloc::vec::Vec::new();
        for i in 0..20000u32 {
            text.extend_from_slice(alloc::format!("line {} of {}\n", i % 97, i / 13).as_bytes());
        }
        let (mut out, mut t) = (alloc::vec![], alloc::vec![]);
        for src in [&text[..], b"", b"short", &[0u8; 70000][..], &text[..13]] {
            compress(src, &mut out, &mut t);
            assert_eq!(decompress(&out), src);
        }
        compress(&text, &mut out, &mut t);
        assert!(out.len() < text.len() / 2, "{} of {}", out.len(), text.len());
    }
}
