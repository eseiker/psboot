//! SBAT, as shim checks what it starts: a PE file's `.sbat` lists its components and their generations, and
//! SbatLevelRT, which shim sets, revokes a component below a generation. The parsing follows shim's sbat.c and
//! csv.c, quirks included, so that psboot reads the same entries shim does.
use std::io;

const SECTION: &[u8; 8] = b".sbat\0\0\0";
/// A component of this generation could never be revoked: shim refuses it.
const GENERATION_MAX: u32 = u16::MAX as u32 - 1;

/// Whether SbatLevelRT, when shim set it, lets `pe` start.
pub fn verify(pe: &[u8]) -> io::Result<()> {
    check(pe, crate::trust().sbat_level.as_deref())
}

fn check(pe: &[u8], level: Option<&[u8]>) -> io::Result<()> {
    let no = |why: String| Err(io::Error::other(why));
    let level = match level.map(|l| entries(l, 3, 2)) {
        Some(Some(l)) => l,
        Some(None) => return no("SbatLevelRT cannot be read".into()),
        None => vec![],
    };
    if level.is_empty() {
        return Ok(());
    }
    // shim refuses a second stage without .sbat once SbatLevel is set, and so does psboot.
    let Some(sbat) = section(pe).map_err(|e| io::Error::other(format!("its .sbat: {e}")))? else {
        return no("it has no .sbat, which SbatLevelRT requires".into());
    };
    let Some(own) = entries(sbat, 6, 6) else { return no("its .sbat cannot be read".into()) };
    match revoked(&own, &level) {
        Some(name) => no(format!("SbatLevelRT revokes its {}", String::from_utf8_lossy(name))),
        None => Ok(()),
    }
}

/// A component and its generation.
struct Entry<'a> {
    name: &'a [u8],
    generation: &'a [u8],
}

/// shim's verify_sbat_helper: the first of `own` that the first entry of `level` by its name revokes.
fn revoked<'a>(own: &[Entry<'a>], level: &[Entry]) -> Option<&'a [u8]> {
    own.iter()
        .find(|e| {
            level.iter().find(|l| l.name == e.name).is_some_and(|l| {
                let g = generation(e.generation);
                g > GENERATION_MAX || g < generation(l.generation)
            })
        })
        .map(|e| e.name)
}

/// shim's parse_generation: 0 for anything but a decimal number of at most 16 bits.
fn generation(s: &[u8]) -> u32 {
    let mut v = 0u32;
    for &c in s {
        if !c.is_ascii_digit() || v > (u16::MAX as u32 - (c - b'0') as u32) / 10 {
            return 0;
        }
        v = v * 10 + (c - b'0') as u32;
    }
    v
}

/// The rows of `data`, of at most `n` columns: none when one has fewer than `required` or an empty one.
fn entries(data: &[u8], n: usize, required: usize) -> Option<Vec<Entry<'_>>> {
    let rows = rows(data, n);
    let bad = |r: &Vec<&[u8]>| r.len() < required || r.iter().any(|c| c.is_empty());
    if rows.iter().any(bad) {
        return None;
    }
    Some(rows.into_iter().map(|r| Entry { name: r[0], generation: r[1] }).collect())
}

/// shim's parse_csv_data on `data` with a NUL after it.
fn rows(data: &[u8], n: usize) -> Vec<Vec<&[u8]>> {
    let at = |i: usize| data.get(i).copied().unwrap_or(0);
    let end = data.len();
    let mut line = if data.starts_with(&[0xef, 0xbb, 0xbf]) { 3 } else { 0 };
    let mut out = vec![];
    while line <= end && at(line) != 0 {
        let mut max = end - line + 1;
        let mut found = true;
        while max > 0 && found {
            found = false;
            for c in *b"\r\n" {
                if max > 0 && at(line) == c {
                    (line, max, found) = (line + 1, max - 1, true);
                }
            }
        }
        let e = b"\r\n".iter().map(|&c| strnchrnul(at, line, max, c)).fold(end, usize::min);
        let eof = at(e) == 0;
        // A NUL right after the delimiters ends no row, and shim reads on past it.
        if line == end || e == line {
            line = e + 1;
            continue;
        }
        out.push(columns(&data[line..e], n));
        if eof {
            break;
        }
        line = e + 1;
    }
    out
}

