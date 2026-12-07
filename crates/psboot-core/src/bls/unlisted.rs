//! What a root without Boot Loader Specification entries boots: the Linux entries of its GRUB configuration,
//! else the kernels in its /boot that have an initrd beside them.
use super::version::vercmp;
use super::{Entry, NAME, Root, file_id, first};
use psboot_bootcfg::grub;
use std::fs;
use std::path::{Path, PathBuf};

/// Where GRUB's configuration is: in a root's /boot, or at the top of a /boot of its own.
const GRUB: [&str; 4] = ["boot/grub/grub.cfg", "boot/grub2/grub.cfg", "grub/grub.cfg", "grub2/grub.cfg"];
/// The most of one, and of an os-release, that is read.
const GRUB_MAX: u64 = 1 << 20;
const RELEASE_MAX: u64 = 64 << 10;

/// A kernel's file name starts with this; what follows, `-<version>` or nothing, is in its initrd's name
/// between one of these pairs.
const KERNEL: &str = "vmlinuz";
const INITRDS: [(&str, &str); 4] = [("initrd.img", ""), ("initramfs", ".img"), ("initrd", ""), ("initramfs", "")];

/// What their ids start with. `auto-` is for what a boot loader finds by itself: no entry file's name starts
/// with it, and systemd-boot's own are other words.
const ID: &str = "auto-linux-";

pub(super) fn entries(root: Root, uuid: &str, subvolume: Option<&str>) -> Vec<(PathBuf, Entry)> {
    let mut v = from_grub(root, uuid, subvolume);
    if v.is_empty() {
        v = kernels(root, uuid, subvolume);
    }
    name(&mut v);
    v
}

/// The entries of the first configuration that has any, in its order: those whose kernel and initrds are files
/// of this root, and whose `search` names no other file system (another system's, as os-prober lists them). One
/// that boots what an earlier one does is left out: the first entry is mostly one of the submenu's again.
fn from_grub(root: Root, uuid: &str, subvolume: Option<&str>) -> Vec<(PathBuf, Entry)> {
    let there = |p: &String| root.resolve_in(p, subvolume).is_some();
    for cfg in GRUB.iter().filter_map(|c| root.real(c)).filter(|c| c.is_file()) {
        let Ok(text) = crate::read_text(&cfg, GRUB_MAX) else { continue };
        let mut v: Vec<(PathBuf, Entry)> = vec![];
        for g in grub::entries(&text, &[], uuid) {
            let here = g.device.as_deref().is_none_or(|d| uuid.is_empty() || d.eq_ignore_ascii_case(uuid));
            if !here || !there(&g.kernel) || !g.initrd.iter().all(there) {
                continue;
            }
            let e = Entry {
                title: Some(g.title).filter(|t| !t.is_empty()),
                linux: g.kernel,
                initrd: g.initrd,
                options: vec![g.options],
                ..Default::default()
            };
            if !v.iter().any(|(_, o)| (&o.linux, &o.initrd, &o.options) == (&e.linux, &e.initrd, &e.options)) {
                v.push((cfg.clone(), e));
            }
        }
        if !v.is_empty() {
            return v;
        }
    }
    vec![]
}

/// The kernels in /boot with their initrds, the newest version first, to boot this file system as their root:
/// only it can be named, so a /boot of its own, which is no root, has none. A file two names lead to (`vmlinuz`,
/// a link to the newest) is one entry.
fn kernels(root: Root, uuid: &str, subvolume: Option<&str>) -> Vec<(PathBuf, Entry)> {
    let Some(dir) = root.real("boot").filter(|_| !uuid.is_empty()) else { return vec![] };
    let names: Vec<String> = fs::read_dir(&dir)
        .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    let file = |n: &str| root.real(Path::new("boot").join(n)).filter(|f| f.is_file());
    let mut found: Vec<(&str, PathBuf, String)> = names
        .iter()
        .filter_map(|n| {
            let rest = n.strip_prefix(KERNEL).filter(|r| r.is_empty() || r.starts_with('-'))?;
            let initrd = INITRDS.iter().map(|(a, b)| format!("{a}{rest}{b}")).find(|i| names.contains(i))?;
            Some((rest, file(n)?, file(&initrd).map(|_| initrd)?))
        })
        .collect();
    found.sort_by(|a, b| a.0.is_empty().cmp(&b.0.is_empty()).then_with(|| vercmp(b.0, a.0)));
    let os = os_name(root);
    let mut options = format!("root=UUID={uuid} ro");
    if let Some(s) = subvolume {
        options += &format!(" rootflags=subvol={}", s.trim_matches('/'));
    }
    let mut seen = vec![];
    found
        .into_iter()
        .filter(|(_, kernel, _)| match file_id(kernel) {
            Some(id) if !seen.contains(&id) => {
                seen.push(id);
                true
            }
            _ => false,
        })
        .map(|(rest, _, initrd)| {
            let version = rest.strip_prefix('-').map(String::from);
            let e = Entry {
                title: Some(version.as_ref().map_or_else(|| os.clone(), |v| format!("{os} ({v})"))),
                version,
                linux: format!("/boot/{KERNEL}{rest}"),
                initrd: vec![format!("/boot/{initrd}")],
                options: vec![options.clone()],
                ..Default::default()
            };
            (dir.clone(), e)
        })
        .collect()
}

