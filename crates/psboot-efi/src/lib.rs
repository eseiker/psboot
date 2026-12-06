//! Booting through U-Boot's UEFI on a machine without it: the entry's kernel,
//! its initrd and the saved EFI variables go into an ESP disk image, which the
//! U-Boot bzImage shim gets as its initrd. U-Boot keeps its variables in
//! ubootefi.var on that ESP and starts /vmlinuz with /initrd.img and the
//! command line the shim was given. The booted system writes its VarToFile
//! variable back to ubootefi.var in the root's psboot directory
//! ([`psboot_core::config::dir`]) at shutdown: the uefi plugin's EFIVARS, added
//! to the initrd, has systemd do that. A root's own psboot/init is used
//! instead, as init=, when it has one (an initrd without systemd, the root
//! file system then /). The system finds that file system by its UUID.
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub mod bios;

use psboot_blk::gpt;
use psboot_blk::root::{Disks, Sysfs};
use psboot_core::cpio::{self, Entry};
use psboot_core::efivar::{self, LOADER, NV_BS_RT};

/// The uefi plugin's shim, for kernels that no UEFI (or only U-Boot's) started.
pub const BUILTIN: &str = "/usr/lib/psboot/uboot-shim";
/// The uefi plugin's script that saves the variables (psboot-build's sets/uefi).
pub const EFIVARS: &str = "/usr/lib/psboot/efivars";
/// First sector of the ESP in the image.
const START: u64 = 2048;
/// The most of U-Boot's variable file read.
const VAR_FILE_MAX: u64 = 1 << 20;
/// The ESP image's room besides its files, for FAT's own.
const ESP_SLACK: u64 = 8 << 20;

/// What boots the entry with UEFI, files in `tmp`. Under U-Boot's UEFI (U-Boot
/// started psboot): the entry's kernel, with the root's saved variables put
/// back. Else with a shim (the root's own, else BUILTIN without UEFI): the
/// shim, with the entry on an ESP image. None: no UEFI to give.
/// `dev` is the device mounted on `root`.
pub fn wrap(
    root: &Path,
    dev: &Path,
    kernel: &Path,
    initrd: &Path,
    cmdline: &str,
    tmp: &Path,
) -> io::Result<Option<Boot>> {
    // Where a root keeps ubootefi.var, init and maybe its own uboot-shim.
    let rel = psboot_core::config::dir(root);
    let dir = root.join(&rel);
    let fw = firmware();
    let own = dir.join("uboot-shim");
    let shim = if own.is_file() {
        own
    } else if fw == Firmware::None && Path::new(BUILTIN).is_file() {
        BUILTIN.into()
    } else if fw == Firmware::UBoot {
        restore(&dir.join("ubootefi.var"), &OWN);
        set_loader_part(dev);
        PathBuf::new()
    } else {
        return Ok(None);
    };
    let path = format!("/{rel}");
    let (cmdline, more) = if dir.join("init").is_file() {
        (with_init(cmdline, &path), vec![])
    } else {
        // The file system psboot read DIR from, wherever the system has it mounted (an ESP maybe not at all).
        // In a btrfs subvolume (the default one, which psboot mounts), named for the save to mount the same one.
        let seen = match (fs_uuid(dev), fs_root(root)) {
            (Some(uuid), Some(sub)) => format!("{rel} {uuid} {sub}"),
            (Some(uuid), None) => format!("{rel} {uuid}"),
            (None, _) => path,
        };
        let saver = fs::read(EFIVARS).map(|s| saver(&s, &seen, fs::metadata(initrd).map_or(0, |m| m.len())));
        (cmdline.to_string(), saver.unwrap_or_default())
    };
    fs::create_dir_all(tmp)?;
    if shim.as_os_str().is_empty() {
        let initrd = if more.is_empty() {
            initrd.to_path_buf()
        } else {
            let out = tmp.join("initrd");
            cpio::append_to(initrd, &more, &out)?;
            out
        };
        return Ok(Some(Boot { kernel: kernel.into(), initrd, cmdline, shim: false }));
    }
    let mut files = vec![("vmlinuz", kernel.to_path_buf(), vec![]), ("initrd.img", initrd.to_path_buf(), more)];
    // The U-Boot that the shim starts reads its variables from this ESP.
    let saved = psboot_core::read_file(dir.join("ubootefi.var"), VAR_FILE_MAX).unwrap_or_default();
    let vars = tmp.join("ubootefi.var");
    fs::write(&vars, with_var(&saved, LOADER_PART, LOADER, NV_BS_RT, loader_part(dev).as_deref()))?;
    files.push(("ubootefi.var", vars, vec![]));
    let out = tmp.join("esp.img");
    esp(&files, &out)?;
    Ok(Some(Boot { kernel: shim, initrd: out, cmdline, shim: true }))
}

