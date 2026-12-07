//! EFI programs that are not Linux, as systemd-boot offers them: a Type #1 entry's `efi` that names no UKI or its
//! `efi-next-boot`, and the ones found on their own (auto-osx, auto-efi-shell, auto-efi-default). psboot is
//! Linux and cannot start one: the firmware does after a restart, through a boot option of psboot's that
//! BootNext names, and verifies it as its Secure Boot has it.
use crate::{Picked, Place, Plugin, Power, Root, log, policy, reboot, title, ui};
use psboot_core::efivar::{self, GLOBAL, NV_BS_RT};
use psboot_core::{MNT, MNT_C, bls, disk, home, uki};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Its boot option's description: the one option, deleted when psboot starts again.
const MINE: &str = "EFI program (psboot)";
/// Why an entry for one is grey.
pub const NEEDS: &str = "needs UEFI firmware";

pub struct Programs;

/// One found on its own: systemd-boot's id and title for it, its icon, and its file on its device.
#[derive(Clone, Debug, PartialEq)]
struct Auto {
    id: &'static str,
    title: &'static str,
    icon: &'static str,
    dev: PathBuf,
    file: String,
}

/// Those of the scan under way, and of the last one.
static AUTO: Mutex<(Vec<Auto>, Vec<Auto>)> = Mutex::new((vec![], vec![]));

/// Whether the firmware can be told what to start next: not one psboot stands in for.
pub fn startable() -> bool {
    efivar::there() && !crate::uefi_stand_in()
}

/// Whether `file` is psboot: its stub says so (.sdmagic), as systemd-boot knows itself.
fn psboot(file: &Path) -> bool {
    let magic = psboot_core::open_file(file, 0).and_then(|mut f| uki::section(&mut f, 0, ".sdmagic", 256));
    magic.is_ok_and(|m| m.is_some_and(|m| m.starts_with(b"#### LoaderInfo: psboot")))
}

/// What systemd-boot finds on the file system of `dev` at `root`: macOS' loader; on psboot's `own` device the
/// EFI shell at the top and the loader for removable media, unless that is psboot or what started it (`images`,
/// as the firmware names them).
fn auto(dev: &Path, root: &Path, own: bool, images: &[String]) -> Vec<Auto> {
    let arch = bls::ARCH;
    let found = |id, title, icon, file: String| {
        root.join(&file).is_file().then(|| Auto { id, title, icon, dev: dev.into(), file })
    };
    let mut v: Vec<Auto> =
        found("auto-osx", "macOS", "macos", "System/Library/CoreServices/boot.efi".into()).into_iter().collect();
    if own {
        v.extend(found("auto-efi-shell", "EFI Shell", "efi-shell", format!("shell{arch}.efi")));
        let default = format!("EFI/BOOT/BOOT{arch}.efi");
        let plain = |p: &str| p.replace('\\', "/").trim_start_matches('/').to_lowercase();
        let started = images.iter().any(|i| plain(i) == plain(&default));
        if !started && !psboot(&root.join(&default)) && !psboot(&root.join(format!("EFI/BOOT/grub{arch}.efi"))) {
            v.extend(found("auto-efi-default", "EFI Default Loader", "disk", default));
        }
    }
    v
}

/// A hard drive device path node for a partition: its PARTUUID is a GPT partition's GUID, or an MBR disk's
/// signature and the number.
fn node(partuuid: &str, n: u32, start: u64, size: u64) -> Option<Vec<u8>> {
    let mut b = vec![4, 1, 42, 0];
    b.extend(n.to_le_bytes());
    b.extend(start.to_le_bytes());
    b.extend(size.to_le_bytes());
    match partuuid.len() {
        36 => b.extend(psboot_blk::gpt::guid_bytes(partuuid).into_iter().chain([2, 2])),
        11 => {
            b.extend(u32::from_str_radix(partuuid.get(..8)?, 16).ok()?.to_le_bytes());
            b.extend([0; 12].into_iter().chain([1, 1]));
        }
        _ => return None,
    }
    Some(b)
}

/// [`node`] of `dev`, as Linux knows it.
fn partition(dev: &Path) -> Option<Vec<u8>> {
    let sys = Path::new("/sys/class/block").join(dev.file_name()?);
    let uevent = fs::read_to_string(sys.join("uevent")).ok()?;
    let key = |k: &str| uevent.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
    let num = |f: &str| fs::read_to_string(sys.join(f)).ok()?.trim().parse::<u64>().ok();
    // Linux counts in 512 bytes, the firmware in the disk's blocks.
    let block = num("../queue/logical_block_size").filter(|&b| b >= 512).unwrap_or(512);
    node(key("PARTUUID")?, key("PARTN")?.parse().ok()?, num("start")? * 512 / block, num("size")? * 512 / block)
}

