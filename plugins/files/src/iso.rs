//! ISO images, booted from the file by their own menu plus the argument that tells the initrd where the image is;
//! a disk an image was written to boots by its own menus.
use super::*;
use psboot_bootcfg::{grub, syslinux};
use psboot_plugin::Disk;

/// The menus looked for, in this order; loopback.cfg only in a file, as it is meant for one.
const LOOPBACK: &str = "boot/grub/loopback.cfg";
const GRUB: [&str; 3] = ["boot/grub/grub.cfg", "boot/grub2/grub.cfg", "EFI/BOOT/grub.cfg"];
const SYSLINUX: [&str; 4] =
    ["isolinux/isolinux.cfg", "boot/isolinux/isolinux.cfg", "syslinux/syslinux.cfg", "boot/syslinux/syslinux.cfg"];

/// Initrds that find their image in a file: the arguments that say they are the one, and the one that names the
/// file (`{iso}`, and the file system's `{uuid}`).
const INITRDS: [(&[&str], &str); 3] = [
    // dracut (Fedora's), casper (Ubuntu's).
    (&["root=live:", "boot=casper"], "iso-scan/filename={iso}"),
    // live-boot (Debian's).
    (&["boot=live"], "findiso={iso}"),
    (&["archisobasedir="], "img_dev=UUID={uuid} img_loop={iso}"),
];

pub struct Entry {
    pub title: String,
    pub kernel: String,
    pub initrd: Vec<String>,
    pub options: String,
}

pub fn is_iso(p: &str) -> bool {
    name(p).to_lowercase().ends_with(".iso") && head(p, 0x8006).get(0x8001..0x8006) == Some(b"CD001")
}

/// Every .iso on the disks, three folders deep at most, and the disks ISO images were written to, to boot one.
pub fn images() {
    host::busy("Looking for ISO images");
    // The image's path, empty for a disk.
    let mut found: Vec<(Disk, String, String)> = vec![];
    let mut uuids = vec![];
    // Loop devices are psboot's own, the images mounted.
    for d in host::disks().into_iter().filter(|d| !d.dev.starts_with("/dev/loop")) {
        let iso = d.kind == "iso9660";
        // A hybrid image's first partition is the whole disk again.
        if iso && !d.uuid.is_empty() {
            if uuids.contains(&d.uuid) {
                continue;
            }
            uuids.push(d.uuid.clone());
        }
        let Ok(top) = host::mount(&d.dev) else { continue };
        if iso {
            found.push((d, top, String::new()));
            continue;
        }
        let mut at = vec![];
        find(&top, 0, &mut at);
        found.extend(at.into_iter().map(|p| (d.clone(), top.clone(), p)));
    }
    if found.is_empty() {
        host::tell("No ISO images found", "psboot looks for .iso files up to three folders deep");
        return;
    }
    let mut last = 0;
    loop {
        let items = found
            .iter()
            .map(|(d, top, p)| {
                let on = if d.label.is_empty() { name(&d.dev) } else { &d.label };
                if p.is_empty() {
                    let sub = format!("ISO image written to {}", d.dev);
                    return Item { title: on.into(), sub, icon: "disk".into(), ..Default::default() };
                }
                let at = parent(p.strip_prefix(top.as_str()).unwrap_or(p));
                let sub = format!("{on}:{}/, {}", at, size(size_of(p)));
                Item { title: name(p).into(), sub, icon: "disk".into(), ..Default::default() }
            })
            .collect();
        let Some(n) = host::choose("ISO images", items, last) else { return };
        last = n;
        let (d, top, p) = &found[n];
        if let Some(e) = boot(d, top, p) {
            host::tell(&format!("Cannot boot {}", if p.is_empty() { &d.dev } else { name(p) }), &e);
        }
    }
}

fn find(dir: &str, depth: u32, out: &mut Vec<String>) {
    for n in list(dir).into_iter().filter(|n| !n.starts_with('.')) {
        let p = join(dir, &n);
        if is_dir(&p) {
            if depth < 3 {
                find(&p, depth + 1, out);
            }
        } else if is_iso(&p) {
            out.push(p);
        }
    }
    out.sort();
}

