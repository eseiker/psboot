//! A layer's tar into the image, top layer first: an entry is kept only when no upper layer has its path or
//! whited it out, so nothing is unpacked twice.
use crate::squashfs::{self, Kind, Meta, Out, Writer};
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// Where bytes come from: 0 at the end.
pub trait Read {
    fn read(&mut self, b: &mut [u8]) -> Result<usize, String>;
}

fn exact(r: &mut dyn Read, mut b: &mut [u8]) -> Result<bool, String> {
    let mut first = true;
    while !b.is_empty() {
        let n = r.read(b)?;
        if n == 0 {
            return if first { Ok(false) } else { Err("the layer ends inside an entry".into()) };
        }
        first = false;
        b = &mut b[n..];
    }
    Ok(true)
}

/// What upper layers whited out.
#[derive(Default)]
pub struct Gone {
    paths: BTreeSet<String>,
    opaque: BTreeSet<String>,
}

impl Gone {
    /// Whether `p`, or a directory it is in, was whited out.
    fn hides(&self, p: &str) -> bool {
        let under_opaque_root = !p.is_empty() && self.opaque.contains("");
        under_opaque_root
            || p.match_indices('/').map(|(i, _)| i).chain([p.len()]).any(|i| {
                let a = &p[..i];
                self.paths.contains(a) || (i < p.len() && self.opaque.contains(a))
            })
    }
}

fn octal(b: &[u8]) -> u64 {
    if b.first().is_some_and(|&c| c & 0x80 != 0) {
        return b[1..].iter().fold((b[0] & 0x7f) as u64, |v, &c| (v << 8) | c as u64);
    }
    let s = core::str::from_utf8(b).unwrap_or("");
    u64::from_str_radix(s.trim_matches(|c: char| c == '\0' || c == ' '), 8).unwrap_or(0)
}