/// The directory of its file system mounted on `at` when that is not its top: a btrfs subvolume.
fn fs_root(at: &Path) -> Option<String> {
    let info = fs::read_to_string("/proc/self/mountinfo").ok()?;
    fs_root_in(&info, at)
}

fn fs_root_in(info: &str, at: &Path) -> Option<String> {
    let at = at.to_str()?;
    let root = info.lines().filter_map(|l| l.split(' ').nth(3).zip(l.split(' ').nth(4))).rfind(|(_, m)| *m == at)?.0;
    // Escaped (a space, say) it is no word of the unit's command line.
    (root != "/" && !root.contains('\\')).then(|| root.to_string())
}

/// UUID= of the file system on `dev`.
fn fs_uuid(dev: &Path) -> Option<String> {
    psboot_blk::probe::probe(dev).filter(|f| !f.uuid.is_empty()).map(|f| format!("UUID={}", f.uuid))
}

pub struct Boot {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub cmdline: String,
    /// Through a shim (else the entry's own kernel, under U-Boot's UEFI).
    pub shim: bool,
}

/// A cpio for after an initrd `len` bytes long: `script` and a unit that has
/// systemd in the initrd run `script setup seen`, which installs the unit
/// saving the variables to `seen` (DIR and the UUID= of the file system it is
/// on, or DIR as the booted system sees it) in /run.
fn saver(script: &[u8], seen: &str, len: u64) -> Vec<u8> {
    let unit = format!(
        "[Unit]\nDescription=Have psboot-efivars.service save U-Boot's EFI variables\nDefaultDependencies=no\n\
         Before=initrd.target\n\n[Service]\nType=oneshot\nExecStart=/bin/sh {EFIVARS} setup {seen}\n"
    );
    let d = |n| Entry::new(n, cpio::DIR | 0o755, &[]);
    let mut b = vec![0; (len.next_multiple_of(4) - len) as usize];
    b.extend(cpio::write([
        d("usr"),
        d("usr/lib"),
        d("usr/lib/psboot"),
        Entry::new(&EFIVARS[1..], cpio::FILE | 0o755, script),
        d("etc"),
        d("etc/systemd"),
        d("etc/systemd/system"),
        d("etc/systemd/system/initrd.target.wants"),
        Entry::new("etc/systemd/system/psboot-efivars-setup.service", cpio::FILE | 0o644, unit.as_bytes()),
        Entry::new(
            "etc/systemd/system/initrd.target.wants/psboot-efivars-setup.service",
            cpio::LINK | 0o777,
            b"../psboot-efivars-setup.service",
        ),
    ]));
    b
}

#[derive(PartialEq)]
enum Firmware {
    None,
    /// Firmware UEFI.
    Real,
    /// U-Boot's, which started psboot or an earlier kernel (kexec hands the
    /// runtime services on).
    UBoot,
}

fn firmware() -> Firmware {
    match (efivar::there(), efivar::uboot()) {
        (false, _) => Firmware::None,
        (true, false) => Firmware::Real,
        (true, true) => Firmware::UBoot,
    }
}

/// What psboot sets itself, or took already, of the Boot Loader Interface: [`restore`] at the boot does not
/// put these back from the file.
const OWN: [&str; 4] = ["LoaderEntryOneShot", "LoaderConfigTimeoutOneShot", "LoaderEntries", "LoaderEntrySelected"];