/// The image `iso` on `d`, mounted on `top` (`d` itself for an empty `iso`): its menu, then the arguments of the
/// entry picked; the error, or None for Esc. Without a menu psboot knows, its files to pick a kernel from.
pub fn boot(d: &Disk, top: &str, iso: &str) -> Option<String> {
    let (title, rel, mnt) = if iso.is_empty() {
        (if d.label.is_empty() { name(&d.dev) } else { &d.label }, String::new(), top.to_string())
    } else {
        let rel = format!("/{}", iso.strip_prefix(top).unwrap_or(iso).trim_start_matches('/'));
        match host::mount(iso) {
            Ok(m) => (name(iso), rel, m),
            Err(e) => return Some(e),
        }
    };
    let list = entries(&mnt, &rel, &d.uuid);
    let fw = !rel.is_empty() && firmware::can(&mnt);
    let setup = !rel.is_empty() && firmware::windows_setup(&mnt);
    if list.is_empty() && !fw && !setup {
        folder(title, d, &mnt, &mnt);
        return None;
    }
    let file = |p: &str| inside(&mnt, &join(&mnt, p.trim_start_matches('/'))).filter(|p| is_file(p));
    // An entry that names the image's path, which a kernel argument cannot carry: see [`SPACED`].
    let cut = |e: &Entry| spaced(&rel) && e.options.contains(rel.as_str());
    let mut last = 0;
    loop {
        let mut items: Vec<Item> = list
            .iter()
            .map(|e| Item {
                title: e.title.clone(),
                sub: if cut(e) { SPACED.into() } else { e.kernel.clone() },
                icon: "kernel".into(),
                off: cut(e),
                ..Default::default()
            })
            .collect();
        let extras = [
            (setup, "Install Windows", "Windows Setup, after a restart", "windows"),
            (fw, "Start with the firmware", "Its own boot loader, after a restart", "disk"),
            (list.is_empty(), "Browse files", "", "folder"),
        ];
        let extras: Vec<_> = extras.into_iter().filter(|e| e.0).collect();
        for &(_, title, sub, icon) in &extras {
            items.push(Item { title: title.into(), sub: sub.into(), icon: icon.into(), ..Default::default() });
        }
        let n = host::choose(title, items, last)?;
        last = n;
        if n >= list.len() {
            return match extras[n - list.len()].1 {
                "Install Windows" if host::open(iso) => None,
                "Install Windows" => Some("installing Windows needs psboot's windows plugin".into()),
                "Start with the firmware" => Some(firmware::boot(d, iso, &mnt)),
                _ => {
                    folder(title, d, &mnt, &mnt);
                    None
                }
            };
        }
        let e = &list[n];
        if cut(e) {
            host::tell(&format!("Cannot boot {}", e.title), &format!("{rel}: {SPACED}"));
            continue;
        }
        let files: Vec<String> = core::iter::once(&e.kernel).chain(&e.initrd).map_while(|f| file(f)).collect();
        if let Some(f) = core::iter::once(&e.kernel).chain(&e.initrd).nth(files.len()) {
            return Some(format!("{f}: not in the image"));
        }
        let mut options = e.options.clone();
        if !options.split_whitespace().any(|a| a.starts_with("console=")) {
            options = format!("{options} {}", host::consoles().join(" ")).trim().into();
        }
        let Some(args) = arguments(&e.title, &options) else { continue };
        return Some(host::boot(&e.title, &files[0], &files[1..].join("\n"), &args, &d.dev));
    }
}

/// Why an entry is refused when the image's path has spaces or quotes: initrds split the command line at spaces.
const SPACED: &str = "Its path has a space or a quote, which a kernel argument cannot carry: rename the file";

fn spaced(p: &str) -> bool {
    p.contains(|c: char| c.is_whitespace() || c == '"' || c.is_control())
}

