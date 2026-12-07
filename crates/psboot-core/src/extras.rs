//! What systemd-stub adds to a UKI it starts, which psboot adds to the UKIs it boots: the credentials and
//! extensions beside it as initrds under /.extra, and the SMBIOS OEM strings' kernel arguments.
use crate::cpio::{self, DIR, FILE};
use crate::log;
use crate::tpm::{KERNEL_CONFIG, SYSEXTS};
use std::fs;
use std::path::{Path, PathBuf};

/// The SMBIOS table, as the kernel gives it.
pub(crate) const DMI: &str = "/sys/firmware/dmi/tables/DMI";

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
    let global = |d: &str| partition(uki).map(|p| p.join("loader").join(d));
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

/// A UKI's own sections systemd-stub hands the system as files in /.extra, in its order.
const EMBEDDED: [(&str, &str); 4] = [
    (".pcrsig", ".extra/tpm2-pcr-signature.json"),
    (".pcrpkey", ".extra/tpm2-pcr-public-key.pem"),
    (".osrel", ".extra/os-release"),
    (".profile", ".extra/profile"),
];

/// An archive for each of [`EMBEDDED`] that profile `n` of `uki` has, one after the other. None is measured as
/// an archive: the signature of the PCRs is no input to them, the rest is in PCR 11 as sections.
pub fn embedded(uki: &Path, n: u32) -> Vec<u8> {
    let mut v = vec![];
    let Ok(mut f) = crate::open_file(uki, 0) else { return v };
    for (section, name) in EMBEDDED {
        let b = match crate::uki::section(&mut f, n, section, crate::room().min(u32::MAX.into())) {
            Ok(Some(b)) => b,
            Ok(None) => continue,
            Err(e) => {
                log!("{}: {section} not passed on: {e}", uki.display());
                continue;
            }
        };
        let entries = [cpio::Entry::new(".extra", DIR | 0o555, &[]), cpio::Entry::new(name, FILE | 0o444, &b)];
        match cpio::write(entries) {
            Ok(a) => v.extend(a),
            Err(e) => log!("{name}: not passed on: {e}"),
        }
    }
    v
}

/// What the addons beside a UKI bring, each list in the order systemd-stub loads them.
#[derive(Default, PartialEq, Debug)]
pub struct Addons {
    /// Their command lines, joined: for the end of the UKI's, before the SMBIOS one.
    pub cmdline: String,
    /// DeviceTrees: the last is the one installed.
    pub trees: Vec<Vec<u8>>,
    /// Microcode: for the front of the initrd, the last first.
    pub ucode: Vec<Vec<u8>>,
    /// Initrds: for its end.
    pub initrds: Vec<Vec<u8>>,
}

impl Addons {
    pub fn is_empty(&self) -> bool {
        *self == Addons::default()
    }
}

/// systemd-stub's addons for profile `n` of `uki`: `*.addon.efi` in its partition's loader/addons, then in
/// `<uki>.extra.d`, by name. Left out: one `trusted` refuses (the firmware loads none Secure Boot does not
/// trust), a UKI, one for another kernel release (.uname) than the UKI's.
pub fn addons(uki: &Path, n: u32, trusted: &dyn Fn(&Path, &[u8]) -> bool) -> Addons {
    let mut a = Addons::default();
    let uname = crate::open_file(uki, 0).and_then(|mut f| crate::uki::section(&mut f, n, ".uname", 1 << 16));
    let uname = uname.ok().flatten().map(|u| String::from_utf8_lossy(&u).trim_end_matches('\0').trim().to_string());
    let mut cmdline = vec![];
    for dir in partition(uki).map(|p| p.join("loader/addons")).into_iter().chain([extra_dir(uki)]) {
        for (name, b) in picked(&dir, ".addon.efi", None) {
            let path = dir.join(&name);
            if name.starts_with('.') || !name.is_ascii() || !trusted(&path, &b) {
                continue;
            }
            let x = match crate::uki::addon(&b) {
                Ok(x) => x,
                Err(e) => {
                    log!("{}: left out: {e}", path.display());
                    continue;
                }
            };
            if uname.is_some() && x.uname.is_some() && x.uname != uname {
                log!("{}: left out: for kernel {}", path.display(), x.uname.unwrap_or_default());
                continue;
            }
            if x.dtbauto && x.dtb.is_none() {
                log!(
                    "{}: its .dtbauto is left out: psboot does not choose a DeviceTree by hardware ID",
                    path.display()
                );
            }
            cmdline.extend(x.cmdline.map(|c| mangle(&c)));
            a.trees.extend(x.dtb);
            a.ucode.extend(x.ucode);
            a.initrds.extend(x.initrd);
        }
    }
    a.cmdline = mangle(&cmdline.join(" "));
    a
}