/// [`restore`] from the root on `dev` as soon as psboot found it, under U-Boot: before psboot reads what
/// bootctl and systemctl asked of this boot.
pub fn restore_from(dev: &Path) {
    const AT: &str = "/tmp/psboot-efivars";
    if firmware() != Firmware::UBoot || dev.is_dir() || fs::create_dir_all(AT).is_err() {
        return;
    }
    if psboot_core::disk::peek_at(dev, AT, false).is_ok() {
        let at = Path::new(AT);
        restore(&at.join(psboot_core::config::dir(at)).join("ubootefi.var"), &[]);
        psboot_core::disk::umount(c"/tmp/psboot-efivars");
    }
}

/// U-Boot keeps its variables in memory only. Started from an ESP that does
/// not have the root's ubootefi.var (a loader's), it does not know them: the
/// non-volatile ones that the runtime can set go back through efivarfs, but
/// the Boot Loader Interface's named in `skip`.
fn restore(file: &Path, skip: &[&str]) {
    let Ok(b) = psboot_core::read_file(file, VAR_FILE_MAX) else {
        return;
    };
    let (mut set, mut failed) = (0, 0);
    let skipped: Vec<String> = skip.iter().map(|n| efivar::loader(n)).collect();
    for (name, value) in saved_vars(&b).into_iter().filter(|(n, _)| !skipped.contains(n)) {
        let path = efivar::path(&name);
        if fs::read(&path).is_ok_and(|v| v == value) {
            continue;
        }
        match efivar::set(&path, &value) {
            Ok(()) => set += 1,
            Err(e) => {
                failed += 1;
                psboot_core::log!("cannot set EFI variable {name}: {e}");
            }
        }
    }
    if set + failed > 0 {
        psboot_core::log!("{set} EFI variables from {}{}", file.display(), if failed > 0 { ", some not" } else { "" });
    }
}

/// LoaderDevicePartUUID names the ESP the system boots from, for systemd's
/// gpt-auto and bootctl: the one on `dev`'s disk (`dev` when it is one), not
/// the memory psboot came from. U-Boot's runtime only sets non-volatile
/// variables, so it is saved with the others and set again every boot; a disk
/// without an ESP has none. Its text, as the variable holds it.
fn loader_part(dev: &Path) -> Option<Vec<u8>> {
    Some(efivar::utf16([esp_of(&Sysfs, dev)?.as_str()]))
}

const LOADER_PART: &str = "LoaderDevicePartUUID";

/// [`loader_part`] in the running U-Boot's variables.
fn set_loader_part(dev: &Path) {
    let Some(text) = loader_part(dev) else {
        let path = efivar::path(&efivar::loader(LOADER_PART));
        if path.exists() && efivar::unset(&path).is_err() {
            psboot_core::log!("cannot unset {LOADER_PART}");
        }
        return;
    };
    if let Err(e) = efivar::set_loader(LOADER_PART, &text) {
        psboot_core::log!("cannot set {LOADER_PART}: {e}");
    }
}

/// The PARTUUID of `dev` if it is an ESP, else of the first ESP on its disk.
fn esp_of(disks: &dyn Disks, dev: &Path) -> Option<String> {
    disks.disks().into_iter().find_map(|(disk, sector)| {
        let parts: Vec<_> =
            gpt::table(&disk, sector).into_iter().filter_map(|e| Some((disks.partition(&disk, e.n)?, e))).collect();
        let on = parts.iter().find(|(d, _)| d == dev)?;
        let esp = |(_, e): &&(PathBuf, gpt::Entry)| e.kind == gpt::ESP;
        Some([on].into_iter().find(esp).or_else(|| parts.iter().find(esp)).map(|(_, e)| e.uuid.clone()))
    })?
}

const MAGIC: u64 = 0x0161566966456255;

/// One variable in U-Boot's file (struct efi_var_entry).
struct Var<'a> {
    attr: u32,
    time: u64,
    guid: [u8; 16],
    name: Vec<u16>,
    data: &'a [u8],
}

