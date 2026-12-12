//! Plugins: `.psb` cpio archives (zstd or not) in psboot's own directories, unpacked into its root. Under Secure
//! Boot an unsigned one may only bring modules, features and themes.
use psboot_core::{SHARE, cpio, kexec, log};
use psboot_sig as sig;
use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A file here names a feature a plugin turns on and lists modules to load that no device asks for.
const FEATURES: &str = "etc/psboot/features";
const MODULES: [&str; 2] = ["lib/modules", "usr/lib/modules"];
// The most bytes taken of each kind of file from psboot's directories.
const PAD_MAX: u64 = 16 << 10;
const THEME_NAME_MAX: u64 = 64 << 10;
const CONNECTIONS_MAX: u64 = 1 << 20;
const THEME_FILE_MAX: u64 = 16 << 20;

/// The archives unpacked so far, by file name.
static DONE: Mutex<Vec<String>> = Mutex::new(vec![]);

/// Unpacks the plugins in `dirs`, psboot's own, into `/`, but those with modules for another kernel; returns
/// the ones that were new. Themes, icon packs, pad profiles, the theme's name and connection.json there are
/// copied to where psboot looks for them, the first directory's winning.
pub fn load(dirs: &[PathBuf]) -> Vec<String> {
    load_into(dirs, Path::new("/"), &kernel())
}

fn kernel() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string()
}

/// The directories in `dir`, or its `.psb` files, in name order; none of them a link, nor `dir`.
fn list(dir: &Path, dirs: bool) -> Vec<PathBuf> {
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return vec![];
    }
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| if dirs { t.is_dir() } else { t.is_file() }))
        .map(|e| e.path())
        .filter(|p| dirs || p.extension().is_some_and(|e| e == "psb"))
        .collect();
    v.sort();
    v
}

fn load_into(dirs: &[PathBuf], root: &Path, kver: &str) -> Vec<String> {
    // A directory's own, then those of the directories in it, no deeper.
    let below = |d: &PathBuf| [d.clone()].into_iter().chain(list(d, true));
    let files: Vec<PathBuf> = dirs.iter().flat_map(below).flat_map(|d| list(&d, false)).collect();
    for dir in dirs {
        for d in ["themes", "icons"] {
            for from in list(&dir.join(d), true) {
                let name = from.file_name().unwrap_or_default();
                let to = root.join(SHARE).join(d).join(name);
                if !to.exists() && copy(&from, &to, &mut psboot_core::room()).is_ok() {
                    log!("{d}: {}", name.to_string_lossy());
                }
            }
        }
        // Game pads' profiles, a file each.
        let pads = dir.join("pads");
        let plain = fs::symlink_metadata(&pads).is_ok_and(|m| m.is_dir());
        for e in fs::read_dir(pads).into_iter().flatten().flatten().filter(|_| plain) {
            let to = root.join(SHARE).join("pads").join(e.file_name());
            if !to.exists()
                && let Ok(b) = psboot_core::read_file(e.path(), PAD_MAX)
                && fs::create_dir_all(root.join(SHARE).join("pads")).is_ok()
            {
                let _ = fs::write(to, b);
            }
        }
        // The theme's name, and Bluetooth pairings.
        for (f, cap) in [("theme", THEME_NAME_MAX), ("connection.json", CONNECTIONS_MAX)] {
            let to = root.join("etc/psboot").join(f);
            if !to.exists()
                && let Ok(b) = psboot_core::read_file(dir.join(f), cap)
                && fs::create_dir_all(root.join("etc/psboot")).is_ok()
            {
                let _ = fs::write(to, b);
            }
        }
    }
    let mut new = vec![];
    for f in files {
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if DONE.lock().unwrap().contains(&name) {
            continue;
        }
        match unpack(&f, root, kver) {
            Ok(()) => {
                log!("plugin {name}");
                DONE.lock().unwrap().push(name.clone());
                new.push(name);
            }
            Err(e) => log!("plugin {name} left out: {e}"),
        }
    }
    new
}

fn unpack(f: &Path, root: &Path, kver: &str) -> io::Result<()> {
    let b = psboot_core::read_file(f, psboot_core::room())?;
    let (b, s) = sig::split(&b);
    let locked = kexec::locked_down();
    if let (true, Some(s)) = (locked, s) {
        sig::verify(b, s).map_err(|e| io::Error::other(format!("its signature: {e}")))?;
    }
    let zstd = b.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
    let b = if zstd { Cow::Owned(psboot_core::unzstd(b, psboot_core::room())?) } else { Cow::Borrowed(b) };
    if !b.starts_with(b"070701") {
        return Err(io::Error::other("not a cpio archive"));
    }
    let entries = cpio::read(&b)?;
    if let Some(k) = other_kernel(&entries, kver) {
        return Err(io::Error::other(format!("its modules are for {k}, this kernel is {kver}")));
    }
    // Under Secure Boot, only what a Secure Boot key signed or the kernel checks.
    if locked && s.is_none() {
        if !entries.iter().all(data) {
            return Err(io::Error::other("under Secure Boot an unsigned one has only modules and themes"));
        }
        // A link there before, a signed plugin's say, would take its files elsewhere.
        return cpio::unpack_without_links(&entries, root).map(|_| ());
    }
    cpio::unpack(&entries, root).map(|_| ())
}

