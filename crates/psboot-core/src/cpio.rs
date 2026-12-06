//! newc cpio, as the kernel unpacks it: written for initrds, read for plugins.
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

pub const DIR: u32 = 0o040000;
pub const FILE: u32 = 0o100000;
pub const LINK: u32 = 0o120000;
pub const CHR: u32 = 0o020000;

/// An archive with nothing in it.
pub const EMPTY: &[u8] = b"07070100000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000B00000000TRAILER!!!\0\0\0\0";

pub struct Entry<'a> {
    pub name: &'a str,
    /// Type and permissions, as st_mode.
    pub mode: u32,
    /// A file's bytes, a link's target.
    pub data: &'a [u8],
    /// A device node's major and minor.
    pub rdev: (u32, u32),
}

impl<'a> Entry<'a> {
    pub fn new(name: &'a str, mode: u32, data: &'a [u8]) -> Self {
        Entry { name, mode, data, rdev: (0, 0) }
    }
}

fn pad(b: &mut Vec<u8>) {
    b.resize(b.len().next_multiple_of(4), 0);
}

/// A size as newc has it: 32 bits.
fn size(n: usize, what: &str) -> io::Result<u32> {
    u32::try_from(n).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("cpio: {what} of 4 GiB or more")))
}

/// The entries, then the trailer; an error (InvalidInput) for an entry or a name of 4 GiB or more, which newc's
/// 32-bit sizes cannot hold.
pub fn write<'a>(entries: impl IntoIterator<Item = Entry<'a>>) -> io::Result<Vec<u8>> {
    let mut b = vec![];
    for (ino, e) in (1..).zip(entries.into_iter().chain([Entry::new("TRAILER!!!", 0, &[])])) {
        let name = e.name.trim_start_matches('/');
        let (len, namesize) = (size(e.data.len(), "an entry")?, size(name.len() + 1, "a name")?);
        let f = [ino, e.mode, 0, 0, 1, 0, len, 0, 0, e.rdev.0, e.rdev.1, namesize, 0];
        b.extend(b"070701");
        for x in f {
            let _ = write!(b, "{x:08x}");
        }
        b.extend(name.bytes());
        b.push(0);
        pad(&mut b);
        b.extend(e.data);
        pad(&mut b);
    }
    Ok(b)
}

/// `initrd` with `more` after it, as `out`: copied, not read into memory. `more` begins with the zeros that put
/// its archive at a multiple of 4.
pub fn append_to(initrd: &Path, more: &[u8], out: &Path) -> io::Result<()> {
    fs::copy(initrd, out)?;
    io::Write::write_all(&mut fs::File::options().append(true).open(out)?, more)
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("cpio: {why}"))
}

/// Every entry of one or more archives one after the other, zeros between
/// them allowed, as the kernel takes them.
pub fn read(b: &[u8]) -> io::Result<Vec<Entry<'_>>> {
    let mut out = vec![];
    let mut at = 0;
    while at < b.len() {
        if b[at] == 0 {
            at += 1;
            continue;
        }
        let head = b.get(at..at + 110).ok_or_else(|| bad("cut short"))?;
        if &head[..6] != b"070701" && &head[..6] != b"070702" {
            return Err(bad("not newc"));
        }
        let field = |i: usize| {
            std::str::from_utf8(&head[6 + i * 8..14 + i * 8])
                .ok()
                .and_then(|s| u32::from_str_radix(s, 16).ok())
                .ok_or_else(|| bad("bad header"))
        };
        let (mode, size, namesize) = (field(1)?, field(6)? as usize, field(11)? as usize);
        let name_at = at + 110;
        let name = b.get(name_at..name_at + namesize.saturating_sub(1)).ok_or_else(|| bad("name past the end"))?;
        let name = std::str::from_utf8(name).map_err(|_| bad("name not UTF-8"))?;
        let data_at = (name_at + namesize).next_multiple_of(4);
        let data = b.get(data_at..data_at + size).ok_or_else(|| bad("data past the end"))?;
        at = (data_at + size).next_multiple_of(4);
        if name == "TRAILER!!!" {
            continue;
        }
        out.push(Entry { name, mode, data, rdev: (field(9)?, field(10)?) });
    }
    Ok(out)
}

/// `name` under `root`, or None when it would leave it.
pub fn under(root: &Path, name: &str) -> Option<PathBuf> {
    let mut p = root.to_path_buf();
    for c in Path::new(name).components() {
        match c {
            Component::Normal(c) => p.push(c),
            Component::CurDir | Component::RootDir => {}
            _ => return None,
        }
    }
    (p != root).then_some(p)
}