/// The variables in U-Boot's file (struct efi_var_file).
fn vars(b: &[u8]) -> Vec<Var<'_>> {
    let u32_at = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    let mut out = vec![];
    if b.get(8..16) != Some(&MAGIC.to_le_bytes()[..]) {
        return out;
    }
    let end = u32_at(16).map_or(0, |l| (l as usize).min(b.len()));
    let mut at = 24;
    while at + 32 <= end {
        let (len, attr) = (u32_at(at).unwrap() as usize, u32_at(at + 4).unwrap());
        let time = u64::from_le_bytes(b[at + 8..at + 16].try_into().unwrap());
        let guid = b[at + 16..at + 32].try_into().unwrap();
        let mut name = vec![];
        let mut p = at + 32;
        while let Some(c) = b.get(p..p + 2).map(|c| u16::from_le_bytes([c[0], c[1]])) {
            p += 2;
            if c == 0 {
                break;
            }
            name.push(c);
        }
        let Some(data) = b.get(p..p + len) else {
            break;
        };
        out.push(Var { attr, time, guid, name, data });
        at = (p + len).next_multiple_of(8);
    }
    out
}

/// U-Boot's file with `vars`.
fn var_file(vars: &[Var]) -> Vec<u8> {
    let mut e = vec![];
    for v in vars {
        e.extend((v.data.len() as u32).to_le_bytes());
        e.extend(v.attr.to_le_bytes());
        e.extend(v.time.to_le_bytes());
        e.extend(v.guid);
        e.extend(v.name.iter().chain(&[0]).flat_map(|c| c.to_le_bytes()));
        e.extend(v.data);
        e.resize(e.len().next_multiple_of(8), 0);
    }
    let mut b = vec![0; 8];
    b.extend(MAGIC.to_le_bytes());
    b.extend((24 + e.len() as u32).to_le_bytes());
    b.extend(gpt::crc32(&e).to_le_bytes());
    b.extend(e);
    b
}

/// U-Boot's file `b` with the variable `name` of `guid` set to `data`, or without it.
fn with_var(b: &[u8], name: &str, guid: &str, attr: u32, data: Option<&[u8]>) -> Vec<u8> {
    let (name, guid): (Vec<u16>, _) = (name.encode_utf16().collect(), gpt::guid_bytes(guid));
    let mut v: Vec<Var> = vars(b).into_iter().filter(|v| v.name != name || v.guid != guid).collect();
    if let Some(data) = data {
        v.push(Var { attr, time: 0, guid, name, data });
    }
    var_file(&v)
}

/// Each variable in U-Boot's file `b` that the runtime can set, as its
/// efivarfs name and file (attributes, then data).
fn saved_vars(b: &[u8]) -> Vec<(String, Vec<u8>)> {
    const NV: u32 = 1;
    const RT: u32 = 4;
    const AUTH: u32 = 0x10 | 0x20;
    let mut out = vec![];
    for v in vars(b) {
        let (name, guid) = (String::from_utf16_lossy(&v.name), gpt::guid(&v.guid));
        // The name becomes a file's in efivarfs: not a path out of it.
        if v.attr & NV != 0
            && v.attr & RT != 0
            && v.attr & AUTH == 0
            && !name.contains(['/', '\0'])
            && !secure_boot_state(&name, &guid)
        {
            let mut value = v.attr.to_le_bytes().to_vec();
            value.extend(v.data);
            out.push((format!("{name}-{guid}"), value));
        }
    }
    out
}

/// What decides what Secure Boot trusts, or reports its state: a file on a disk must not set it.
fn secure_boot_state(name: &str, guid: &str) -> bool {
    const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
    const IMAGE_SECURITY_DATABASE: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";
    const SHIM: &str = "605dab50-e046-4300-abb6-3dd810dd8b23";
    const GLOBAL_SECURITY: &[&str] = &[
        "PK",
        "KEK",
        "SecureBoot",
        "SetupMode",
        "AuditMode",
        "DeployedMode",
        "VendorKeys",
        "SignatureSupport",
        "OsIndicationsSupported",
        "PKDefault",
        "KEKDefault",
        "dbDefault",
        "dbxDefault",
        "dbtDefault",
        "dbrDefault",
    ];
    let guid = guid.to_ascii_lowercase();
    guid == IMAGE_SECURITY_DATABASE || guid == SHIM || (guid == GLOBAL && GLOBAL_SECURITY.contains(&name))
}

