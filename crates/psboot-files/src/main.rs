//! A psboot plugin: every file system read-only, to boot a kernel, a UKI or a BLS entry file found on one.
use psboot_blk::probe::probe;
use psboot_blk::root::{Disks, Sysfs};
use psboot_core::{disk, uki};
use psboot_plugin::{FromPlugin, Host, Item, ToPlugin};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Where file systems are mounted.
const TOP: &str = "/run/psboot-files";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Dir,
    Kernel,
    Uki,
    Entry,
    Other,
}

fn main() {
    psboot_core::set_name("psboot-files");
    let mut h = Host::new();
    let browse = Item {
        id: "browse".into(),
        place: "advanced".into(),
        title: "Browse files".into(),
        sub: "A kernel or an entry on any disk".into(),
        icon: "folder".into(),
        off: false,
    };
    h.send(&FromPlugin::Item(browse));
    let mut mounted = vec![];
    while let Some(m) = h.said() {
        if m == ToPlugin::Pick("browse".into()) {
            file_systems(&mut h, &mut mounted);
            h.send(&FromPlugin::Done);
        }
    }
    for at in mounted.iter().rev() {
        let c = CString::new(at.as_bytes()).unwrap();
        disk::umount(&c);
    }
}

fn file_systems(h: &mut Host, mounted: &mut Vec<String>) {
    let mut last = 0;
    loop {
        let found: Vec<(PathBuf, String, String)> = Sysfs
            .devices()
            .into_iter()
            .filter_map(|d| {
                let f = probe(&d)?;
                let name = d.file_name()?.to_string_lossy().into_owned();
                let title = if f.label.is_empty() { name } else { f.label };
                Some((d.clone(), title, format!("{}, {}", f.kind, d.display())))
            })
            .collect();
        if found.is_empty() {
            h.tell("No file systems found", "");
            return;
        }
        let items = found
            .iter()
            .map(|(_, t, s)| Item { title: t.clone(), sub: s.clone(), icon: "disk".into(), ..Default::default() })
            .collect();
        let Some(n) = h.choose("File systems", items, last) else { return };
        last = n;
        let (dev, title, _) = &found[n];
        let at = format!("{TOP}/{}", dev.file_name().unwrap_or_default().to_string_lossy());
        if !mounted.contains(&at) {
            fs::create_dir_all(&at).ok();
            if let Err(e) = disk::peek_at(dev, &at, true) {
                h.tell(&format!("Cannot mount {}", dev.display()), &e.to_string());
                continue;
            }
            mounted.push(at.clone());
        }
        let top = PathBuf::from(&at);
        folder(h, title, dev, &top, &top);
    }
}

fn kind(p: &Path) -> Kind {
    if p.is_dir() {
        return Kind::Dir;
    }
    let mut b = vec![0; 0x240];
    let n = File::open(p).and_then(|mut f| f.read(&mut b)).unwrap_or(0);
    b.truncate(n);
    let at = |i: usize, s: &[u8]| b.get(i..i + s.len()) == Some(s);
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    if at(0x202, b"HdrS") || at(0x38, b"ARM\x64") || (at(0, b"MZ") && at(4, b"zimg")) {
        return Kind::Kernel;
    }
    if at(0, b"MZ") && uki::info(p).is_ok() {
        return Kind::Uki;
    }
    if at(0, &[0x1f, 0x8b]) && (name.starts_with("vmlinu") || name.starts_with("Image")) {
        return Kind::Kernel;
    }
    if name.ends_with(".conf") && entry(p).is_some() {
        return Kind::Entry;
    }
    Kind::Other
}

fn size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{} KiB", n >> 10),
        n => format!("{n} bytes"),
    }
}

/// The folder `dir` on the file system mounted on `top`, until Esc.
fn folder(h: &mut Host, title: &str, dev: &Path, top: &Path, dir: &Path) {
    let mut last = 0;
    loop {
        let mut list: Vec<(PathBuf, Kind)> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .map(|p| (p.clone(), kind(&p)))
            .collect();
        list.sort_by_key(|(p, k)| (*k != Kind::Dir, p.file_name().map(|n| n.to_string_lossy().to_lowercase())));
        let shown = format!("/{}", dir.strip_prefix(top).unwrap_or(dir).display());
        if list.is_empty() {
            h.tell(&format!("{title}: {shown} is empty"), "");
            return;
        }
        let items = list
            .iter()
            .map(|(p, k)| {
                let len = || fs::metadata(p).map(|m| size(m.len())).unwrap_or_default();
                let (icon, sub) = match k {
                    Kind::Dir => ("folder", "Folder".to_string()),
                    Kind::Kernel => ("kernel", format!("Kernel, {}", len())),
                    Kind::Uki => ("kernel", format!("Unified kernel image, {}", len())),
                    Kind::Entry => ("file", "Boot entry".into()),
                    Kind::Other => ("file", len()),
                };
                let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                Item { title: name, sub, icon: icon.into(), ..Default::default() }
            })
            .collect();
        let Some(n) = h.choose(&format!("{title}: {shown}"), items, last.min(list.len() - 1)) else { return };
        last = n;
        let (p, k) = &list[n];
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let err = match k {
            Kind::Dir => {
                folder(h, title, dev, top, p);
                continue;
            }
            Kind::Kernel => kernel(h, &name, dev, p),
            Kind::Uki => {
                let given = uki::info(p).map(|i| i.cmdline).unwrap_or_default();
                arguments(h, &name, &given).map(|a| h.boot(&name, &path(p), "", &a, &path(dev)))
            }
            Kind::Entry => boot_entry(h, dev, top, p),
            Kind::Other => {
                h.tell(&name, "psboot boots kernels, unified kernel images and boot entries");
                None
            }
        };
        if let Some(e) = err {
            h.tell(&format!("Cannot boot {name}"), &e);
        }
    }
}