fn text(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// The deepest path taken, and Linux's longest name: each level is a node, and a step down the stack as the image
/// is written.
const DEPTH_MAX: usize = 256;
const NAME_MAX: usize = 255;

/// A member's path from the image's root, `/` and `./` in front dropped; `..` could reach out of it, so it and `.`
/// are refused anywhere else.
fn norm(p: &str) -> Result<String, String> {
    let parts: Vec<&str> = p.split('/').filter(|c| !c.is_empty()).skip_while(|&c| c == ".").collect();
    if parts.iter().any(|&c| c == "." || c == "..") {
        return Err(format!("{p}: . or .. in a layer's path"));
    }
    if parts.len() > DEPTH_MAX || parts.iter().any(|c| c.len() > NAME_MAX) {
        let start: String = p.chars().take(64).collect();
        return Err(format!("{start}…: a path too deep or a name too long in a layer"));
    }
    Ok(parts.join("/"))
}

/// What a pax header says.
#[derive(Default)]
struct Pax {
    path: Option<String>,
    link: Option<String>,
    size: Option<u64>,
    uid: Option<u32>,
    gid: Option<u32>,
    mtime: Option<u32>,
    xattrs: Vec<(String, Vec<u8>)>,
}

impl Pax {
    fn parse(&mut self, mut b: &[u8]) {
        while let Some(sp) = b.iter().position(|&c| c == b' ') {
            let Some(n) = core::str::from_utf8(&b[..sp]).ok().and_then(|n| n.parse::<usize>().ok()) else { return };
            if n <= sp + 1 || n > b.len() {
                return;
            }
            let rec = &b[sp + 1..n - 1];
            b = &b[n..];
            let Some(eq) = rec.iter().position(|&c| c == b'=') else { continue };
            let (k, v) = (String::from_utf8_lossy(&rec[..eq]), &rec[eq + 1..]);
            let s = || String::from_utf8_lossy(v).into_owned();
            let num = || s().split('.').next().and_then(|n| n.parse::<u64>().ok());
            match &*k {
                "path" => self.path = Some(s()),
                "linkpath" => self.link = Some(s()),
                "size" => self.size = num(),
                "uid" => self.uid = num().map(|n| n as u32),
                "gid" => self.gid = num().map(|n| n as u32),
                "mtime" => self.mtime = num().map(|n| n as u32),
                k => {
                    if let Some(name) = k.strip_prefix("SCHILY.xattr.") {
                        self.xattrs.push((name.to_string(), v.to_vec()));
                    }
                }
            }
        }
    }
}

/// Files kept aside as they go into the image too: the kernel, and the modules the live system starts with.
pub trait Keep {
    fn wants(&mut self, path: &str) -> bool;
    /// An error when `size` more bytes are more than it keeps.
    fn fits(&mut self, size: u64) -> Result<(), String>;
    fn got(&mut self, path: &str, data: Vec<u8>);
    /// An error when memory runs out; asked as the image grows.
    fn room(&mut self) -> Result<(), String>;
}

/// How much of a layer goes by between two [`Keep::room`]s.
const ROOM_EVERY: u64 = 16 << 20;

#[derive(Default)]
struct Seen(u64);

impl Seen {
    fn more(&mut self, n: u64, keep: &mut dyn Keep) -> Result<(), String> {
        let before = self.0 / ROOM_EVERY;
        self.0 += n;
        if self.0 / ROOM_EVERY == before { Ok(()) } else { keep.room() }
    }
}

/// A tar entry: its header, its data still to read.
struct Entry {
    path: String,
    kind: u8,
    link: String,
    size: u64,
    m: Meta,
    dev: [u8; 16],
}

impl Entry {
    fn file(&self) -> bool {
        matches!(self.kind, b'0' | 0 | b'7')
    }

    /// The memory its header takes, about.
    fn weight(&self) -> u64 {
        let xattrs: usize = self.m.xattrs.iter().map(|(k, v)| k.len() + v.len()).sum();
        (512 + self.path.len() + self.link.len() + xattrs) as u64
    }
}

/// A tar's entries, pax and GNU long names folded in.
#[derive(Default)]
struct Entries {
    pax: Pax,
    long: Option<String>,
    long_link: Option<String>,
}

impl Entries {
    fn next(&mut self, r: &mut dyn Read) -> Result<Option<Entry>, String> {
        let mut h = [0u8; 512];
        loop {
            if !exact(r, &mut h)? {
                return Ok(None);
            }
            if h.iter().all(|&c| c == 0) {
                continue;
            }
            let size = octal(&h[124..136]);
            let kind = h[156];
            if matches!(kind, b'x' | b'g' | b'L' | b'K') {
                if size > 1 << 20 {
                    return Err("a tar header too big".into());
                }
                let mut d = vec![0u8; size.next_multiple_of(512) as usize];
                if !exact(r, &mut d)? {
                    return Err("the layer ends inside an entry".into());
                }
                let d = &d[..size as usize];
                match kind {
                    b'x' => self.pax.parse(d),
                    b'L' => self.long = Some(text(d)),
                    b'K' => self.long_link = Some(text(d)),
                    _ => {}
                }
                continue;
            }
            let pax = &mut self.pax;
            let posix = &h[257..263] == b"ustar\0";
            let name = self.long.take().or(pax.path.take()).unwrap_or_else(|| {
                let n = text(&h[..100]);
                let prefix = if posix { text(&h[345..500]) } else { String::new() };
                if prefix.is_empty() { n } else { format!("{prefix}/{n}") }
            });
            let link = self.long_link.take().or(pax.link.take()).unwrap_or_else(|| text(&h[157..257]));
            let m = Meta {
                mode: octal(&h[100..108]) as u32,
                uid: pax.uid.take().unwrap_or(octal(&h[108..116]) as u32),
                gid: pax.gid.take().unwrap_or(octal(&h[116..124]) as u32),
                mtime: pax.mtime.take().unwrap_or(octal(&h[136..148]) as u32),
                xattrs: core::mem::take(&mut pax.xattrs),
            };
            let size = pax.size.take().unwrap_or(size);
            // Links, devices, directories and FIFOs are their header; any other type, known or not, has data.
            let size = if matches!(kind, b'1'..=b'6') { 0 } else { size };
            return Ok(Some(Entry { path: norm(&name)?, kind, link, size, m, dev: h[329..345].try_into().unwrap() }));
        }
    }
}

/// The rest of an entry's data, and its padding to the next 512 bytes, to `to`.
fn data(
    r: &mut dyn Read,
    n: u64,
    buf: &mut [u8],
    to: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    copy(r, n, buf, to)?;
    let pad = (n.next_multiple_of(512) - n) as usize;
    if pad > 0 && !exact(r, &mut buf[..pad])? {
        return Err("the layer ends inside an entry".into());
    }
    Ok(())
}

/// Files and their hard links: (file, links).
type Links = Vec<(String, Vec<String>)>;

fn link(l: &mut Links, file: &str, path: &str) {
    match l.iter_mut().find(|l| l.0 == file) {
        Some(l) => l.1.push(path.into()),
        None => l.push((file.into(), vec![path.into()])),
    }
}

/// The links of the file `e` is.
fn of<'a>(l: &'a Links, e: &Entry) -> &'a [String] {
    l.iter().find(|l| e.file() && l.0 == e.path).map_or(&[], |l| &l.1)
}