fn strnchrnul(at: impl Fn(usize) -> u8, s: usize, max: usize, c: u8) -> usize {
    if max == 0 {
        return s;
    }
    let i = (0..max).find(|&i| at(s + i) == 0 || at(s + i) == c).unwrap_or(max - 1);
    s + i
}

/// shim's parse_csv_line: a row without a comma has no columns.
fn columns(row: &[u8], n: usize) -> Vec<&[u8]> {
    if !row.contains(&b',') {
        return vec![];
    }
    row.split(|&b| b == b',').take(n).collect()
}

/// The raw data of `pe`'s `.sbat`, as shim's verify_buffer_sbat finds it: none when its size on disk is 0 or less
/// than its virtual size.
fn section(pe: &[u8]) -> Result<Option<&[u8]>, &'static str> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(pe.get(i..i.checked_add(2)?)?.try_into().ok()?) as usize);
    let u32_at = |i: usize| Some(u32::from_le_bytes(pe.get(i..i.checked_add(4)?)?.try_into().ok()?) as usize);
    let headers = || {
        let at = u32_at(0x3c)?;
        Some((at.checked_add(24)?.checked_add(u16_at(at.checked_add(20)?)?)?, u16_at(at.checked_add(6)?)?))
    };
    let (table, count) = headers().ok_or("not a PE file")?;
    let mut found = None;
    for s in (0..count).map(|i| table + i * 40) {
        let field = |o: usize| u32_at(s + o).ok_or("a section header past the end");
        if pe.get(s..s + 8).ok_or("a section header past the end")? != SECTION {
            continue;
        }
        if found.is_some() {
            return Err("more than one");
        }
        if field(24)? != 0 || u16_at(s + 32).ok_or("a section header past the end")? != 0 {
            return Err("it has relocations");
        }
        let (virtual_size, size, at) = (field(8)?, field(16)?, field(20)?);
        found = Some(None);
        if size != 0 && size >= virtual_size {
            found = Some(Some(pe.get(at..at.checked_add(size).ok_or("past the end")?).ok_or("past the end")?));
        }
    }
    Ok(found.flatten())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(data: &[u8], n: usize) -> Vec<Vec<String>> {
        let text = |c: &&[u8]| String::from_utf8_lossy(c).into_owned();
        rows(data, n).iter().map(|r| r.iter().map(text).collect()).collect()
    }

    #[test]
    fn rows_as_shim_reads_them() {
        let level = b"sbat,1,2024010900\nshim,4\r\ngrub,3\n\ngrub.debian,4\n";
        assert_eq!(
            names(level, 3),
            [vec!["sbat", "1", "2024010900"], vec!["shim", "4"], vec!["grub", "3"], vec!["grub.debian", "4"]]
        );
        assert_eq!(names(b"\xef\xbb\xbfa,1,x,y\0b,2", 3), [vec!["a", "1", "x"]]);
        assert_eq!(names(b"a,1\r\n\0b,2\0\0", 3), [vec!["a", "1"], vec!["b", "2"]]);
        assert_eq!(names(b"a,1\n\0b,2", 3), [vec!["a", "1"]]);
        assert_eq!(names(b"alone\na,,1,\n", 6), [vec![], vec!["a", "", "1", ""]]);
        assert!(names(b"", 3).is_empty() && names(b"\n\r\n", 3).is_empty());
    }

    #[test]
    fn entries_need_their_columns() {
        let sbat = b"sbat,1,SBAT Version,sbat,1,https://github.com/rhboot/shim/blob/main/SBAT.md\n";
        assert_eq!(entries(sbat, 6, 6).unwrap().len(), 1);
        assert!(entries(b"systemd-stub,1,The systemd Developers,systemd,257\n", 6, 6).is_none());
        assert!(entries(b"a,1,v,p,,u\n", 6, 6).is_none());
        assert!(entries(b"sbat,1,2021030218\nshim\n", 3, 2).is_none());
        assert_eq!(entries(b"sbat,1,2021030218\nshim,2\n", 3, 2).unwrap().len(), 2);
    }

    #[test]
    fn generations() {
        assert_eq!((generation(b"0"), generation(b"42"), generation(b"65535")), (0, 42, 65535));
        assert_eq!((generation(b"65536"), generation(b"-1"), generation(b"2a"), generation(b"")), (0, 0, 0, 0));
    }

    #[test]
    fn revocation() {
        let level = entries(b"sbat,1,2024010900\ngrub,4\ngrub,1\nsystemd-boot,2\n", 3, 2).unwrap();
        let own = |s: &'static [u8]| entries(s, 6, 6).unwrap();
        let sbat = b"sbat,1,SBAT Version,sbat,1,url\n";
        let ok = [&sbat[..], b"systemd-stub,1,The systemd Developers,systemd,257,url\n"].concat();
        assert!(revoked(&own(ok.leak()), &level).is_none());
        let grub3 = [&sbat[..], b"grub,3,Free Software Foundation,grub,2.12,url\n"].concat();
        assert_eq!(revoked(&own(grub3.leak()), &level), Some(&b"grub"[..]));
        assert!(revoked(&own(b"grub,4,F,grub,2.12,url\n"), &level).is_none());
        assert_eq!(revoked(&own(b"other,65535,F,o,1,url\n"), &level), None);
        assert_eq!(revoked(&own(b"grub,65535,F,grub,1,url\n"), &level), Some(&b"grub"[..]));
        assert_eq!(revoked(&own(b"sbat,0,SBAT Version,sbat,1,url\n"), &level), Some(&b"sbat"[..]));
    }

    /// A PE file's headers with these sections: name, virtual size, size on disk, offset, relocations.
    fn pe(sections: &[(&[u8; 8], u32, u32, u32, u16)], tail: &[u8]) -> Vec<u8> {
        let mut b = vec![0; 0x40];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b.extend(b"PE\0\0");
        b.extend([0; 20]);
        b[0x46..0x48].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        b[0x54..0x56].copy_from_slice(&0u16.to_le_bytes());
        for &(name, virtual_size, size, at, relocations) in sections {
            b.extend(name);
            b.extend(virtual_size.to_le_bytes());
            b.extend([0; 4]);
            b.extend(size.to_le_bytes());
            b.extend(at.to_le_bytes());
            b.extend([0; 8]);
            b.extend(relocations.to_le_bytes());
            b.extend([0; 6]);
        }
        b.extend(tail);
        b
    }

    #[test]
    fn the_sbat_section() {
        let at = (0x58 + 2 * 40) as u32;
        let sbat = b"sbat,1,SBAT Version,sbat,1,url\n\0\0";
        let one = pe(&[(b".text\0\0\0", 0, 0, 0, 0), (SECTION, 31, 33, at, 0)], sbat);
        assert_eq!(section(&one), Ok(Some(&sbat[..])));
        assert_eq!(section(&pe(&[(SECTION, 34, 33, at, 0)], sbat)), Ok(None));
        assert_eq!(section(&pe(&[(SECTION, 0, 0, 0, 0)], b"")), Ok(None));
        assert_eq!(section(&pe(&[(b".text\0\0\0", 0, 0, 0, 0)], b"")), Ok(None));
        assert!(section(&pe(&[(SECTION, 31, 33, at, 1)], sbat)).is_err());
        assert!(section(&pe(&[(SECTION, 31, 33, at, 0), (SECTION, 0, 0, 0, 0)], sbat)).is_err());
        assert!(section(&pe(&[(SECTION, 31, 99, at, 0)], sbat)).is_err());
    }

    #[test]
    fn checked_as_shim() {
        let at = (0x58 + 40) as u32;
        let image = |sbat: &[u8]| pe(&[(SECTION, sbat.len() as u32, sbat.len() as u32, at, 0)], sbat);
        let grub3 = image(b"sbat,1,SBAT Version,sbat,1,url\ngrub,3,F,grub,2.12,url\n");
        let level: &[u8] = b"sbat,1,2024010900\ngrub,4\n";
        assert!(check(&grub3, None).is_ok());
        assert!(check(&grub3, Some(b"")).is_ok());
        assert!(check(&grub3, Some(level)).is_err());
        assert!(check(&grub3, Some(b"sbat,1,2021030218\n")).is_ok());
        assert!(check(&grub3, Some(b"sbat,1\nbroken\n")).is_err());
        let none = pe(&[], b"");
        assert!(check(&none, None).is_ok());
        assert!(check(&none, Some(b"sbat,1,2021030218\n")).is_err());
        assert!(check(&image(b"sbat,1,SBAT Version\n"), Some(level)).is_err());
    }
}
