//! What systemd-stub adds to a UKI it starts, which psboot adds to the UKIs it boots: the credentials and
//! extensions beside it as initrds under /.extra, and the SMBIOS OEM strings' kernel arguments.
use crate::cpio::{self, DIR, FILE};
use crate::log;
use crate::tpm::{KERNEL_CONFIG, SYSEXTS};
use std::fs;
use std::path::{Path, PathBuf};

/// The SMBIOS table, as the kernel gives it.
const DMI: &str = "/sys/firmware/dmi/tables/DMI";

/// Where they go, and with which modes: systemd's cpio targets.
struct Target {
    dir: &'static str,
    dir_mode: u32,
    mode: u32,
    pcr: u32,
}

const CREDENTIALS: Target = Target { dir: ".extra/credentials", dir_mode: 0o500, mode: 0o400, pcr: KERNEL_CONFIG };
const GLOBAL_CREDENTIALS: Target =
    Target { dir: ".extra/global_credentials", dir_mode: 0o500, mode: 0o400, pcr: KERNEL_CONFIG };
const SYSEXT: Target = Target { dir: ".extra/sysext", dir_mode: 0o555, mode: 0o444, pcr: SYSEXTS };
const GLOBAL_SYSEXT: Target = Target { dir: ".extra/global_sysext", dir_mode: 0o555, mode: 0o444, pcr: SYSEXTS };
const CONFEXT: Target = Target { dir: ".extra/confext", dir_mode: 0o555, mode: 0o444, pcr: KERNEL_CONFIG };
const GLOBAL_CONFEXT: Target =
    Target { dir: ".extra/global_confext", dir_mode: 0o555, mode: 0o444, pcr: KERNEL_CONFIG };

/// What systemd-stub picks up beside `uki`, an archive per set that has files, each with the PCR it is measured
/// into: `<uki>.extra.d`'s credentials, sysexts and confexts, and its partition's loader/credentials and
/// loader/extensions.
pub fn initrd(uki: &Path) -> Vec<(u32, Vec<u8>)> {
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
    let mut v = vec![];
    for (dir, suffix, not, t) in sets {
        let found = dir.map(|d| picked(&d, suffix, not)).unwrap_or_default();
        if found.is_empty() {
            continue;
        }
        let head = [cpio::Entry::new(".extra", DIR | 0o555, &[]), cpio::Entry::new(t.dir, DIR | t.dir_mode, &[])];
        let names: Vec<_> = found.iter().map(|(name, _)| format!("{}/{name}", t.dir)).collect();
        let files = found.iter().zip(&names).map(|((_, d), n)| cpio::Entry::new(n, FILE | t.mode, d));
        match cpio::write(head.into_iter().chain(files)) {
            Ok(b) => v.push((t.pcr, b)),
            Err(e) => log!("{}: not passed on: {e}", t.dir),
        }
    }
    v
}

/// `<uki>.extra.d`, of the name without a boot counter (`+3-0`).
fn extra_dir(uki: &Path) -> PathBuf {
    let name = crate::bls::counter(&uki.file_name().unwrap_or_default().to_string_lossy()).0;
    uki.with_file_name(format!("{name}.extra.d"))
}

/// The files of `dir` named `*<suffix>` but not `*<not>`, by name, with their bytes. Not through a link: the
/// UKI's path has none ([`crate::rooted::real`]), so one in `dir`'s may lead out of its root. One too big
/// for memory, or of 4 GiB or more (newc cannot hold it), is left out.
fn picked(dir: &Path, suffix: &str, not: Option<&str>) -> Vec<(String, Vec<u8>)> {
    if dir.canonicalize().ok().as_deref() != Some(dir) {
        return vec![];
    }
    let Ok(d) = fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<_> = d
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok().map(|n| (n, e.path())))
        .filter(|(n, p)| {
            let lower = n.to_ascii_lowercase();
            lower.ends_with(suffix) && not.is_none_or(|x| !lower.ends_with(x)) && p.is_file()
        })
        .filter_map(|(n, p)| Some((n, crate::read_file(&p, crate::room().min(u32::MAX.into())).ok()?)))
        .collect();
    v.sort();
    v
}