/// The kernel that the first of `entries` with modules for another kernel than `kver` has them for.
fn other_kernel<'a>(entries: &[cpio::Entry<'a>], kver: &str) -> Option<&'a str> {
    entries.iter().find_map(|e| {
        let p = Path::new(e.name.trim_start_matches('/'));
        let k = MODULES.iter().find_map(|d| p.strip_prefix(d).ok())?.components().next()?;
        k.as_os_str().to_str().filter(|&k| k != kver)
    })
}

/// Directories, and files the kernel checks (modules) or that are no code (not firmware, which runs on the
/// devices); no keymap: it makes what is typed for a passphrase.
fn data(e: &cpio::Entry) -> bool {
    let n = Path::new(e.name.trim_start_matches('/'));
    let below = |d: &&str| n.strip_prefix(d).is_ok_and(|r| r.components().next().is_some());
    let root = Path::new("/");
    let keymap = cpio::under(root, e.name).is_some_and(|p| p.starts_with(root.join(SHARE).join("keymaps")));
    e.mode & 0o170000 == cpio::DIR
        || (e.mode & 0o170000 == cpio::FILE && MODULES.iter().chain(&[FEATURES, SHARE]).any(below) && !keymap)
}

/// Files and directories, no links, none over 16 MB, `room` bytes in all.
fn copy(from: &Path, to: &Path, room: &mut u64) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)?.flatten() {
        let (t, dst) = (e.file_type()?, to.join(e.file_name()));
        if t.is_dir() {
            copy(&e.path(), &dst, room)?;
        } else if t.is_file() && e.metadata()?.len() <= THEME_FILE_MAX {
            *room = room.checked_sub(fs::copy(e.path(), dst)?).ok_or_else(|| io::Error::other("too large"))?;
        }
    }
    Ok(())
}

/// Whether the initramfs or a plugin has the feature.
pub fn has(feature: &str) -> bool {
    Path::new("/").join(FEATURES).join(feature).exists()
}