/// What [`links`] reads a layer again for: hard links whose file the layer did not keep (an upper layer has or
/// hid its path), and hard links kept aside, their data gone by with their file.
#[derive(Default)]
pub struct Later {
    links: Links,
    keep: Links,
}

impl Later {
    pub fn is_empty(&self) -> bool {
        self.links.is_empty() && self.keep.is_empty()
    }
}

/// One layer from `r` into `w`, under what `gone` holds; then adds its own whiteouts to `gone`. Returns what
/// [`links`] reads the layer again for.
pub fn unpack<O: Out>(
    r: &mut dyn Read,
    w: &mut Writer<O>,
    gone: &mut Gone,
    keep: &mut dyn Keep,
) -> Result<Later, String> {
    let mut own = Gone::default();
    let mut mine = BTreeSet::new();
    let mut entries = Entries::default();
    let mut buf = vec![0u8; 64 << 10];
    let mut left_out = BTreeSet::new();
    let mut later = Later::default();
    let mut seen = Seen::default();
    while let Some(e) = entries.next(r)? {
        seen.more(e.weight(), keep)?;
        let node = put(w, gone, &mut own, &mut mine, &e)?;
        match node {
            Some(Put::Node) if e.file() => {
                let mut kept = None;
                if keep.wants(&e.path) {
                    keep.fits(e.size)?;
                    kept = Some(Vec::new());
                }
                data(r, e.size, &mut buf, &mut |b| {
                    if let Some(k) = &mut kept {
                        k.extend_from_slice(b);
                    }
                    seen.more(b.len() as u64, keep)?;
                    w.data(b)
                })?;
                if let Some(k) = kept {
                    keep.got(&e.path, k);
                }
                continue;
            }
            Some(Put::Link(to)) => {
                if keep.wants(&e.path) {
                    link(&mut later.keep, &to, &e.path);
                }
                if left_out.contains(&to) {
                    link(&mut later.links, &to, &e.path);
                } else if let (Some(n), Some((dir, base))) = (w.find(&to), split(w, &e.path)) {
                    w.link(dir, base, n)?;
                }
            }
            None if e.file() => {
                left_out.insert(e.path);
            }
            _ => {}
        }
        data(r, e.size, &mut buf, &mut |_| Ok(()))?;
    }
    gone.paths.extend(own.paths);
    gone.opaque.extend(own.opaque);
    Ok(later)
}