/// A boot option (EFI_LOAD_OPTION) that starts `file` on the partition of `node`, with `options` as the
/// image's load options.
fn option(node: &[u8], file: &str, options: &str) -> Vec<u8> {
    let name = efivar::utf16([&*format!("\\{}", file.trim_start_matches('/').replace('/', "\\"))]);
    let mut path = node.to_vec();
    path.extend([4, 4]);
    path.extend((name.len() as u16 + 4).to_le_bytes());
    path.extend(name);
    path.extend([0x7f, 0xff, 4, 0]);
    let mut b = 1u32.to_le_bytes().to_vec();
    b.extend((path.len() as u16).to_le_bytes());
    b.extend(efivar::utf16([MINE]));
    b.extend(path);
    if !options.is_empty() {
        b.extend(efivar::utf16([options]));
    }
    b
}

/// The firmware's boot options: the number of each Boot####, and its variable.
fn boots() -> Vec<(u16, PathBuf)> {
    let number = |name: &str| {
        let hex = name.strip_prefix("Boot")?.strip_suffix(GLOBAL)?.strip_suffix('-')?;
        u16::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 4)
    };
    let all = fs::read_dir(efivar::path("")).into_iter().flatten().flatten();
    all.filter_map(|e| Some((number(e.file_name().to_str()?)?, e.path()))).collect()
}

/// Deletes psboot's boot option, which started a program the last time.
fn forget() {
    for (n, path) in boots() {
        // After the variable's attributes, the option's and its path's length.
        let mine = fs::read(&path).is_ok_and(|v| v.get(10..).is_some_and(|d| d.starts_with(&efivar::utf16([MINE]))));
        if mine && let Err(e) = efivar::unset(&path) {
            log!("cannot delete Boot{n:04X}: {e}");
        }
    }
}

/// Has the firmware start `file` of `dev`, which is mounted on `root`, with `options` next, and restarts.
/// Returns why not: Secure Boot would refuse it, for one.
pub fn start(title: &str, dev: &Path, root: &Path, file: &str, options: &str) -> String {
    if !startable() {
        return format!("{title}: an EFI program that is not Linux {NEEDS}");
    }
    let Some(node) = partition(dev) else { return format!("{title}: the firmware cannot name {}", dev.display()) };
    let image = || psboot_core::read_all(psboot_core::open_file(&root.join(file), 0)?, psboot_core::room());
    if policy().locked
        && let Err(e) = image().and_then(|b| psboot_sig::pe::verify(&b))
    {
        return format!("Secure Boot refused {file} of {}: {e}", dev.display());
    }
    forget();
    let taken: Vec<u16> = boots().into_iter().map(|b| b.0).collect();
    let Some(n) = (0..=u16::MAX).find(|n| !taken.contains(n)) else { return format!("{title}: no Boot#### is free") };
    let set = |name: &str, data: &[u8]| {
        let value = [&NV_BS_RT.to_le_bytes()[..], data].concat();
        efivar::set(&efivar::path(&efivar::name(name, GLOBAL)), &value).map_err(|e| format!("{title}: {name}: {e}"))
    };
    let next = set(&format!("Boot{n:04X}"), &option(&node, file, options));
    if let Err(e) = next.and_then(|()| set("BootNext", &n.to_le_bytes())) {
        return e;
    }
    log!("booting {title} on {}: Boot{n:04X} next, after a restart", dev.display());
    reboot(Power::Restart)
}