/// `cmdline` with `seen`/init as its init=, the entry's own init= kept as
/// psboot.init=.
fn with_init(cmdline: &str, seen: &str) -> String {
    let mut args: Vec<String> = cmdline
        .split_whitespace()
        .map(|a| a.strip_prefix("init=").map_or_else(|| a.to_string(), |i| format!("psboot.init={i}")))
        .collect();
    let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
    args.insert(at, format!("init={seen}/init"));
    args.join(" ")
}

/// An MBR disk image with one ESP (type 0xef, which U-Boot takes as the
/// system partition) holding `files` in its root, each a file's bytes and more.
pub fn esp(files: &[(&str, PathBuf, Vec<u8>)], out: &Path) -> io::Result<()> {
    let mut size = ESP_SLACK;
    for (_, p, more) in files {
        size += fs::metadata(p)?.len() + more.len() as u64;
    }
    // Whole MiBs.
    let sectors = size.div_ceil(1 << 20) * (1 << 20) / 512;
    if let Some(d) = out.parent() {
        fs::create_dir_all(d)?;
    }
    let mut f = File::options().read(true).write(true).create(true).truncate(true).open(out)?;
    f.set_len((START + sectors) * 512)?;
    let mut mbr = [0u8; 512];
    let e = &mut mbr[446..462];
    e[1..4].copy_from_slice(&[0xfe, 0xff, 0xff]);
    e[4] = 0xef;
    e[5..8].copy_from_slice(&[0xfe, 0xff, 0xff]);
    e[8..12].copy_from_slice(&(START as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(sectors as u32).to_le_bytes());
    mbr[510..].copy_from_slice(&[0x55, 0xaa]);
    f.write_all(&mbr)?;
    let mut part = Part::new(f)?;
    fatfs::format_volume(&mut part, fatfs::FormatVolumeOptions::new().volume_label(*b"PSBOOT-ESP "))?;
    let fat = fatfs::FileSystem::new(part, fatfs::FsOptions::new())?;
    for (name, p, more) in files {
        let mut f = fat.root_dir().create_file(name)?;
        io::copy(&mut File::open(p)?, &mut f)?;
        f.write_all(more)?;
    }
    fat.unmount()
}

/// The partition: the image from sector START on.
struct Part {
    f: File,
    base: u64,
}

impl Part {
    fn new(mut f: File) -> io::Result<Part> {
        let base = f.seek(SeekFrom::Start(START * 512))?;
        Ok(Part { f, base })
    }
}

impl Read for Part {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.f.read(b)
    }
}

impl Write for Part {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.f.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.f.flush()
    }
}