fn path(p: &Path) -> String {
    p.display().to_string()
}

/// The kernel arguments to boot with, starting as `given`; None for Esc.
fn arguments(h: &mut Host, name: &str, given: &str) -> Option<String> {
    h.ask(&format!("Kernel arguments for {name}"), "Esc goes back", given)
}

/// psboot's own console=, so that the kernel writes where psboot did.
fn consoles() -> String {
    let own = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    own.split_whitespace().filter(|a| a.starts_with("console=")).collect::<Vec<_>>().join(" ")
}

/// A kernel: an initrd from its folder, or none, then its arguments; the error, or None for Esc.
fn kernel(h: &mut Host, name: &str, dev: &Path, k: &Path) -> Option<String> {
    let dir = k.parent()?;
    let mut initrds: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            p.is_file() && p != k && (n.contains("initr") || n.ends_with(".img") || n.contains(".cpio"))
        })
        .collect();
    initrds.sort();
    let mut items: Vec<Item> = initrds
        .iter()
        .map(|p| Item {
            title: p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            sub: fs::metadata(p).map(|m| size(m.len())).unwrap_or_default(),
            icon: "file".into(),
            ..Default::default()
        })
        .collect();
    items.push(Item { title: "No initrd".into(), icon: "file".into(), ..Default::default() });
    let n = h.choose(&format!("Initrd for {name}"), items, 0)?;
    let initrd = initrds.get(n).map(|p| path(p)).unwrap_or_default();
    let args = arguments(h, name, &consoles())?;
    Some(h.boot(name, &path(k), &initrd, &args, &path(dev)))
}

/// A BLS type 1 entry's title, linux or efi, first initrd and options.
struct Entry {
    title: String,
    linux: String,
    initrd: String,
    options: String,
}

fn entry(p: &Path) -> Option<Entry> {
    let text = fs::read_to_string(p).ok()?;
    let mut e = Entry { title: String::new(), linux: String::new(), initrd: String::new(), options: String::new() };
    for l in text.lines() {
        let (k, v) = l.trim().split_once(char::is_whitespace).map_or((l.trim(), ""), |(k, v)| (k, v.trim()));
        match k {
            "title" => e.title = v.into(),
            "linux" | "efi" | "uki" => e.linux = v.into(),
            "initrd" if e.initrd.is_empty() => e.initrd = v.into(),
            "options" => e.options = [e.options.as_str(), v].join(" ").trim().into(),
            _ => {}
        }
    }
    (!e.linux.is_empty()).then_some(e)
}

/// A file an entry names: from the file system's top, or the folder its loader/ is in.
fn named(top: &Path, conf: &Path, f: &str) -> Option<PathBuf> {
    let rel = f.trim_start_matches('/');
    let base = conf.ancestors().nth(3).filter(|b| b.starts_with(top));
    [Some(top), base].into_iter().flatten().map(|b| b.join(rel)).find(|p| p.is_file())
}

fn boot_entry(h: &mut Host, dev: &Path, top: &Path, conf: &Path) -> Option<String> {
    let e = entry(conf)?;
    let title = if e.title.is_empty() { conf.file_stem()?.to_string_lossy().into_owned() } else { e.title.clone() };
    let Some(kernel) = named(top, conf, &e.linux) else { return Some(format!("{}: not found", e.linux)) };
    let initrd = match e.initrd.as_str() {
        "" => String::new(),
        i => match named(top, conf, i) {
            Some(p) => path(&p),
            None => return Some(format!("{i}: not found")),
        },
    };
    let given = if e.options.is_empty() && kind(&kernel) == Kind::Uki {
        uki::info(&kernel).map(|i| i.cmdline).unwrap_or_default()
    } else {
        e.options
    };
    let args = arguments(h, &title, &given)?;
    Some(h.boot(&title, &path(&kernel), &initrd, &args, &path(dev)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_and_kinds() {
        let dir = std::env::temp_dir().join(format!("psboot-files-{}", std::process::id()));
        let entries = dir.join("boot/loader/entries");
        fs::create_dir_all(&entries).unwrap();
        let mut bz = vec![0u8; 0x300];
        bz[0x202..0x206].copy_from_slice(b"HdrS");
        fs::write(dir.join("boot/vmlinuz-6"), &bz).unwrap();
        fs::write(dir.join("boot/initrd-6"), b"070701").unwrap();
        let conf = entries.join("a.conf");
        fs::write(&conf, "title A\nlinux /vmlinuz-6\ninitrd /initrd-6\noptions root=x\noptions quiet\n").unwrap();
        fs::write(entries.join("b.conf"), "timeout 3\n").unwrap();
        assert!(kind(&dir.join("boot")) == Kind::Dir);
        assert!(kind(&dir.join("boot/vmlinuz-6")) == Kind::Kernel);
        assert!(kind(&conf) == Kind::Entry);
        assert!(kind(&entries.join("b.conf")) == Kind::Other);
        let e = entry(&conf).unwrap();
        assert_eq!((e.title.as_str(), e.options.as_str()), ("A", "root=x quiet"));
        // /boot on the root: the entry's paths are below boot/.
        assert_eq!(named(&dir, &conf, &e.linux), Some(dir.join("boot/vmlinuz-6")));
        assert_eq!(size(3 << 20), "3.0 MiB");
        fs::remove_dir_all(dir).unwrap();
    }
}