/// The files of `later` from the layer `r` again: into the image under their links' paths, and to `keep`.
pub fn links<O: Out>(r: &mut dyn Read, w: &mut Writer<O>, later: &Later, keep: &mut dyn Keep) -> Result<(), String> {
    let mut entries = Entries::default();
    let mut buf = vec![0u8; 64 << 10];
    let mut seen = Seen::default();
    while let Some(e) = entries.next(r)? {
        let (paths, wanted) = (of(&later.links, &e), of(&later.keep, &e));
        let mut first = None;
        for p in paths {
            let Some((d, base)) = split(w, p) else { continue };
            match first {
                Some(n) => w.link(d, base, n)?,
                None => first = Some(w.add(d, base, Kind::File { start: 0, size: 0, blocks: vec![] }, &e.m)?),
            }
        }
        let mut kept = None;
        if !wanted.is_empty() {
            keep.fits(e.size.saturating_mul(wanted.len() as u64))?;
            kept = Some(Vec::new());
        }
        // The data after the links: it goes to the file last added.
        data(r, e.size, &mut buf, &mut |b| {
            if let Some(k) = &mut kept {
                k.extend_from_slice(b);
            }
            if first.is_none() {
                return Ok(());
            }
            seen.more(b.len() as u64, keep)?;
            w.data(b)
        })?;
        if let Some(k) = kept {
            wanted.iter().for_each(|p| keep.got(p, k.clone()));
        }
    }
    Ok(())
}

fn copy(
    r: &mut dyn Read,
    mut n: u64,
    buf: &mut [u8],
    to: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    while n > 0 {
        let m = buf.len().min(n as usize);
        let k = r.read(&mut buf[..m])?;
        if k == 0 {
            return Err("the layer ends inside a file".into());
        }
        to(&buf[..k])?;
        n -= k as u64;
    }
    Ok(())
}

enum Put {
    Node,
    /// A hard link, to this path.
    Link(String),
}

/// The directory `path` is in, made as needed, and its name.
fn split<'a, O: Out>(w: &mut Writer<O>, path: &'a str) -> Option<(usize, &'a str)> {
    let (dir, base) = path.rsplit_once('/').unwrap_or(("", path));
    Some((w.dir(dir)?, base))
}