impl Plugin for Programs {
    fn name(&self) -> &'static str {
        "programs"
    }

    fn scanning(&self, dev: &Path, root: &Path) {
        if !startable() {
            return;
        }
        let images: Vec<String> =
            ["StubImageIdentifier", "LoaderImageIdentifier"].into_iter().filter_map(efivar::text).collect();
        let new = auto(dev, root, home::is(dev), &images);
        // The first of each, as systemd-boot has one of each.
        let found = &mut AUTO.lock().unwrap().0;
        for a in new {
            if !found.iter().any(|f| f.id == a.id) {
                found.push(a);
            }
        }
    }

    fn scanned(&self, _roots: &[Root]) {
        let mut a = AUTO.lock().unwrap();
        a.1 = std::mem::take(&mut a.0);
        a.1.sort_by_key(|f| ["auto-osx", "auto-efi-shell", "auto-efi-default"].iter().position(|id| *id == f.id));
        if startable() {
            forget();
        }
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Entries {
            return vec![];
        }
        let item = |a: &Auto| ui::Item {
            id: a.id.into(),
            title: a.title.into(),
            look: ui::Look::system(a.icon, a.title, ui::accent::SYSTEM),
            ..Default::default()
        };
        AUTO.lock().unwrap().1.iter().map(item).collect()
    }

    fn picked(&self, _place: Place, n: usize) -> Picked {
        let Some(a) = AUTO.lock().unwrap().1.get(n).cloned() else { return Picked::Nothing };
        let why = match crate::mount(&a.dev) {
            Ok(()) => start(a.title, &a.dev, Path::new(MNT), &a.file, ""),
            Err(e) => format!("cannot mount {}: {e}", a.dev.display()),
        };
        disk::umount(MNT_C);
        ui::tell(title(), &format!("Cannot start {}", a.title), &why);
        Picked::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_on_their_own() {
        let d = std::env::temp_dir().join(format!("psboot-programs-{}", std::process::id()));
        let (arch, dev) = (bls::ARCH, Path::new("/dev/sda1"));
        let (shell, default) = (format!("shell{arch}.efi"), format!("EFI/BOOT/BOOT{arch}.efi"));
        let osx = "System/Library/CoreServices/boot.efi";
        for f in [&shell, &default, osx] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), "MZ").unwrap();
        }
        let ids = |own, images: &[&str]| -> Vec<&str> {
            let images: Vec<String> = images.iter().map(|i| i.to_string()).collect();
            auto(dev, &d, own, &images).iter().map(|a| a.id).collect()
        };
        // The shell and the default loader only on psboot's own device; macOS' loader wherever it is.
        assert_eq!(ids(true, &[]), ["auto-osx", "auto-efi-shell", "auto-efi-default"]);
        assert_eq!(ids(false, &[]), ["auto-osx"]);
        assert_eq!(auto(dev, &d, true, &[])[1].file, shell);
        // Not the default loader that is what started psboot, or psboot.
        let mine = format!("\\EFI\\BOOT\\BOOT{}.EFI", arch.to_uppercase());
        assert_eq!(ids(true, &["\\EFI\\Linux\\psboot.efi", &mine]), ["auto-osx", "auto-efi-shell"]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_boot_option() {
        let gpt = node("6b6f6f74-0000-4000-8000-000000000001", 2, 2048, 4096).unwrap();
        assert_eq!(gpt.len(), 42);
        assert_eq!(gpt[..12], [4, 1, 42, 0, 2, 0, 0, 0, 0, 8, 0, 0]);
        assert_eq!(
            gpt[16..],
            [0, 16, 0, 0, 0, 0, 0, 0, 0x74, 0x6f, 0x6f, 0x6b, 0, 0, 0, 0x40, 0x80, 0, 0, 0, 0, 0, 0, 1, 2, 2]
        );
        let mbr = node("1a2b3c4d-01", 1, 63, 1000).unwrap();
        assert_eq!((mbr.len(), &mbr[24..28], &mbr[40..]), (42, &[0x4d, 0x3c, 0x2b, 0x1a][..], &[1, 1][..]));
        assert_eq!(node("LABEL", 1, 0, 0), None);
        // Active; its path's length; the description; the partition, the file, the end; the options.
        let o = option(&gpt, "/tools/a.efi", "-x");
        let desc = efivar::utf16([MINE]);
        let file = efivar::utf16(["\\tools\\a.efi"]);
        assert_eq!(o[..6], [1, 0, 0, 0, (42 + 4 + file.len() + 4) as u8, 0]);
        assert_eq!(o[6..6 + desc.len()], desc);
        let path = &o[6 + desc.len()..];
        assert_eq!((&path[..42], &path[42..46]), (&gpt[..], &[4, 4, file.len() as u8 + 4, 0][..]));
        assert_eq!(path[46 + file.len()..], [&[0x7f, 0xff, 4, 0][..], &efivar::utf16(["-x"])].concat());
        assert!(option(&gpt, "a.efi", "").ends_with(&[0x7f, 0xff, 4, 0]));
    }
}