/// A command line as systemd-stub takes one: without white space or control characters at its ends, those
/// inside it spaces.
fn mangle(s: &str) -> String {
    let space = |c: char| c <= ' ' || c == '\x7f';
    s.trim_matches(space).chars().map(|c| if space(c) { ' ' } else { c }).collect()
}

/// The partition `uki` is on: what its EFI directory is in.
fn partition(uki: &Path) -> Option<&Path> {
    uki.ancestors().find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("EFI"))).and_then(Path::parent)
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
    oem_string(&t, "io.systemd.stub.kernel-cmdline-extra=").map(|s| mangle(&s)).filter(|s| !s.is_empty())
}

/// The machine's SMBIOS OEM string io.systemd.boot.loglevel=, systemd-boot's log level before loader.conf's.
pub fn smbios_loglevel() -> Option<String> {
    oem_string(&fs::read(DMI).ok()?, "io.systemd.boot.loglevel=")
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
pub(crate) fn structures(mut t: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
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
    fn addons_and_own_sections() {
        let d = std::env::temp_dir().join(format!("psboot-addons-{}", std::process::id()));
        let fake = |parts: &[(&str, &[u8])], to: &str| {
            let (p, to) = (crate::uki::tests::fake(&d, parts), d.join(to));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(p, to).unwrap();
        };
        fs::create_dir_all(&d).unwrap();
        fake(&[(".linux", b"K"), (".uname", b"6.1\0"), (".pcrsig", b"{}"), (".osrel", b"ID=x\n")], "EFI/Linux/a+3.efi");
        fake(&[(".cmdline", b"g=2\0"), (".ucode", b"U2")], "loader/addons/b.addon.efi");
        fake(&[(".cmdline", b" g=1\tx \0"), (".ucode", b"U1"), (".initrd", b"I1")], "loader/addons/A.ADDON.EFI");
        let own = "EFI/Linux/a.efi.extra.d";
        fake(&[(".cmdline", b"own=1\0"), (".dtb", b"DT"), (".uname", b"6.1\0")], &format!("{own}/z.addon.efi"));
        // Left out: for another kernel, refused, a UKI, hidden, not an addon by name, without a section of use.
        fake(&[(".cmdline", b"other=1\0"), (".uname", b"6.2\0")], &format!("{own}/other.addon.efi"));
        fake(&[(".cmdline", b"no=1\0")], &format!("{own}/refused.addon.efi"));
        fake(&[(".linux", b"K"), (".cmdline", b"uki=1\0")], &format!("{own}/uki.addon.efi"));
        fake(&[(".cmdline", b"hidden=1\0")], &format!("{own}/.hidden.addon.efi"));
        fake(&[(".cmdline", b"efi=1\0")], &format!("{own}/plain.efi"));
        fake(&[(".sbat", b"sbat")], &format!("{own}/empty.addon.efi"));
        let uki = d.join("EFI/Linux/a+3.efi");
        let a = addons(&uki, 0, &|p, _| !p.ends_with("refused.addon.efi"));
        let want = Addons {
            cmdline: "g=1 x g=2 own=1".into(),
            trees: vec![b"DT".to_vec()],
            ucode: vec![b"U1".to_vec(), b"U2".to_vec()],
            initrds: vec![b"I1".to_vec()],
        };
        assert_eq!(a, want);
        assert!(!a.is_empty() && addons(&d.join("EFI/Linux/none.efi"), 0, &|_, _| false).is_empty());
        let b = embedded(&uki, 0);
        let e: Vec<_> = cpio::read(&b).unwrap().iter().map(|e| (e.name.to_string(), e.mode, e.data.to_vec())).collect();
        let dir = (".extra".to_string(), DIR | 0o555, vec![]);
        let sig = (".extra/tpm2-pcr-signature.json".to_string(), FILE | 0o444, b"{}".to_vec());
        let rel = (".extra/os-release".to_string(), FILE | 0o444, b"ID=x\n".to_vec());
        assert_eq!(e, [dir.clone(), sig, dir, rel]);
        assert!(embedded(&d.join("EFI/Linux/none.efi"), 0).is_empty());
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