/// Directories, files and links of `entries` under `root`; a file there
/// already is replaced. Nothing is written through a link the archive made.
/// Returns the paths written.
pub fn unpack(entries: &[Entry], root: &Path) -> io::Result<Vec<PathBuf>> {
    use std::os::unix::fs::OpenOptionsExt;
    let (mut done, mut links) = (vec![], Vec::<PathBuf>::new());
    for e in entries {
        let Some(p) = under(root, e.name) else { return Err(bad(&format!("{} leaves the root", e.name))) };
        if links.iter().any(|l| p.starts_with(l)) {
            return Err(bad(&format!("{} is through a link of the archive", e.name)));
        }
        if let Some(d) = p.parent() {
            fs::create_dir_all(d)?;
        }
        match e.mode & 0o170000 {
            DIR => fs::create_dir_all(&p)?,
            FILE => {
                let _ = fs::remove_file(&p);
                let mut f = fs::File::options()
                    .write(true)
                    .create_new(true)
                    .mode(e.mode & 0o7777)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(&p)?;
                f.write_all(e.data)?;
                f.set_permissions(fs::Permissions::from_mode(e.mode & 0o7777))?;
            }
            LINK => {
                let _ = fs::remove_file(&p);
                let to = std::str::from_utf8(e.data).map_err(|_| bad("link not UTF-8"))?;
                symlink(to, &p)?;
                links.push(p.clone());
            }
            _ => continue,
        }
        done.push(p);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_entry_of_4_gib() {
        assert_eq!(size(u32::MAX as usize, "an entry").unwrap(), u32::MAX);
        let e = size(1 << 32, "an entry").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn round_trip() {
        let c = write([Entry::new("/a", FILE | 0o400, b"xy"), Entry::new("d", DIR | 0o755, &[])]).unwrap();
        assert!(c.starts_with(
            b"070701\
            00000001000081000000000000000000000000010000000000000002"
        ));
        assert_eq!(c.len() % 4, 0);
        let mut two = c.clone();
        two.extend([0; 8]);
        two.extend(write([Entry::new("l", LINK | 0o777, b"a")]).unwrap());
        let e = read(&two).unwrap();
        let got: Vec<_> = e.iter().map(|e| (e.name, e.mode, e.data)).collect();
        assert_eq!(got, [("a", FILE | 0o400, &b"xy"[..]), ("d", DIR | 0o755, b""), ("l", LINK | 0o777, b"a")]);
        assert!(read(EMPTY).unwrap().is_empty());
        assert!(read(&c[..c.len() - 20]).is_err());
    }

    #[test]
    fn stays_under_root() {
        let dir = std::env::temp_dir().join(format!("psboot-cpio-{}", std::process::id()));
        let c = write([Entry::new("x/y", FILE | 0o644, b"1"), Entry::new("z", LINK | 0o777, b"x/y")]).unwrap();
        unpack(&read(&c).unwrap(), &dir).unwrap();
        assert_eq!(fs::read(dir.join("z")).unwrap(), b"1");
        let evil = write([Entry::new("../evil", FILE | 0o644, b"1")]).unwrap();
        assert!(unpack(&read(&evil).unwrap(), &dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nothing_through_its_own_links() {
        let dir = std::env::temp_dir().join(format!("psboot-cpio-links-{}", std::process::id()));
        let (root, out) = (dir.join("root"), dir.join("out"));
        fs::create_dir_all(root.join("usr/lib")).unwrap();
        fs::create_dir_all(&out).unwrap();
        let out_s = out.to_str().unwrap();
        // The root's own links are followed: a merged /usr.
        symlink("usr/lib", root.join("lib")).unwrap();
        unpack(&read(&write([Entry::new("lib/m.ko", FILE | 0o644, b"m")]).unwrap()).unwrap(), &root).unwrap();
        assert_eq!(fs::read(root.join("usr/lib/m.ko")).unwrap(), b"m");
        for evil in [
            write([Entry::new("a", LINK | 0o777, out_s.as_bytes()), Entry::new("a/f", FILE | 0o644, b"1")]).unwrap(),
            write([Entry::new("b", LINK | 0o777, out_s.as_bytes()), Entry::new("b/d", DIR | 0o755, &[])]).unwrap(),
            write([Entry::new("c", LINK | 0o777, b"../out/f"), Entry::new("c", FILE | 0o644, b"1")]).unwrap(),
        ] {
            assert!(unpack(&read(&evil).unwrap(), &root).is_err());
        }
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
