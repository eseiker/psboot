//! A psboot plugin: every file system read-only, to boot a kernel, a UKI, a BLS entry file or an ISO image found
//! on one.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use psboot_efiboot::list;
use psboot_plugin::{self as host, Disk, Item, Picked, Place};
use rustix::fd::{AsRawFd, OwnedFd};
use rustix::fs::{self as fs, FileType, Mode, OFlags, ResolveFlags};

mod firmware;
mod iso;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Dir,
    Kernel,
    Uki,
    Entry,
    Iso,
    Other,
}

struct Files;

psboot_plugin::plugin!(Files);

impl host::Plugin for Files {
    fn items(&self, place: Place) -> Vec<Item> {
        if place != Place::Advanced {
            return vec![];
        }
        let sub = "A kernel or an entry on any disk".into();
        let browse = Item { id: "browse".into(), title: "Browse files".into(), sub, icon: "folder".into(), off: false };
        let sub = "Every .iso on the disks".into();
        vec![browse, Item { id: "iso".into(), title: "ISO images".into(), sub, icon: "disk".into(), off: false }]
    }

    fn picked(&self, _place: Place, id: &str) -> Picked {
        if id == "iso" {
            iso::images()
        } else {
            file_systems()
        }
        Picked::Nothing
    }
}

fn file_systems() {
    let mut last = 0;
    loop {
        let found = host::disks();
        if found.is_empty() {
            host::tell("No file systems found", "");
            return;
        }
        let items = found
            .iter()
            .map(|d| Item {
                title: if d.label.is_empty() { name(&d.dev).into() } else { d.label.clone() },
                sub: format!("{}, {}", d.kind, d.dev),
                icon: "disk".into(),
                ..Default::default()
            })
            .collect();
        let Some(n) = host::choose("File systems", items, last) else { return };
        last = n;
        let d = &found[n];
        let title = if d.label.is_empty() { name(&d.dev) } else { &d.label };
        match host::mount(&d.dev) {
            Ok(top) => folder(title, d, &top, &top),
            Err(e) => host::tell(&format!("Cannot mount {}", d.dev), &e),
        }
    }
}

fn name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn join(dir: &str, n: &str) -> String {
    format!("{}/{n}", dir.trim_end_matches('/'))
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(d, _)| d)
}

fn stat(p: &str) -> Option<fs::Stat> {
    fs::stat(p).ok()
}

fn is_dir(p: &str) -> bool {
    stat(p).is_some_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::Directory)
}

fn is_file(p: &str) -> bool {
    stat(p).is_some_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::RegularFile)
}

fn size_of(p: &str) -> u64 {
    stat(p).map_or(0, |s| s.st_size as u64)
}

/// `p` under the file system mounted on `top`, as that file system has it: `top` joined with a path through no
/// link. None when a link or `..` leads out of it.
fn inside(top: &str, p: &str) -> Option<String> {
    let rel = p.strip_prefix(top)?.trim_start_matches('/');
    let path = OFlags::PATH | OFlags::CLOEXEC;
    let dir = fs::open(top, path | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let f = match fs::openat2(&dir, rel, path, Mode::empty(), ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS) {
        // A kernel before 5.6: links followed, then the same check.
        Err(rustix::io::Errno::NOSYS) => fs::open(join(top, rel), path, Mode::empty()),
        f => f,
    };
    let at = |fd: &OwnedFd| {
        let link = format!("/proc/self/fd/{}", fd.as_raw_fd());
        fs::readlinkat(fs::CWD, link, Vec::new()).ok()?.into_string().ok()
    };
    let (top_at, at) = (at(&dir)?, at(&f.ok()?)?);
    let rest = at.strip_prefix(&top_at)?;
    (rest.is_empty() || rest.starts_with('/')).then(|| format!("{}{rest}", top.trim_end_matches('/')))
}

/// A regular file opened to read: a link may lead to a FIFO or a device, which is no file, not a wait.
fn open(p: &str) -> Option<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = fs::open(p, flags, Mode::empty()).ok()?;
    (FileType::from_raw_mode(fs::fstat(&fd).ok()?.st_mode) == FileType::RegularFile).then_some(fd)
}