/// The machine's SMBIOS OEM string io.systemd.stub.kernel-cmdline-extra=, for the end of a UKI's command line.
pub fn smbios_cmdline() -> Option<String> {
    let t = fs::read(DMI).ok()?;
    oem_string(&t, "io.systemd.stub.kernel-cmdline-extra=").map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The SMBIOS structures systemd-boot measures into PCR 1: types 1 (its wake-up type zeroed, which changes with
/// how the machine started), 2 and 11, each whole, with its strings.
pub fn smbios_measured() -> Vec<Vec<u8>> {
    fs::read(DMI).map(|t| measured_structures(&t)).unwrap_or_default()
}

fn measured_structures(t: &[u8]) -> Vec<Vec<u8>> {
    let kept = structures(t).filter(|(f, _)| matches!(f[0], 1 | 2 | 11));
    kept.map(|(f, s)| {
        let mut b = [f, s, &[0, 0]].concat();
        if f[0] == 1 && f.len() > 0x18 {
            b[0x18] = 0;
        }
        b
    })
    .collect()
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
    cpu || fs::read(DMI).is_ok_and(|t| smbios_virtual(&t))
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
        let sets = initrd(&d.join("EFI/Linux/fedora+2-1.efi"));
        let got: Vec<_> = sets
            .iter()
            .map(|(pcr, b)| {
                let e = cpio::read(b).unwrap();
                (*pcr, e.iter().map(|e| (e.name.to_string(), e.mode, String::from_utf8_lossy(e.data).into())).collect())
            })
            .collect();
        let set = |pcr, dir: &str, dir_mode, files: &[(&str, u32, &str)]| {
            let head = [(".extra", DIR | 0o555, ""), (dir, DIR | dir_mode, "")];
            let all = head.iter().chain(files).map(|&(n, m, d)| (n.to_string(), m, d.to_string()));
            (pcr, all.collect::<Vec<(String, u32, String)>>())
        };
        let want = [
            set(
                12,
                ".extra/credentials",
                0o500,
                &[(".extra/credentials/a.cred", FILE | 0o400, "A"), (".extra/credentials/b.cred", FILE | 0o400, "B")],
            ),
            set(12, ".extra/global_credentials", 0o500, &[(".extra/global_credentials/g.cred", FILE | 0o400, "G")]),
            set(13, ".extra/sysext", 0o555, &[(".extra/sysext/tools.sysext.raw", FILE | 0o444, "S")]),
            set(13, ".extra/global_sysext", 0o555, &[(".extra/global_sysext/old.raw", FILE | 0o444, "O")]),
            set(12, ".extra/confext", 0o555, &[(".extra/confext/etc.confext.raw", FILE | 0o444, "C")]),
        ];
        assert_eq!(got, want);
        assert!(!initrd(&d.join("EFI/Linux/other.efi")).is_empty(), "the global ones");
        fs::remove_dir_all(d.join("loader")).unwrap();
        // Not through a link, which may lead out of the root.
        std::os::unix::fs::symlink(&own, d.join("EFI/Linux/other.efi.extra.d")).unwrap();
        std::os::unix::fs::symlink(d.join("EFI/Linux"), d.join("loader")).unwrap();
        fs::create_dir_all(d.join("EFI/Linux/credentials")).unwrap();
        fs::write(d.join("EFI/Linux/credentials/g.cred"), "G").unwrap();
        assert!(initrd(&d.join("EFI/Linux/other.efi")).is_empty());
        fs::remove_file(d.join("loader")).unwrap();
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
        assert_eq!(
            measured_structures(&t),
            [
                b"\x01\x04\0\0x\0\0".to_vec(),
                b"\x0b\x05\x01\x00\x02other=1\0io.systemd.stub.kernel-cmdline-extra=quiet a=b\0\0".to_vec()
            ]
        );
        let mut one = vec![1u8, 0x19];
        one.extend([7; 0x17]);
        one.extend([0, 0]);
        assert_eq!(measured_structures(&one)[0][0x18], 0);
        let mut v = vec![0u8, 0x14];
        v.extend([0; 0x11]);
        v.push(1 << 4);
        v.extend([0, 0]);
        assert!(smbios_virtual(&v));
    }
}