/// Puts the entry in the image if nothing above has it, in place of what this layer's earlier entries (`mine`) put
/// at its path: None when it is left out.
fn put<O: Out>(
    w: &mut Writer<O>,
    gone: &Gone,
    own: &mut Gone,
    mine: &mut BTreeSet<usize>,
    e: &Entry,
) -> Result<Option<Put>, String> {
    let path = e.path.as_str();
    let (dir, base) = path.rsplit_once('/').unwrap_or(("", path));
    if base == ".wh..wh..opq" {
        own.opaque.insert(dir.to_string());
        return Ok(None);
    }
    if let Some(b) = base.strip_prefix(".wh.") {
        own.paths.insert(if dir.is_empty() { b.to_string() } else { format!("{dir}/{b}") });
        return Ok(None);
    }
    if gone.hides(path) {
        return Ok(None);
    }
    if let Some(n) = w.find(path) {
        let replaced = mine.contains(&n);
        // A directory over a directory gives it its metadata and keeps what is in it.
        if e.kind == b'5' && w.is_dir(n) && (replaced || w.implied(n)) {
            w.describe(n, &e.m)?;
            return Ok(None);
        }
        if !replaced {
            return Ok(None);
        }
        w.unlink(path);
    }
    if e.kind == b'1' {
        return Ok(Some(Put::Link(norm(&e.link)?)));
    }
    let Some(parent) = w.dir(dir) else { return Ok(None) };
    let (major, minor) = (octal(&e.dev[..8]) as u32, octal(&e.dev[8..]) as u32);
    let k = match e.kind {
        b'0' | 0 | b'7' => Kind::File { start: 0, size: 0, blocks: vec![] },
        b'2' => Kind::Symlink(e.link.clone()),
        b'3' => Kind::Char(squashfs::dev(major, minor)),
        b'4' => Kind::Block(squashfs::dev(major, minor)),
        b'5' => Kind::Dir(Default::default()),
        b'6' => Kind::Fifo,
        _ => return Ok(None),
    };
    mine.insert(w.add(parent, base, k, &e.m)?);
    Ok(Some(Put::Node))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blob::{Blob, Tar};
    use std::process::Command;

    #[derive(Default)]
    struct Kept(Vec<String>);

    impl Keep for Kept {
        fn wants(&mut self, p: &str) -> bool {
            p.ends_with("vmlinuz")
        }
        fn fits(&mut self, size: u64) -> Result<(), String> {
            if size > 64 { Err("too big to keep".into()) } else { Ok(()) }
        }
        fn got(&mut self, p: &str, data: Vec<u8>) {
            self.0.push(format!("{p}={}", String::from_utf8_lossy(&data)));
        }
        fn room(&mut self) -> Result<(), String> {
            Err("out of memory".into())
        }
    }

    #[test]
    fn paths() {
        assert_eq!(norm("./usr/lib/").unwrap(), "usr/lib");
        assert_eq!(norm("/etc//f").unwrap(), "etc/f");
        assert_eq!(norm("./").unwrap(), "");
        assert_eq!(norm(".").unwrap(), "");
        for bad in ["../etc/shadow", "a/../../b", "/..", "a/./b", "a/.."] {
            assert!(norm(bad).is_err(), "{bad}");
        }
        assert!(norm(&"d/".repeat(DEPTH_MAX)).is_ok() && norm(&"d/".repeat(DEPTH_MAX + 1)).is_err());
        assert!(norm(&"n".repeat(NAME_MAX)).is_ok() && norm(&"n".repeat(NAME_MAX + 1)).is_err());
    }

    /// A tar of one file, `size` bytes of `fill`.
    fn tar_of(name: &str, size: usize, fill: u8) -> Vec<u8> {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[156] = b'0';
        let mut t = h.to_vec();
        t.resize(512 + size.next_multiple_of(512), fill);
        t
    }

    impl Read for &[u8] {
        fn read(&mut self, b: &mut [u8]) -> Result<usize, String> {
            let n = b.len().min(self.len());
            b[..n].copy_from_slice(&self[..n]);
            *self = &self[n..];
            Ok(n)
        }
    }

    /// A type this does not know (GNU's sparse S) is left out with its data, as POSIX has a reader do.
    #[test]
    fn unknown_types() {
        let mut tar = tar_of("sparse", 512, 0);
        tar[156] = b'S';
        tar.truncate(512);
        // Its data, which looks like a header.
        tar.extend(tar_of("ghost", 0, 0));
        tar.extend(tar_of("after", 3, b'y'));
        let mut w = Writer::new(vec![], 0);
        unpack(&mut &tar[..], &mut w, &mut Gone::default(), &mut Kept::default()).unwrap();
        assert!(w.find("sparse").is_none() && w.find("ghost").is_none() && w.find("after").is_some());
    }

    /// What is kept and the memory left are asked for before a layer has taken them.
    #[test]
    fn limits() {
        let unpack = |tar: Vec<u8>| {
            let mut w = Writer::new(vec![], 0);
            unpack(&mut &tar[..], &mut w, &mut Gone::default(), &mut Kept::default()).map(|_| ())
        };
        assert_eq!(unpack(tar_of("vmlinuz", 64, b'k')), Ok(()));
        assert_eq!(unpack(tar_of("vmlinuz", 65, b'k')), Err("too big to keep".into()));
        assert_eq!(unpack(tar_of("big", ROOM_EVERY as usize - 1024, 0)), Ok(()));
        assert_eq!(unpack(tar_of("big", ROOM_EVERY as usize - 512, 0)), Err("out of memory".into()));
        let many: Vec<u8> = (0..ROOM_EVERY / 512).flat_map(|i| tar_of(&format!("{i}"), 0, 0)).collect();
        assert_eq!(unpack(many), Err("out of memory".into()));
    }

    /// A tar entry of type `kind` and mode `mode`, its data `size` bytes of `fill`.
    fn entry(name: &str, kind: u8, mode: &[u8; 7], size: usize, fill: u8) -> Vec<u8> {
        let mut t = tar_of(name, size, fill);
        t[156] = kind;
        t[100..107].copy_from_slice(mode);
        t
    }

    /// The layers, top first, as a squashfs unpacked into `dir`.
    fn unpacked(dir: &std::path::Path, layers: &[Vec<u8>]) -> std::path::PathBuf {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let (mut w, mut gone) = (Writer::new(vec![], 0), Gone::default());
        for l in layers {
            unpack(&mut &l[..], &mut w, &mut gone, &mut Kept::default()).unwrap();
        }
        let (out, size) = w.finish(0).unwrap();
        std::fs::write(dir.join("img"), &out[..size as usize]).unwrap();
        let x = dir.join("x");
        let r = Command::new("unsquashfs").args(["-no-xattrs", "-d"]).arg(&x).arg(dir.join("img")).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        x
    }

    /// An opaque whiteout at the root hides all of the layers below.
    #[test]
    fn opaque_root() {
        let dir = std::env::temp_dir().join(format!("psboot-opaque-{}", std::process::id()));
        let up = [tar_of("./.wh..wh..opq", 0, 0), tar_of("b", 1, b'b')].concat();
        let low = [tar_of("a", 1, b'a'), tar_of("d/x", 1, b'x'), tar_of("b", 1, b'o')].concat();
        let x = unpacked(&dir, &[up, low]);
        let mut names: Vec<_> = std::fs::read_dir(&x).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["b"]);
        assert_eq!(std::fs::read(x.join("b")).unwrap(), b"b");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A path a layer has twice is its later entry, as extracting the tar makes it; a directory over a directory
    /// keeps what is in it.
    #[test]
    fn later_entry_wins() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("psboot-twice-{}", std::process::id()));
        let mut link = entry("t", b'1', b"0000644", 0, 0);
        link[157] = b'f';
        let layer = [
            tar_of("f", 3, b'1'),
            tar_of("f", 5, b'2'),
            tar_of("g", 1, b'g'),
            entry("g", b'5', b"0000700", 0, 0),
            tar_of("g/in", 1, b'i'),
            entry("d", b'5', b"0000755", 0, 0),
            tar_of("d/in", 1, b'd'),
            entry("d", b'5', b"0000700", 0, 0),
            tar_of("t", 1, b't'),
            link,
        ]
        .concat();
        let x = unpacked(&dir, &[tar_of("f", 2, b'u'), layer.clone()]);
        assert_eq!(std::fs::read(x.join("f")).unwrap(), b"uu", "an upper layer still wins");
        let x = unpacked(&dir, &[layer]);
        assert_eq!(std::fs::read(x.join("f")).unwrap(), b"22222");
        assert_eq!(std::fs::read(x.join("g/in")).unwrap(), b"i");
        assert_eq!(std::fs::read(x.join("d/in")).unwrap(), b"d");
        assert_eq!(std::fs::metadata(x.join("d")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::read(x.join("t")).unwrap(), b"22222");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn sh(dir: &std::path::Path, script: &str) {
        let r = Command::new("sh").arg("-ec").arg(script).current_dir(dir).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    }

    /// Two layers: the upper one whites out, replaces and hides the lower one's files.
    #[test]
    fn layers_top_first() {
        let dir = std::env::temp_dir().join(format!("psboot-layers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        sh(
            &dir,
            "mkdir -p low/usr/lib/modules/6.9 low/etc/d low/opt/o low/var
            echo old > low/etc/f; echo gone > low/etc/g; echo d > low/etc/d/x; echo o > low/opt/o/a
            echo kernel > low/usr/lib/modules/6.9/vmlinuz; ln low/etc/f low/etc/hard; ln -s ../etc/f low/var/s
            chmod 700 low/var
            # The file before its link, and after it.
            tar --format=gnu -C low -cf - ./usr ./opt ./var ./etc/d ./etc/g ./etc/f ./etc/hard | gzip > low.tgz
            tar --format=gnu -C low -cf - ./usr ./opt ./var ./etc/d ./etc/g ./etc/hard ./etc/f | gzip > low2.tgz
            # Two gzip members, as pigz or cat a.gz b.gz make.
            gzip -dc low.tgz > low.tar; head -c 3000 low.tar | gzip > low3.tgz; tail -c +3001 low.tar | gzip >> low3.tgz
            mkdir -p up/etc up/opt/o up/usr
            echo new > up/etc/f; touch up/etc/.wh.g up/opt/o/.wh..wh..opq; echo b > up/opt/o/b
            tar --format=pax -C up -cf - etc opt usr | zstd -q > up.tzst",
        );
        for low in ["low.tgz", "low2.tgz", "low3.tgz"] {
            check(&dir, low);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// As an ostree layer has it: the file in the repository, the kernel's path a hard link to it; kept too when
    /// an upper layer has the repository's path.
    #[test]
    fn hard_links_kept() {
        let dir = std::env::temp_dir().join(format!("psboot-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        sh(
            &dir,
            "o=sysroot/ostree/repo/objects/aa; mkdir -p low/$o low/usr/lib/modules/6.9 low/usr/bin up/$o
            echo kernel > low/$o/k.file; ln low/$o/k.file low/usr/lib/modules/6.9/vmlinuz
            echo tool > low/$o/t.file; ln low/$o/t.file low/usr/bin/tool
            tar --format=pax -C low -cf low.tar ./sysroot ./usr
            echo other > up/$o/k.file; tar --format=pax -C up -cf up.tar ./sysroot",
        );
        for layers in [&["low.tar"][..], &["up.tar", "low.tar"]] {
            let mut w = Writer::new(vec![], 0);
            let (mut gone, mut kept) = (Gone::default(), Kept::default());
            for f in layers {
                let open = || Blob::new(crate::files::open(dir.join(f).to_str().unwrap()).unwrap());
                let later = unpack(&mut Tar::new("tar", open()).unwrap(), &mut w, &mut gone, &mut kept).unwrap();
                assert_eq!(later.is_empty(), *f == "up.tar");
                links(&mut Tar::new("tar", open()).unwrap(), &mut w, &later, &mut kept).unwrap();
            }
            assert_eq!(kept.0, ["usr/lib/modules/6.9/vmlinuz=kernel\n"], "{layers:?}");
            let same = w.find("usr/lib/modules/6.9/vmlinuz") == w.find("sysroot/ostree/repo/objects/aa/k.file");
            assert_eq!(same, layers.len() == 1);
            assert_eq!(w.find("usr/bin/tool"), w.find("sysroot/ostree/repo/objects/aa/t.file"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn check(dir: &std::path::Path, low: &str) {
        let mut w = Writer::new(vec![], 0);
        let mut gone = Gone::default();
        let mut kept = Kept::default();
        for (f, media) in [("up.tzst", "application/vnd.oci.image.layer.v1.tar+zstd"), (low, "tar+gzip")] {
            let open = || Blob::new(crate::files::open(dir.join(f).to_str().unwrap()).unwrap());
            let mut tar = Tar::new(media, open()).unwrap();
            let later = unpack(&mut tar, &mut w, &mut gone, &mut kept).unwrap();
            let sum = Command::new("sha256sum").arg(dir.join(f)).output().unwrap();
            let sum = String::from_utf8_lossy(&sum.stdout).split_whitespace().next().unwrap().to_string();
            assert_eq!(crate::files::digest(dir.join(f).to_str().unwrap()).unwrap(), format!("sha256:{sum}"));
            links(&mut Tar::new(media, open()).unwrap(), &mut w, &later, &mut kept).unwrap();
        }
        assert_eq!(kept.0, ["usr/lib/modules/6.9/vmlinuz=kernel\n"]);
        let (out, size) = w.finish(0).unwrap();
        std::fs::write(dir.join("img"), &out[..size as usize]).unwrap();
        let x = dir.join(format!("x-{low}"));
        let r = Command::new("unsquashfs").args(["-no-xattrs", "-d"]).arg(&x).arg(dir.join("img")).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let read = |p: &str| std::fs::read_to_string(x.join(p)).ok();
        assert_eq!(read("etc/f").as_deref(), Some("new\n"));
        assert_eq!(read("etc/g"), None);
        assert_eq!(read("etc/d/x").as_deref(), Some("d\n"));
        assert_eq!(read("opt/o/a"), None, "opaque");
        assert_eq!(read("opt/o/b").as_deref(), Some("b\n"));
        // As overlayfs has it: the lower layer's link to a path the upper one replaced is the lower file still.
        assert_eq!(read("etc/hard").as_deref(), Some("old\n"), "{low}");
        assert_eq!(std::fs::read_link(x.join("var/s")).unwrap().to_str(), Some("../etc/f"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(x.join("var")).unwrap().permissions().mode() & 0o777, 0o700);
    }
}
