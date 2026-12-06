//! What systemd-stub adds when it starts a UKI, which psboot does for the UKIs it boots itself: the
//! credentials and system and configuration extensions beside it, in an initrd of their own under /.extra,
//! and the kernel arguments the machine's SMBIOS OEM strings (type 11) hold.
use crate::cpio::{self, DIR, FILE};
use std::fs;
use std::path::{Path, PathBuf};

/// Where they go, and with which modes: systemd's cpio targets.
struct Target {
    dir: &'static str,
    dir_mode: u32,
    mode: u32,
}

const CREDENTIALS: Target = Target { dir: ".extra/credentials", dir_mode: 0o500, mode: 0o400 };
const GLOBAL_CREDENTIALS: Target = Target { dir: ".extra/global_credentials", dir_mode: 0o500, mode: 0o400 };
const SYSEXT: Target = Target { dir: ".extra/sysext", dir_mode: 0o555, mode: 0o444 };
const GLOBAL_SYSEXT: Target = Target { dir: ".extra/global_sysext", dir_mode: 0o555, mode: 0o444 };
const CONFEXT: Target = Target { dir: ".extra/confext", dir_mode: 0o555, mode: 0o444 };
const GLOBAL_CONFEXT: Target = Target { dir: ".extra/global_confext", dir_mode: 0o555, mode: 0o444 };

/// The archive of what is beside `uki`, as systemd-stub picks it up: from `<uki>.extra.d` (the boot counter
/// left out of the name) `*.cred`, `*.raw` but `*.confext.raw`, and `*.confext.raw`; from `loader/credentials`
/// and `loader/extensions` of its partition (where its EFI directory is) the global ones. Empty: none.
pub fn initrd(uki: &Path) -> Vec<u8> {
    let own = extra_dir(uki);
    let part =
        uki.ancestors().find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("EFI"))).and_then(Path::parent);
    let global = |d: &str| part.map(|p| p.join("loader").join(d));
    let sets: [(Option<PathBuf>, &str, Option<&str>, &Target); 6] = [
        (Some(own.clone()), ".cred", None, &CREDENTIALS),
        (global("credentials"), ".cred", None, &GLOBAL_CREDENTIALS),
        (Some(own.clone()), ".raw", Some(".confext.raw"), &SYSEXT),
        (global("extensions"), ".raw", Some(".confext.raw"), &GLOBAL_SYSEXT),
        (Some(own), ".confext.raw", None, &CONFEXT),
        (global("extensions"), ".confext.raw", None, &GLOBAL_CONFEXT),
    ];
    let mut files: Vec<(String, u32, Vec<u8>)> = vec![];
    let mut dirs: Vec<(&str, u32)> = vec![];
    for (dir, suffix, not, t) in sets {
        let found = dir.map(|d| picked(&d, suffix, not)).unwrap_or_default();
        if found.is_empty() {
            continue;
        }
        dirs.push((t.dir, t.dir_mode));
        for (name, data) in found {
            files.push((format!("{}/{name}", t.dir), t.mode, data));
        }
    }
    if files.is_empty() {
        return vec![];
    }
    let head = [cpio::Entry::new(".extra", DIR | 0o555, &[])];
    let dirs = dirs.into_iter().map(|(d, m)| cpio::Entry::new(d, DIR | m, &[]));
    let files = files.iter().map(|(n, m, d)| cpio::Entry::new(n, FILE | m, d));
    cpio::write(head.into_iter().chain(dirs).chain(files))
}

/// `<uki>.extra.d`, of the name without a boot counter (`+3-0`).
fn extra_dir(uki: &Path) -> PathBuf {
    let name = uki.file_name().unwrap_or_default().to_string_lossy();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
    let stem = stem.rsplit_once('+').filter(|(_, c)| counter(c)).map_or(stem, |(s, _)| s);
    let dot = if ext.is_empty() { "" } else { "." };
    uki.with_file_name(format!("{stem}{dot}{ext}.extra.d"))
}

/// A boot counter: `N` or `N-M`.
fn counter(c: &str) -> bool {
    let num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    c.split_once('-').map_or(num(c), |(a, b)| num(a) && num(b))
}

/// The files of `dir` named `*<suffix>` but not `*<not>`, by name, with their bytes.
fn picked(dir: &Path, suffix: &str, not: Option<&str>) -> Vec<(String, Vec<u8>)> {
    let Ok(d) = fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<_> = d
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok().map(|n| (n, e.path())))
        .filter(|(n, p)| {
            let lower = n.to_ascii_lowercase();
            lower.ends_with(suffix) && not.is_none_or(|x| !lower.ends_with(x)) && p.is_file()
        })
        .filter_map(|(n, p)| Some((n, crate::read_file(&p, crate::room()).ok()?)))
        .collect();
    v.sort();
    v
}