/// The root's name for itself, as a UKI's is read; "Linux" when it has no os-release (a /boot).
fn os_name(root: Root) -> String {
    let rel = ["etc/os-release", "usr/lib/os-release"]
        .iter()
        .find_map(|f| crate::read_text(root.real(f)?, RELEASE_MAX).ok())
        .unwrap_or_default();
    first(&rel, &NAME).unwrap_or("Linux").to_string()
}

/// Their ids: [`ID`] and the kernel's file name, lowercase; from the second entry of a kernel on, `@<n>` after
/// it.
fn name(v: &mut [(PathBuf, Entry)]) {
    let mut seen: Vec<String> = vec![];
    for (_, e) in v {
        let kernel = e.linux.rsplit('/').next().unwrap_or_default().to_lowercase();
        let n = seen.iter().filter(|s| **s == kernel).count() + 1;
        e.id = Some(if n == 1 { format!("{ID}{kernel}") } else { format!("{ID}{kernel}@{n}") });
        seen.push(kernel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bls::{loader_id, options};

    fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("psboot-unlisted-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for (f, text) in files {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), text).unwrap();
        }
        d
    }

    const CFG: &str = "menuentry 'Debian GNU/Linux' {
\tsearch --no-floppy --fs-uuid --set=root AAAA
\tlinux /boot/vmlinuz-6.1.0-18-amd64 root=UUID=aaaa ro quiet
\tinitrd /boot/initrd.img-6.1.0-18-amd64
}
submenu 'Advanced options' {
\tmenuentry 'Debian GNU/Linux, with Linux 6.1.0-18-amd64' {
\t\tlinux /boot/vmlinuz-6.1.0-18-amd64 root=UUID=aaaa ro quiet
\t\tinitrd /boot/initrd.img-6.1.0-18-amd64
\t}
\tmenuentry 'Debian GNU/Linux, with Linux 6.1.0-18-amd64 (recovery mode)' {
\t\tlinux /boot/vmlinuz-6.1.0-18-amd64 root=UUID=aaaa ro single
\t\tinitrd /boot/initrd.img-6.1.0-18-amd64
\t}
\tmenuentry 'Debian GNU/Linux, with Linux 6.1.0-17-amd64' {
\t\tlinux /boot/vmlinuz-6.1.0-17-amd64 root=UUID=aaaa ro quiet
\t\tinitrd /boot/initrd.img-6.1.0-17-amd64
\t}
}
menuentry 'Ubuntu (on /dev/sda5)' {
\tsearch --no-floppy --fs-uuid --set=root bbbb
\tlinux /boot/vmlinuz-6.1.0-18-amd64 root=UUID=bbbb ro
\tinitrd /boot/initrd.img-6.1.0-18-amd64
}
menuentry 'Gone' {
\tlinux /boot/vmlinuz-5.10 root=UUID=aaaa ro
}
menuentry 'Out' {
\tlinux /boot/../../etc/passwd
}
";

    #[test]
    fn a_grub_configuration() {
        let d = tree(
            "grub",
            &[
                ("boot/grub/grub.cfg", CFG),
                ("boot/vmlinuz-6.1.0-18-amd64", "K18"),
                ("boot/initrd.img-6.1.0-18-amd64", "I18"),
                ("boot/vmlinuz-6.1.0-17-amd64", "K17"),
            ],
        );
        let root = Root(&d);
        let v = entries(root, "aaaa", None);
        let got: Vec<_> = v.iter().map(|(p, e)| (loader_id(p, e), e.title.clone().unwrap(), options(e))).collect();
        // The submenu's copy of the first, another system's, and those whose files are not there: left out.
        assert_eq!(
            got,
            [
                (
                    "auto-linux-vmlinuz-6.1.0-18-amd64".to_string(),
                    "Debian GNU/Linux".to_string(),
                    vec!["root=UUID=aaaa".to_string(), "ro".into(), "quiet".into()]
                ),
                (
                    "auto-linux-vmlinuz-6.1.0-18-amd64@2".into(),
                    "Debian GNU/Linux, with Linux 6.1.0-18-amd64 (recovery mode)".into(),
                    vec!["root=UUID=aaaa".into(), "ro".into(), "single".into()]
                ),
            ]
        );
        let (conf, e) = &v[0];
        assert_eq!((conf, root.entry_id(conf, e)), (&d.join("boot/grub/grub.cfg"), loader_id(conf, e)));
        let (kernel, initrd) = root.boot_files(conf, e, &d.join("scratch")).unwrap();
        assert_eq!((kernel, initrd), (d.join("boot/vmlinuz-6.1.0-18-amd64"), d.join("boot/initrd.img-6.1.0-18-amd64")));
        // A file system without a UUID (psboot knows none): the entries' own files decide.
        assert_eq!(entries(root, "", None).len(), 3);
        // Entries that name their files from btrfs' top level, on a root in the subvolume @.
        fs::write(d.join("boot/grub/grub.cfg"), CFG.replace(" /boot/", " /@/boot/")).unwrap();
        assert_eq!(entries(root, "aaaa", Some("/@")).len(), 2);
        // Not in that subvolume, they name no file of the root: its kernels, then.
        let titles: Vec<_> = entries(root, "aaaa", None).into_iter().filter_map(|(_, e)| e.title).collect();
        assert_eq!(titles, ["Linux (6.1.0-18-amd64)"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn kernels_beside_their_initrds() {
        let d = tree(
            "kernels",
            &[
                ("etc/os-release", "NAME=Arch\nPRETTY_NAME=\"Arch Linux\"\n"),
                ("boot/vmlinuz-6.8.0-31-generic", "K31"),
                ("boot/initrd.img-6.8.0-31-generic", "I31"),
                ("boot/vmlinuz-6.8.0-9-generic", "K9"),
                ("boot/initramfs-6.8.0-9-generic.img", "I9"),
                ("boot/vmlinuz-linux", "KL"),
                ("boot/initramfs-linux.img", "IL"),
                ("boot/initramfs-linux-fallback.img", "IF"),
                ("boot/vmlinuz-6.9.0-rc1", "no initrd"),
                ("boot/vmlinuz.old", "old"),
                ("boot/initrd.img.old", "old"),
                ("boot/initrd.img", "I31"),
                ("vmlinuz-7.0", "at the top"),
                ("initrd.img-7.0", "at the top"),
            ],
        );
        std::os::unix::fs::symlink("vmlinuz-6.8.0-31-generic", d.join("boot/vmlinuz")).unwrap();
        let root = Root(&d);
        let v = entries(root, "1234-ABCD", Some("/@"));
        let got: Vec<_> =
            v.iter().map(|(p, e)| (loader_id(p, e), e.title.clone().unwrap(), e.initrd[0].clone())).collect();
        assert_eq!(
            got,
            [
                (
                    "auto-linux-vmlinuz-6.8.0-31-generic",
                    "Arch Linux (6.8.0-31-generic)",
                    "/boot/initrd.img-6.8.0-31-generic"
                ),
                (
                    "auto-linux-vmlinuz-6.8.0-9-generic",
                    "Arch Linux (6.8.0-9-generic)",
                    "/boot/initramfs-6.8.0-9-generic.img"
                ),
                ("auto-linux-vmlinuz-linux", "Arch Linux (linux)", "/boot/initramfs-linux.img"),
            ]
            .map(|(i, t, r)| (i.to_string(), t.to_string(), r.to_string()))
        );
        assert_eq!(options(&v[0].1), ["root=UUID=1234-ABCD", "ro", "rootflags=subvol=@"]);
        assert_eq!((v[0].0.as_path(), v[0].1.version.as_deref()), (d.join("boot").as_path(), Some("6.8.0-31-generic")));
        assert!(root.boot_files(&v[0].0, &v[0].1, &d.join("scratch")).is_ok());
        // The root cannot be named: nothing.
        assert!(entries(root, "", None).is_empty());
        // The link alone, and a root without an os-release.
        for f in ["etc/os-release", "boot/vmlinuz-linux", "boot/vmlinuz-6.8.0-9-generic"] {
            fs::remove_file(d.join(f)).unwrap();
        }
        fs::rename(d.join("boot/vmlinuz-6.8.0-31-generic"), d.join("boot/kernel")).unwrap();
        fs::remove_file(d.join("boot/vmlinuz")).unwrap();
        std::os::unix::fs::symlink("kernel", d.join("boot/vmlinuz")).unwrap();
        let v = entries(root, "u", None);
        let got: Vec<_> = v.iter().map(|(p, e)| (loader_id(p, e), e.title.clone().unwrap(), options(e))).collect();
        assert_eq!(
            got,
            [("auto-linux-vmlinuz".to_string(), "Linux".to_string(), vec!["root=UUID=u".to_string(), "ro".into()])]
        );
        fs::remove_dir_all(d).unwrap();
    }
}