impl Seek for Part {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let pos = match pos {
            SeekFrom::Start(p) => SeekFrom::Start(self.base + p),
            p => p,
        };
        Ok(self.f.seek(pos)? - self.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    struct Image(PathBuf);

    impl Disks for Image {
        fn disks(&self) -> Vec<(PathBuf, u64)> {
            vec![(self.0.clone(), 512)]
        }
        fn partition(&self, _: &Path, n: u32) -> Option<PathBuf> {
            Some(PathBuf::from(format!("/fake/p{n}")))
        }
        fn devices(&self) -> Vec<PathBuf> {
            vec![]
        }
    }

    #[test]
    fn the_esp_on_the_disk() {
        let img = std::env::temp_dir().join(format!("psboot-efi-esp-{}", std::process::id()));
        let uuid = |n| format!("01234567-89ab-cdef-0123-45678900000{n}");
        let disk = |kinds: &[&str]| {
            File::create(&img).unwrap().set_len(64 << 20).unwrap();
            let mut c = Command::new("sfdisk").arg("--quiet").arg(&img).stdin(Stdio::piped()).spawn().unwrap();
            let mut table = "label: gpt\n".to_string();
            for (n, k) in kinds.iter().enumerate() {
                table += &format!("size=8MiB, type={k}, uuid={}\n", uuid(n + 1));
            }
            c.stdin.take().unwrap().write_all(table.as_bytes()).unwrap();
            assert!(c.wait().unwrap().success());
            Image(img.clone())
        };
        let p = |n: u32| PathBuf::from(format!("/fake/p{n}"));
        let d = disk(&[gpt::ROOT, gpt::ESP, gpt::ESP]);
        assert_eq!(esp_of(&d, &p(1)), Some(uuid(2)));
        assert_eq!(esp_of(&d, &p(3)), Some(uuid(3)));
        assert_eq!(esp_of(&d, Path::new("/fake/other")), None);
        assert_eq!(esp_of(&disk(&[gpt::ROOT]), &p(1)), None);
        fs::remove_file(img).unwrap();
    }

    #[test]
    fn esp_has_the_files() {
        let d = std::env::temp_dir().join(format!("psboot-efi-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("k"), vec![7u8; 3 << 20]).unwrap();
        fs::write(d.join("i"), b"initrd").unwrap();
        let img = d.join("tmp/esp.img");
        esp(&[("vmlinuz", d.join("k"), vec![]), ("initrd.img", d.join("i"), b"+more".to_vec())], &img).unwrap();
        let raw = fs::read(&img).unwrap();
        assert_eq!((raw[450], &raw[510..512]), (0xef, &[0x55, 0xaa][..]));
        let fat = fatfs::FileSystem::new(
            Part::new(File::options().read(true).write(true).open(&img).unwrap()).unwrap(),
            fatfs::FsOptions::new(),
        )
        .unwrap();
        let mut got = vec![];
        fat.root_dir().open_file("initrd.img").unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, b"initrd+more");
        assert_eq!(fat.root_dir().open_file("vmlinuz").unwrap().seek(SeekFrom::End(0)).unwrap(), 3 << 20);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn init_is_the_wrapper() {
        assert_eq!(
            with_init("root=/dev/vda rw init=/lib/sd -- single", "/boot/psboot"),
            "root=/dev/vda rw psboot.init=/lib/sd init=/boot/psboot/init -- single"
        );
    }

    #[test]
    fn saved_vars_settable_at_runtime() {
        let var = |attr: u32, name: &str, data: &[u8]| {
            let mut v = (data.len() as u32).to_le_bytes().to_vec();
            v.extend(attr.to_le_bytes());
            v.extend([0; 8]);
            v.extend([0x24, 0xc3, 0xac, 0x7a, 0xc3, 0x7f, 0xf2, 0x47, 0x92, 0x1e, 0x44, 0x0e, 0xc6, 0x70, 0xfa, 0x9e]);
            name.encode_utf16().chain([0]).for_each(|c| v.extend(c.to_le_bytes()));
            v.extend(data);
            v.resize(v.len().next_multiple_of(8), 0);
            v
        };
        let mut b = vec![0; 8];
        b.extend(0x0161566966456255u64.to_le_bytes());
        b.extend([0; 8]);
        b.extend(var(7, "Boot0000", b"entry"));
        b.extend(var(3, "BsOnly", b"x"));
        b.extend(var(0x27, "Auth", b"x"));
        b.extend(var(7, "../../../etc/shadow", b"x"));
        b.extend(var(7, "BootOrder", &[0, 0]));
        let n = b.len() as u32;
        b[16..20].copy_from_slice(&n.to_le_bytes());
        let got = saved_vars(&b);
        let names: Vec<_> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["Boot0000-7aacc324-7fc3-47f2-921e-440ec670fa9e", "BootOrder-7aacc324-7fc3-47f2-921e-440ec670fa9e"]
        );
        assert_eq!(got[0].1, b"\x07\0\0\0entry");
    }

    #[test]
    fn no_secure_boot_state_from_a_disk() {
        let global = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
        let mut b = vec![];
        for (name, guid) in [
            ("PK", global),
            ("KEK", global),
            ("SecureBoot", global),
            ("SetupMode", global),
            ("db", "d719b2cb-3d3a-4596-a3bc-dad00e67656f"),
            ("dbx", "D719B2CB-3D3A-4596-A3BC-DAD00E67656F"),
            ("MokListRT", "605dab50-e046-4300-abb6-3dd810dd8b23"),
            ("SbatLevel", "605dab50-e046-4300-abb6-3dd810dd8b23"),
            ("BootOrder", global),
            ("LoaderEntryDefault", LOADER),
        ] {
            b = with_var(&b, name, guid, NV_BS_RT, Some(b"x"));
        }
        let names: Vec<_> = saved_vars(&b).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, [format!("BootOrder-{global}"), efivar::loader("LoaderEntryDefault")]);
    }

    #[test]
    fn a_variable_set_and_removed_in_the_file() {
        let g = "7aacc324-7fc3-47f2-921e-440ec670fa9e";
        let b = with_var(&with_var(&[], "A", g, 7, Some(b"one")), "B", g, 7, Some(b"two"));
        let b = with_var(&b, "A", g, 7, Some(b"three"));
        let names = |b: &[u8]| saved_vars(b).into_iter().map(|(n, v)| (n[..1].to_string(), v)).collect::<Vec<_>>();
        assert_eq!(names(&b), [("B".into(), b"\x07\0\0\0two".to_vec()), ("A".into(), b"\x07\0\0\0three".to_vec())]);
        // U-Boot checks the length and the CRC of what follows the header.
        assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()) as usize, b.len());
        assert_eq!(u32::from_le_bytes(b[20..24].try_into().unwrap()), gpt::crc32(&b[24..]));
        let b = with_var(&b, "B", g, 7, None);
        assert_eq!(names(&b), [("A".into(), b"\x07\0\0\0three".to_vec())]);
        assert_eq!(with_var(b"not U-Boot's", "A", g, 7, None).len(), 24);
    }

    #[test]
    fn the_subvolume_mounted() {
        let info = "22 1 0:21 / /sys rw - sysfs sysfs rw\n40 1 0:33 /@ /mnt ro - btrfs /dev/vda2 ro\n";
        assert_eq!(fs_root_in(info, Path::new("/mnt")).as_deref(), Some("/@"));
        assert_eq!(fs_root_in(info, Path::new("/sys")), None);
        assert_eq!(fs_root_in("41 1 0:33 /a\\040b /mnt ro - btrfs x ro\n", Path::new("/mnt")), None);
    }

    #[test]
    fn saver_follows_the_initrd() {
        let b = saver(b"script", "boot/psboot UUID=1234-ABCD", 5);
        assert_eq!(&b[..3], &[0; 3]);
        let d = std::env::temp_dir().join(format!("psboot-efi-saver-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("initrd"), b"07070").unwrap();
        cpio::append_to(&d.join("initrd"), &b, &d.join("out")).unwrap();
        let both = fs::read(d.join("out")).unwrap();
        assert_eq!((&both[..8], &both[8..]), (&b"07070\0\0\0"[..], &b[3..]));
        fs::remove_dir_all(&d).unwrap();
        let e = cpio::read(&b[3..]).unwrap();
        let file = |n: &str| e.iter().find(|e| e.name == n).map(|e| (e.mode, e.data));
        assert_eq!(file("usr/lib/psboot/efivars"), Some((cpio::FILE | 0o755, &b"script"[..])));
        let unit = file("etc/systemd/system/psboot-efivars-setup.service").unwrap().1;
        assert!(
            String::from_utf8_lossy(unit)
                .contains("ExecStart=/bin/sh /usr/lib/psboot/efivars setup boot/psboot UUID=1234-ABCD\n")
        );
        assert_eq!(
            file("etc/systemd/system/initrd.target.wants/psboot-efivars-setup.service"),
            Some((cpio::LINK | 0o777, &b"../psboot-efivars-setup.service"[..]))
        );
    }
}