/// The machine's SMBIOS OEM string io.systemd.stub.kernel-cmdline-extra=, for the end of a UKI's command line.
pub fn smbios_cmdline() -> Option<String> {
    let t = fs::read("/sys/firmware/dmi/tables/DMI").ok()?;
    oem_string(&t, "io.systemd.stub.kernel-cmdline-extra=").map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The structures of an SMBIOS table: each one's formatted part and its strings.
fn structures(mut t: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let (kind, len) = (*t.first()?, *t.get(1)? as usize);
        if kind == 127 || len < 4 || len > t.len() {
            return None;
        }
        // The strings: NUL-terminated, after the formatted part, to a double NUL.
        let rest = &t[len..];
        let end = rest.windows(2).position(|w| w == [0, 0])?;
        let s = (&t[..len], &rest[..end]);
        t = &rest[end + 2..];
        Some(s)
    })
}

/// The first string of the type 11 structures in an SMBIOS table that begins with `prefix`, after it.
fn oem_string(t: &[u8], prefix: &str) -> Option<String> {
    structures(t).filter(|(f, _)| f[0] == 11).find_map(|(_, strings)| {
        let s = strings.split(|&b| b == 0).find_map(|s| s.strip_prefix(prefix.as_bytes()))?;
        Some(String::from_utf8_lossy(s).into_owned())
    })
}

/// Whether this is a virtual machine, as systemd-boot tells: the CPU says it runs under a hypervisor, or the
/// SMBIOS BIOS information does (its second characteristics extension byte, bit 4).
pub fn virtual_machine() -> bool {
    let cpu = fs::read_to_string("/proc/cpuinfo")
        .is_ok_and(|c| c.lines().any(|l| l.starts_with("flags") && l.split_whitespace().any(|f| f == "hypervisor")));
    cpu || fs::read("/sys/firmware/dmi/tables/DMI").is_ok_and(|t| smbios_virtual(&t))
}

fn smbios_virtual(t: &[u8]) -> bool {
    structures(t).any(|(f, _)| f[0] == 0 && f.get(0x13).is_some_and(|b| b & 1 << 4 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beside_a_uki() {
        let d = std::env::temp_dir().join(format!("psboot-extras-{}", std::process::id()));
        let own = d.join("EFI/Linux/fedora.efi.extra.d");
        fs::create_dir_all(&own).unwrap();
        fs::create_dir_all(d.join("loader/credentials")).unwrap();
        fs::create_dir_all(d.join("loader/extensions")).unwrap();
        for (f, data) in [
            ("EFI/Linux/fedora.efi.extra.d/b.cred", "B"),
            ("EFI/Linux/fedora.efi.extra.d/a.cred", "A"),
            ("EFI/Linux/fedora.efi.extra.d/tools.sysext.raw", "S"),
            ("EFI/Linux/fedora.efi.extra.d/etc.confext.raw", "C"),
            ("EFI/Linux/fedora.efi.extra.d/notes.txt", "-"),
            ("loader/credentials/g.cred", "G"),
            ("loader/extensions/old.raw", "O"),
        ] {
            fs::write(d.join(f), data).unwrap();
        }
        let b = initrd(&d.join("EFI/Linux/fedora+2-1.efi"));
        let got: Vec<_> =
            cpio::read(&b).unwrap().iter().map(|e| (e.name.to_string(), e.mode, e.data.to_vec())).collect();
        let want = [
            (".extra", DIR | 0o555, ""),
            (".extra/credentials", DIR | 0o500, ""),
            (".extra/global_credentials", DIR | 0o500, ""),
            (".extra/sysext", DIR | 0o555, ""),
            (".extra/global_sysext", DIR | 0o555, ""),
            (".extra/confext", DIR | 0o555, ""),
            (".extra/credentials/a.cred", FILE | 0o400, "A"),
            (".extra/credentials/b.cred", FILE | 0o400, "B"),
            (".extra/global_credentials/g.cred", FILE | 0o400, "G"),
            (".extra/sysext/tools.sysext.raw", FILE | 0o444, "S"),
            (".extra/global_sysext/old.raw", FILE | 0o444, "O"),
            (".extra/confext/etc.confext.raw", FILE | 0o444, "C"),
        ];
        assert_eq!(got, want.map(|(n, m, d)| (n.to_string(), m, d.as_bytes().to_vec())));
        assert!(!initrd(&d.join("EFI/Linux/other.efi")).is_empty(), "the global ones");
        fs::remove_dir_all(d.join("loader")).unwrap();
        assert!(initrd(&d.join("EFI/Linux/other.efi")).is_empty());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn oem_strings() {
        let mut t = vec![1, 4, 0, 0, b'x', 0, 0];
        t.extend([11, 5, 1, 0, 2]);
        t.extend(b"other=1\0io.systemd.stub.kernel-cmdline-extra=quiet a=b\0\0");
        t.extend([127, 4, 2, 0, 0, 0]);
        assert_eq!(oem_string(&t, "io.systemd.stub.kernel-cmdline-extra=").as_deref(), Some("quiet a=b"));
        assert_eq!(oem_string(&t, "none="), None);
        assert_eq!(oem_string(&t[..9], "x"), None);
        assert!(!smbios_virtual(&t));
        let mut v = vec![0u8, 0x14];
        v.extend([0; 0x11]);
        v.push(1 << 4);
        v.extend([0, 0]);
        assert!(smbios_virtual(&v));
    }
}