/// The modules the feature loads whatever the devices: words of its file, `#` to the line's end left out.
pub fn modules(feature: &str) -> Vec<String> {
    let text = fs::read_to_string(Path::new("/").join(FEATURES).join(feature)).unwrap_or_default();
    text.lines().flat_map(|l| l.split('#').next().unwrap_or_default().split_whitespace()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use psboot_core::cpio::{DIR as D, Entry, FILE};

    #[test]
    fn loads_once_and_for_its_kernel() {
        let dir = std::env::temp_dir().join(format!("psboot-psb-{}", std::process::id()));
        let (dirs, root) = ([dir.join("esp/EFI/psboot"), dir.join("esp/psboot")], dir.join("root"));
        let (top, second) = (&dirs[0], &dirs[1]);
        fs::create_dir_all(top.join("plugins/deeper")).unwrap();
        fs::create_dir_all(second.join("plugins")).unwrap();
        let ko = b"\x7fELF";
        let net = cpio::write([
            Entry::new("etc/psboot/features", D | 0o755, &[]),
            Entry::new("etc/psboot/features/net", FILE | 0o644, b"af_packet # always\n"),
            Entry::new("lib/modules/6.1.0/kernel/r8169.ko", FILE | 0o644, ko),
        ])
        .unwrap();
        let z = ruzstd::encoding::compress_to_vec(&net[..], ruzstd::encoding::CompressionLevel::Fastest);
        fs::write(top.join("10-net.psb"), z).unwrap();
        let old = cpio::write([Entry::new("lib/modules/5.0.0/kernel/x.ko", FILE | 0o644, ko)]).unwrap();
        fs::write(top.join("20-old.psb"), old).unwrap();
        fs::write(top.join("README"), "not a plugin").unwrap();
        fs::write(top.join("30-junk.psb"), "not one either").unwrap();
        // One directory down and no deeper, through no link, a name once.
        for to in ["plugins/40-below.psb", "plugins/deeper/50-deeper.psb", "../../psboot/plugins/10-net.psb"] {
            fs::copy(top.join("10-net.psb"), top.join(to)).unwrap();
        }
        fs::copy(top.join("10-net.psb"), second.join("60-second.psb")).unwrap();
        std::os::unix::fs::symlink("plugins/deeper", top.join("linked")).unwrap();
        std::os::unix::fs::symlink("plugins/40-below.psb", top.join("70-linked.psb")).unwrap();
        fs::create_dir_all(top.join("themes/dark/icons")).unwrap();
        fs::write(top.join("themes/dark/icons/fedora.svg"), "<svg/>").unwrap();
        fs::write(top.join("theme"), "dark\n").unwrap();
        fs::create_dir_all(top.join("pads")).unwrap();
        fs::write(top.join("pads/mine"), "id *\nsouth A\n").unwrap();
        std::os::unix::fs::symlink("/dev/zero", top.join("pads/zero")).unwrap();
        // Links into psboot's own root: a tree to copy, a file without an end.
        std::os::unix::fs::symlink("/", top.join("themes/all")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", top.join("connection.json")).unwrap();
        for t in ["dark", "light"] {
            fs::create_dir_all(second.join("themes").join(t)).unwrap();
            fs::write(second.join("themes").join(t).join("theme.toml"), "").unwrap();
        }
        fs::write(second.join("theme"), "light\n").unwrap();
        fs::write(second.join("connection.json"), "{}").unwrap();
        assert_eq!(load_into(&dirs, &root, "6.1.0"), ["10-net.psb", "40-below.psb", "60-second.psb"]);
        assert_eq!(fs::read(root.join("lib/modules/6.1.0/kernel/r8169.ko")).unwrap(), ko);
        assert!(!root.join("lib/modules/5.0.0").exists());
        assert!(root.join(SHARE).join("themes/dark/icons/fedora.svg").exists());
        // The first directory with a theme of that name, a theme's name or pairings.
        assert!(!root.join(SHARE).join("themes/dark/theme.toml").exists());
        assert!(root.join(SHARE).join("themes/light/theme.toml").exists());
        assert_eq!(fs::read_to_string(root.join("etc/psboot/theme")).unwrap(), "dark\n");
        assert_eq!(fs::read_to_string(root.join(SHARE).join("pads/mine")).unwrap(), "id *\nsouth A\n");
        assert!(!root.join(SHARE).join("pads/zero").exists());
        assert_eq!(fs::read_to_string(root.join("etc/psboot/connection.json")).unwrap(), "{}");
        assert!(load_into(&dirs, &root, "6.1.0").is_empty());
        assert!(!root.join(SHARE).join("themes/all").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unsigned_data() {
        let f = |name| Entry::new(name, FILE | 0o644, b"");
        for (name, ok) in [
            ("lib/modules/6.1.0/kernel/x.ko", true),
            ("usr/share/psboot/themes/dark/theme.toml", true),
            ("usr/share/psboot/pads/mine", true),
            ("usr/share/psboot/keymaps/de", false),
            ("/usr/share/psboot//./keymaps/de", false),
            ("usr/lib/psboot/plugins/x.so", false),
            ("usr/lib/modules/6.1.0/kernel/x.ko", true),
            ("etc/psboot/features/net", true),
            ("usr/share/psboot-x/run", false),
            ("etc/psboot/features.d/x", false),
            ("lib/modules-x/x.ko", false),
            ("usr/share/psboot", false),
        ] {
            assert_eq!(data(&f(name)), ok, "{name}");
        }
        assert!(data(&Entry::new("usr/share/psboot/keymaps", D | 0o755, &[])));
    }

    #[test]
    fn modules_for_another_kernel() {
        let f = |name| Entry::new(name, FILE | 0o644, b"");
        let other = |names: &[&'static str]| other_kernel(&names.iter().map(|&n| f(n)).collect::<Vec<_>>(), "6.1.0");
        assert_eq!(other(&["lib/modules/6.1.0/x.ko", "usr/lib/modules/6.1.0/y.ko"]), None);
        assert_eq!(other(&["lib/modules", "usr/lib/modules/", "lib/modules-x/5.0/x.ko"]), None);
        assert_eq!(other(&["usr/lib/modules/5.0.0/x.ko"]), Some("5.0.0"));
        assert_eq!(other(&["/lib/modules//./5.0.0/x.ko"]), Some("5.0.0"));
    }

    #[test]
    fn files_of_a_disk_are_small_and_regular() {
        let dir = std::env::temp_dir().join(format!("psboot-read-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let at = |n: &str| dir.join(n);
        fs::write(at("file"), "12345").unwrap();
        std::os::unix::fs::symlink("file", at("link")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", at("zero")).unwrap();
        let fifo = std::ffi::CString::new(at("fifo").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(psboot_core::read_text(at("file"), 5).unwrap(), "12345");
        for (n, cap) in [("file", 4), ("link", 5), ("zero", 5), ("fifo", 5), ("none", 5)] {
            assert!(psboot_core::read_file(at(n), cap).is_err(), "{n}");
        }
        // A kernel may be a link to one, not to a device or a FIFO.
        assert!(psboot_core::open_file(&at("link"), 0).is_ok());
        assert!(psboot_core::open_file(&at("zero"), 0).is_err() && psboot_core::open_file(&at("fifo"), 0).is_err());
        assert!(psboot_core::read_all(&[0u8; 9][..], 8).is_err() && psboot_core::read_all(&[0u8; 8][..], 8).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
