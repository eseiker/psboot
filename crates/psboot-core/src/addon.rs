//! Plugins (addons): `.psb` files, cpio archives (zstd or not), in `psboot/addons/` on a file system
//! psboot looks at (the ESP it came from, the PS5's FAT), unpacked into its
//! root, or put in the initramfs when it is made. One turns features
//! on: `etc/psboot/features/<name>` names one and lists modules to load that
//! no device asks for, `usr/lib/psboot/plugins/<name>.so` is code psboot loads (psboot_plugin); kernel modules,
//! firmware and other files come along. Under Secure Boot one that is not signed (sig) has only modules, firmware,
//! features and themes.
//! One made for another kernel is left out. Themes and icon packs in
//! `psboot/themes/` and `psboot/icons/`, the theme's name in
//! `psboot/theme` and pairings and networks in `psboot/connection.json` are
//! copied to where psboot looks for them, /etc/psboot.
use crate::{cpio, log, sig};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const DIR: &str = "psboot/addons";
const FEATURES: &str = "etc/psboot/features";
/// Where themes and icon packs are, from the initramfs, addons or file systems.
pub const SHARE: &str = "usr/share/psboot";

/// The archives unpacked so far, by file name.
static DONE: Mutex<Vec<String>> = Mutex::new(vec![]);

/// Unpacks the addons in `top`'s psboot/addons into `/`; returns the ones that were new.
pub fn load(top: &Path) -> Vec<String> {
    load_into(top, Path::new("/"), &kernel())
}

fn kernel() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string()
}

fn load_into(top: &Path, root: &Path, kver: &str) -> Vec<String> {
    let mut files: Vec<PathBuf> = fs::read_dir(top.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "psb"))
        .collect();
    files.sort();
    for d in ["themes", "icons"] {
        for e in fs::read_dir(top.join("psboot").join(d)).into_iter().flatten().flatten() {
            let to = root.join(SHARE).join(d).join(e.file_name());
            if e.path().is_dir() && !to.exists() && copy(&e.path(), &to).is_ok() {
                log!("{d}: {}", e.file_name().to_string_lossy());
            }
        }
    }
    // The theme's name, and Bluetooth pairings.
    for f in ["theme", "connection.json"] {
        let to = root.join("etc/psboot").join(f);
        if !to.exists() && fs::create_dir_all(root.join("etc/psboot")).is_ok() {
            let _ = fs::copy(top.join("psboot").join(f), to);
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
                log!("addon {name}");
                DONE.lock().unwrap().push(name.clone());
                new.push(name);
            }
            Err(e) => log!("addon {name} left out: {e}"),
        }
    }
    new
}

fn unpack(f: &Path, root: &Path, kver: &str) -> io::Result<()> {
    let b = fs::read(f)?;
    let (b, s) = sig::split(&b);
    let locked = crate::kexec::locked_down();
    if let (true, Some(s)) = (locked, s) {
        sig::verify(b, s).map_err(|e| io::Error::other(format!("its signature: {e}")))?;
    }
    let b = if b.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) { unzstd(b)? } else { b.to_vec() };
    if !b.starts_with(b"070701") {
        return Err(io::Error::other("not a cpio archive"));
    }
    let entries = cpio::read(&b)?;
    let other = entries.iter().find_map(|e| {
        let k = e.name.trim_start_matches('/').strip_prefix("lib/modules/")?.split('/').next()?;
        (!k.is_empty() && k != kver).then_some(k)
    });
    if let Some(k) = other {
        return Err(io::Error::other(format!("its modules are for {k}, this kernel is {kver}")));
    }
    // Under Secure Boot, only what a Secure Boot key signed or the kernel checks.
    if locked && s.is_none() && !entries.iter().all(data) {
        return Err(io::Error::other("under Secure Boot an unsigned one has only modules, firmware and themes"));
    }
    cpio::unpack(&entries, root).map(|_| ())
}

/// Directories, and files the kernel checks (modules) or that are no code.
fn data(e: &cpio::Entry) -> bool {
    let n = e.name.trim_start_matches('/');
    let under = ["lib/modules/", "lib/firmware/", "usr/lib/modules/", "usr/lib/firmware/", FEATURES, SHARE];
    e.mode & 0o170000 == cpio::DIR || (e.mode & 0o170000 == cpio::FILE && under.iter().any(|d| n.starts_with(d)))
}

/// Files and directories, no links, none over 16 MB.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)?.flatten() {
        let (t, dst) = (e.file_type()?, to.join(e.file_name()));
        if t.is_dir() {
            copy(&e.path(), &dst)?;
        } else if t.is_file() && e.metadata()?.len() <= 16 << 20 {
            fs::copy(e.path(), dst)?;
        }
    }
    Ok(())
}

/// Every frame, as zstd -T0 may write more than one.
fn unzstd(mut b: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = vec![];
    while !b.is_empty() {
        ruzstd::decoding::StreamingDecoder::new(&mut b).map_err(io::Error::other)?.read_to_end(&mut out)?;
    }
    Ok(out)
}

/// Whether the initramfs or an addon has the feature.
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
    use crate::cpio::{DIR as D, Entry, FILE};

    #[test]
    fn loads_once_and_for_its_kernel() {
        let dir = std::env::temp_dir().join(format!("psboot-addon-{}", std::process::id()));
        let (top, root) = (dir.join("esp"), dir.join("root"));
        fs::create_dir_all(top.join(DIR)).unwrap();
        let ko = b"\x7fELF";
        let net = cpio::write([
            Entry::new("etc/psboot/features", D | 0o755, &[]),
            Entry::new("etc/psboot/features/net", FILE | 0o644, b"af_packet # always\n"),
            Entry::new("lib/modules/6.1.0/kernel/r8169.ko", FILE | 0o644, ko),
        ]);
        let z = ruzstd::encoding::compress_to_vec(&net[..], ruzstd::encoding::CompressionLevel::Fastest);
        fs::write(top.join(DIR).join("10-net.psb"), z).unwrap();
        let old = cpio::write([Entry::new("lib/modules/5.0.0/kernel/x.ko", FILE | 0o644, ko)]);
        fs::write(top.join(DIR).join("20-old.psb"), old).unwrap();
        fs::write(top.join(DIR).join("README"), "not an addon").unwrap();
        fs::write(top.join(DIR).join("30-junk.psb"), "not one either").unwrap();
        fs::create_dir_all(top.join("psboot/themes/dark/icons")).unwrap();
        fs::write(top.join("psboot/themes/dark/icons/fedora.svg"), "<svg/>").unwrap();
        fs::write(top.join("psboot/theme"), "dark\n").unwrap();
        assert_eq!(load_into(&top, &root, "6.1.0"), ["10-net.psb"]);
        assert_eq!(fs::read(root.join("lib/modules/6.1.0/kernel/r8169.ko")).unwrap(), ko);
        assert!(!root.join("lib/modules/5.0.0").exists());
        assert!(root.join(SHARE).join("themes/dark/icons/fedora.svg").exists());
        assert_eq!(fs::read_to_string(root.join("etc/psboot/theme")).unwrap(), "dark\n");
        assert!(load_into(&top, &root, "6.1.0").is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