/// The image's Linux entries, from the first of its menus that has some; `iso` is empty for a disk it was written to.
pub fn entries(mnt: &str, iso: &str, uuid: &str) -> Vec<Entry> {
    let vars = [("iso_path", iso)];
    let read = |c: &str| text(&inside(mnt, &join(mnt, c.trim_start_matches('/')))?);
    let from = |e: grub::Entry| Entry { title: e.title, kernel: e.kernel, initrd: e.initrd, options: e.options };
    if let Some(t) = read(LOOPBACK).filter(|_| !iso.is_empty()) {
        let l = grub::entries(&t, &vars, uuid);
        if !l.is_empty() {
            return l.into_iter().map(from).collect();
        }
    }
    for c in GRUB {
        let l = read(c).map(|t| grub::entries(&t, &vars, uuid)).unwrap_or_default();
        if !l.is_empty() {
            return l.into_iter().map(from).map(|e| Entry { options: with_iso(&e.options, iso, uuid), ..e }).collect();
        }
    }
    for c in SYSLINUX {
        let dir = parent(c);
        let Some(t) = read(c) else { continue };
        let l = syslinux::entries(&t, &mut |f| read(&at(dir, f)));
        if !l.is_empty() {
            let entry = |e: syslinux::Entry| Entry {
                title: e.title,
                kernel: at(dir, &e.kernel),
                initrd: e.initrd.iter().map(|i| at(dir, i)).collect(),
                options: with_iso(&e.append, iso, uuid),
            };
            return l.into_iter().map(entry).collect();
        }
    }
    vec![]
}

/// A path ISOLINUX takes from the folder `dir` it is in.
fn at(dir: &str, p: &str) -> String {
    if p.starts_with('/') { p.into() } else { format!("/{}", join(dir, p).trim_start_matches('/')) }
}

/// `options` with what tells an initrd of [`INITRDS`] where the image is, before casper's `---`.
pub fn with_iso(options: &str, iso: &str, uuid: &str) -> String {
    let has = |k: &str| options.split_whitespace().any(|a| a.starts_with(k));
    let Some((_, add)) = INITRDS.iter().find(|(detect, _)| detect.iter().any(|d| has(d))) else {
        return options.into();
    };
    if iso.is_empty() || has(add.split('=').next().unwrap_or_default()) {
        return options.into();
    }
    let add = add.replace("{uuid}", uuid).replace("{iso}", iso);
    match options.split_once(" ---") {
        Some((a, b)) => format!("{a} {add} ---{b}"),
        None => format!("{options} {add}").trim().into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_the_image_is() {
        assert!(spaced("/My ISOs/f.iso") && spaced("/a\"b.iso") && !spaced("/isos/f-1_2.iso"));
        assert_eq!(
            with_iso("root=live:CDLABEL=Fedora rd.live.image quiet", "/i/f.iso", "u"),
            "root=live:CDLABEL=Fedora rd.live.image quiet iso-scan/filename=/i/f.iso"
        );
        assert_eq!(
            with_iso("boot=casper quiet --- splash", "/u.iso", "u"),
            "boot=casper quiet iso-scan/filename=/u.iso --- splash"
        );
        assert_eq!(with_iso("boot=live components", "/d.iso", "u"), "boot=live components findiso=/d.iso");
        assert_eq!(
            with_iso("archisobasedir=arch", "/a.iso", "AB-CD"),
            "archisobasedir=arch img_dev=UUID=AB-CD img_loop=/a.iso"
        );
        assert_eq!(with_iso("boot=live findiso=/x.iso", "/d.iso", "u"), "boot=live findiso=/x.iso");
        assert_eq!(with_iso("quiet", "/d.iso", "u"), "quiet");
    }

    #[test]
    fn menus() {
        let dir = std::env::temp_dir().join(format!("psboot-iso-{}", std::process::id()));
        let d = dir.to_str().unwrap();
        std::fs::create_dir_all(dir.join("isolinux")).unwrap();
        std::fs::write(dir.join("isolinux/isolinux.cfg"), "include live.cfg\n").unwrap();
        std::fs::write(
            dir.join("isolinux/live.cfg"),
            "label live\n kernel vmlinuz\n append initrd=/live/initrd.img boot=live\n",
        )
        .unwrap();
        let e = entries(d, "/isos/d.iso", "u");
        assert_eq!((e[0].kernel.as_str(), e[0].initrd[0].as_str()), ("/isolinux/vmlinuz", "/live/initrd.img"));
        assert_eq!(e[0].options, "boot=live findiso=/isos/d.iso");
        std::fs::create_dir_all(dir.join("boot/grub")).unwrap();
        std::fs::write(
            dir.join("boot/grub/loopback.cfg"),
            "menuentry L {\n linux /k iso-scan/filename=${iso_path}\n}\n",
        )
        .unwrap();
        assert_eq!(entries(d, "/isos/d.iso", "u")[0].options, "iso-scan/filename=/isos/d.iso");
        // Written to a disk: no loopback.cfg, nothing added.
        assert_eq!(entries(d, "", "u")[0].options, "boot=live");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