/// Up to `max` bytes from its start.
fn head(p: &str, max: usize) -> Vec<u8> {
    let Some(fd) = open(p) else { return vec![] };
    let mut b = vec![0; max];
    let mut n = 0;
    while n < max {
        match rustix::io::read(&fd, &mut b[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    b.truncate(n);
    b
}

fn text(p: &str) -> Option<String> {
    String::from_utf8(head(p, 1 << 16)).ok()
}

#[cfg(not(test))]
fn is_uki(p: &str) -> bool {
    host::uki(p).is_ok()
}

#[cfg(test)]
fn is_uki(_: &str) -> bool {
    false
}

fn kind(p: &str) -> Kind {
    if is_dir(p) {
        return Kind::Dir;
    }
    let b = head(p, 0x240);
    let at = |i: usize, s: &[u8]| b.get(i..i + s.len()) == Some(s);
    let n = name(p);
    if at(0x202, b"HdrS") || at(0x38, b"ARM\x64") || (at(0, b"MZ") && at(4, b"zimg")) {
        return Kind::Kernel;
    }
    if at(0, b"MZ") && is_uki(p) {
        return Kind::Uki;
    }
    if at(0, &[0x1f, 0x8b]) && (n.starts_with("vmlinu") || n.starts_with("Image")) {
        return Kind::Kernel;
    }
    if n.ends_with(".conf") && entry(p).is_some() {
        return Kind::Entry;
    }
    if iso::is_iso(p) {
        return Kind::Iso;
    }
    Kind::Other
}

fn size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{}.{} GiB", n >> 30, ((n % (1 << 30)) * 10) >> 30),
        n if n >= 1 << 20 => format!("{}.{} MiB", n >> 20, ((n % (1 << 20)) * 10) >> 20),
        n if n >= 1 << 10 => format!("{} KiB", n >> 10),
        n => format!("{n} bytes"),
    }
}

/// The folder `dir` on the file system mounted on `top`, until Esc.
fn folder(title: &str, d: &Disk, top: &str, dir: &str) {
    let dev = d.dev.as_str();
    let mut last = 0;
    loop {
        let mut found: Vec<(String, Kind)> = list(dir)
            .into_iter()
            .map(|n| join(dir, &n))
            .map(|p| {
                let k = kind(&p);
                (p, k)
            })
            .collect();
        found.sort_by_key(|(p, k)| (*k != Kind::Dir, name(p).to_lowercase()));
        let shown = format!("/{}", dir.strip_prefix(top).unwrap_or(dir).trim_start_matches('/'));
        if found.is_empty() {
            host::tell(&format!("{title}: {shown} is empty"), "");
            return;
        }
        let items = found
            .iter()
            .map(|(p, k)| {
                let (icon, sub) = match k {
                    Kind::Dir => ("folder", "Folder".to_string()),
                    Kind::Kernel => ("kernel", format!("Kernel, {}", size(size_of(p)))),
                    Kind::Uki => ("kernel", format!("Unified kernel image, {}", size(size_of(p)))),
                    Kind::Entry => ("file", "Boot entry".into()),
                    Kind::Iso => ("disk", format!("ISO image, {}", size(size_of(p)))),
                    Kind::Other => ("file", size(size_of(p))),
                };
                Item { title: name(p).into(), sub, icon: icon.into(), ..Default::default() }
            })
            .collect();
        let Some(n) = host::choose(&format!("{title}: {shown}"), items, last.min(found.len() - 1)) else { return };
        last = n;
        let (p, k) = &found[n];
        let n = name(p);
        if *k == Kind::Dir {
            folder(title, d, top, p);
            continue;
        }
        let Some(p) = &inside(top, p) else {
            host::tell(&format!("Cannot open {n}"), "It is a link that leads out of its file system");
            continue;
        };
        let err = match k {
            Kind::Dir => None,
            Kind::Kernel => kernel(n, dev, top, p),
            Kind::Uki => {
                let given = host::uki(p).unwrap_or_default();
                arguments(n, &given).map(|a| host::boot(n, p, "", &a, dev))
            }
            Kind::Entry => boot_entry(dev, top, p),
            Kind::Iso => iso::boot(d, top, p),
            Kind::Other if host::open(p) => None,
            Kind::Other => {
                host::tell(n, "psboot boots kernels, unified kernel images, boot entries and ISO images");
                None
            }
        };
        if let Some(e) = err {
            host::tell(&format!("Cannot boot {n}"), &e);
        }
    }
}

/// The kernel arguments to boot with, starting as `given`; None for Esc.
fn arguments(name: &str, given: &str) -> Option<String> {
    host::ask(&format!("Kernel arguments for {name}"), "Esc goes back", given)
}

/// psboot's own console=, so that the kernel writes where psboot did.
fn consoles() -> String {
    let own = text("/proc/cmdline").unwrap_or_default();
    own.split_whitespace().filter(|a| a.starts_with("console=")).collect::<Vec<_>>().join(" ")
}

/// A kernel: an initrd from its folder, or none, then its arguments; the error, or None for Esc.
fn kernel(n: &str, dev: &str, top: &str, k: &str) -> Option<String> {
    let dir = parent(k);
    let mut initrds: Vec<String> = list(dir)
        .into_iter()
        .filter(|f| {
            let l = f.to_lowercase();
            l.contains("initr") || l.ends_with(".img") || l.contains(".cpio")
        })
        .filter_map(|f| inside(top, &join(dir, &f)))
        .filter(|p| p != k && is_file(p))
        .collect();
    initrds.sort();
    initrds.dedup();
    let mut items: Vec<Item> = initrds
        .iter()
        .map(|p| Item { title: name(p).into(), sub: size(size_of(p)), icon: "file".into(), ..Default::default() })
        .collect();
    items.push(Item { title: "No initrd".into(), icon: "file".into(), ..Default::default() });
    let i = host::choose(&format!("Initrd for {n}"), items, 0)?;
    let initrd = initrds.get(i).cloned().unwrap_or_default();
    let args = arguments(n, &consoles())?;
    Some(host::boot(n, k, &initrd, &args, dev))
}

/// A BLS type 1 entry's title, linux or efi, initrds and options.
struct Entry {
    title: String,
    linux: String,
    initrds: Vec<String>,
    options: String,
}

fn entry(p: &str) -> Option<Entry> {
    let t = text(p)?;
    let mut e = Entry { title: String::new(), linux: String::new(), initrds: Vec::new(), options: String::new() };
    for l in t.lines() {
        let (k, v) = l.trim().split_once(char::is_whitespace).map_or((l.trim(), ""), |(k, v)| (k, v.trim()));
        match k {
            "title" => e.title = v.into(),
            "linux" | "efi" | "uki" => e.linux = v.into(),
            "initrd" => e.initrds.push(v.into()),
            "options" => e.options = [e.options.as_str(), v].join(" ").trim().into(),
            _ => {}
        }
    }
    (!e.linux.is_empty()).then_some(e)
}

/// A file an entry names: from the file system's top, or the folder its loader/ is in; never out of the file system.
fn named(top: &str, conf: &str, f: &str) -> Option<String> {
    let rel = f.trim_start_matches('/');
    let base = parent(parent(parent(conf)));
    let base = (base.starts_with(top) && base.len() >= top.len()).then_some(base);
    [Some(top), base].into_iter().flatten().filter_map(|b| inside(top, &join(b, rel))).find(|p| is_file(p))
}

fn boot_entry(dev: &str, top: &str, conf: &str) -> Option<String> {
    let e = entry(conf)?;
    let title = if e.title.is_empty() { name(conf).trim_end_matches(".conf").into() } else { e.title.clone() };
    let Some(kernel) = named(top, conf, &e.linux) else { return Some(format!("{}: not found", e.linux)) };
    let mut initrds = Vec::new();
    for i in &e.initrds {
        match named(top, conf, i) {
            Some(p) => initrds.push(p),
            None => return Some(format!("{i}: not found")),
        }
    }
    let initrd = initrds.join("\n");
    let given = if e.options.is_empty() && kind(&kernel) == Kind::Uki {
        host::uki(&kernel).unwrap_or_default()
    } else {
        e.options
    };
    let args = arguments(&title, &given)?;
    Some(host::boot(&title, &kernel, &initrd, &args, dev))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_and_kinds() {
        let dir = std::env::temp_dir().join(format!("psboot-files-{}", std::process::id()));
        let d = dir.to_str().unwrap();
        let entries = dir.join("boot/loader/entries");
        std::fs::create_dir_all(&entries).unwrap();
        let mut bz = vec![0u8; 0x300];
        bz[0x202..0x206].copy_from_slice(b"HdrS");
        std::fs::write(dir.join("boot/vmlinuz-6"), &bz).unwrap();
        std::fs::write(dir.join("boot/initrd-6"), b"070701").unwrap();
        let conf = join(d, "boot/loader/entries/a.conf");
        std::fs::write(&conf, "title A\nlinux /vmlinuz-6\ninitrd /initrd-6\noptions root=x\noptions quiet\n").unwrap();
        std::fs::write(entries.join("b.conf"), "timeout 3\n").unwrap();
        assert!(kind(&join(d, "boot")) == Kind::Dir);
        assert!(kind(&join(d, "boot/vmlinuz-6")) == Kind::Kernel);
        assert!(kind(&conf) == Kind::Entry);
        assert!(kind(&join(d, "boot/loader/entries/b.conf")) == Kind::Other);
        let mut l = list(&join(d, "boot"));
        l.sort();
        assert_eq!(l, ["initrd-6", "loader", "vmlinuz-6"]);
        let e = entry(&conf).unwrap();
        assert_eq!((e.title.as_str(), e.options.as_str()), ("A", "root=x quiet"));
        assert_eq!(e.initrds, ["/initrd-6"]);
        std::fs::write(&conf, "linux /vmlinuz-6\ninitrd /ucode\ninitrd /initrd-6\n").unwrap();
        assert_eq!(entry(&conf).unwrap().initrds, ["/ucode", "/initrd-6"]);
        // /boot on the root: the entry's paths are below boot/.
        assert_eq!(named(d, &conf, &e.linux), Some(join(d, "boot/vmlinuz-6")));
        // A path or a link out of the file system names no file; a FIFO is not waited for.
        let out = std::env::temp_dir().join(format!("psboot-files-out-{}", std::process::id()));
        std::fs::write(&out, b"S").unwrap();
        let up = format!("/../{}", out.file_name().unwrap().to_str().unwrap());
        assert!(is_file(&join(d, &up)) && named(d, &conf, &up).is_none());
        std::os::unix::fs::symlink(&out, dir.join("boot/out")).unwrap();
        assert!(is_file(&join(d, "boot/out")) && named(d, &conf, "/out").is_none());
        std::os::unix::fs::symlink("/boot/vmlinuz-6", dir.join("boot/abs")).unwrap();
        assert_eq!(inside(d, &join(d, "boot/abs")), Some(join(d, "boot/vmlinuz-6")));
        fs::mknodat(fs::CWD, join(d, "fifo"), FileType::Fifo, Mode::RUSR, 0).unwrap();
        assert!(head(&join(d, "fifo"), 4).is_empty());
        std::fs::remove_file(out).unwrap();
        assert_eq!((size(3 << 20), size(1536 << 20)), ("3.0 MiB".into(), "1.5 GiB".into()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
