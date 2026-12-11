//! psboot's own directories on the disks: the one its image was started from, as the Boot Loader Interface's
//! variables or `psboot.dir=<spec>[:<dir>]` on the kernel command line name it, and `psboot` at its top.
use crate::{disk, efivar, log};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

struct Home {
    /// By [`set`]: not looked for.
    given: bool,
    /// The device, and the directory on it.
    at: Option<(PathBuf, PathBuf)>,
}

static HOME: Mutex<Home> = Mutex::new(Home { given: false, at: None });

pub fn set(dev: PathBuf, dir: PathBuf) {
    *HOME.lock().unwrap() = Home { given: true, at: Some((dev, clean(&dir))) };
}

/// Whether the block device `name` (`sda`, `sda2`) is on the disk psboot's image was started from, as far as that
/// is known; not while it is being looked for.
pub fn started_from(name: &str) -> bool {
    let Ok(h) = HOME.try_lock() else { return false };
    let disk = |n: &str| psboot_blk::root::disk_of(n);
    h.at.as_ref().and_then(|(dev, _)| dev.file_name()?.to_str()).is_some_and(|dev| disk(dev) == disk(name))
}

/// Whether `dev` is its device.
pub fn is(dev: &Path) -> bool {
    HOME.lock().unwrap().at.as_ref().is_some_and(|a| a.0 == dev)
}

/// Looks for its device, before the disks are scanned, unless it was [`set`].
pub fn find() {
    static PLACE: OnceLock<Option<(String, PathBuf)>> = OnceLock::new();
    static MISSED: AtomicBool = AtomicBool::new(false);
    let mut h = HOME.lock().unwrap();
    if h.given {
        return;
    }
    let Some((spec, dir)) = PLACE.get_or_init(place) else { return };
    let at = disk::node(spec).map(|dev| (dev, dir.clone()));
    match &at {
        Some((dev, dir)) if at != h.at => log!("its directory: /{} on {}", dir.display(), dev.display()),
        Some(_) => {}
        None if h.at.is_some() || !MISSED.swap(true, Ordering::Relaxed) => {
            log!("no {spec}, which its directory is on")
        }
        None => {}
    }
    h.at = at;
}

/// Its directories on `dev`, which is mounted on `root`, when that is its device: the image's, then
/// `psboot` at the top, as far as they are there, reached through no link.
pub fn on(dev: &Path, root: &Path) -> Vec<PathBuf> {
    let h = HOME.lock().unwrap();
    let Some((_, dir)) = h.at.as_ref().filter(|a| a.0 == dev) else { return vec![] };
    let top = Path::new("psboot");
    let dirs = [Some(dir.as_path()), (!dir.as_os_str().eq_ignore_ascii_case(top)).then_some(top)];
    dirs.into_iter().flatten().filter(|d| plain(root, d)).map(PathBuf::from).collect()
}

fn plain(root: &Path, dir: &Path) -> bool {
    let mut p = root.to_path_buf();
    dir.components().all(|c| {
        p.push(c);
        fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir())
    })
}

fn place() -> Option<(String, PathBuf)> {
    crate::efivarfs();
    place_in(&crate::kernel_cmdline(), Path::new(crate::text(crate::EFIVARS)), Path::new(CHOSEN))
}

/// The DeviceTree's /chosen.
const CHOSEN: &str = "/proc/device-tree/chosen";

/// Its file system as psboot.root= names one, and the directory: the option on `kernel`, the kernel's own
/// command line (empty: none), else the variables in `vars`, else the ESP m1n1 names in `chosen` on Apple
/// silicon, whose U-Boot starts EFI/BOOT's image there: for when Linux has no variables.
fn place_in(kernel: &str, vars: &Path, chosen: &Path) -> Option<(String, PathBuf)> {
    if let Some(v) = crate::option_in(kernel, "dir") {
        let (spec, dir) = v.split_once(':').unwrap_or((&v, ""));
        return (!spec.is_empty()).then(|| (spec.into(), clean(Path::new(dir))));
    }
    // PartMBR is psboot-stub's own: an MBR disk's partition, as Linux's PARTUUID has it. Older stubs set it under the
    // loader's GUID: read there too, for a release.
    let pairs = [
        ("StubDevicePartUUID", efivar::LOADER, "Stub"),
        ("StubDevicePartMBR", efivar::PSBOOT, "Stub"),
        ("StubDevicePartMBR", efivar::LOADER, "Stub"),
        ("LoaderDevicePartUUID", efivar::LOADER, "Loader"),
    ];
    pairs
        .iter()
        .find_map(|(part, guid, who)| {
            let part = text(vars, &format!("{part}-{guid}"))?;
            let image =
                clean(Path::new(&text(vars, &efivar::loader(&format!("{who}ImageIdentifier")))?.replace('\\', "/")));
            Some((format!("PARTUUID={part}"), image.parent()?.into()))
        })
        .or_else(|| {
            let part = fs::read(chosen.join("asahi,efi-system-partition")).ok()?;
            let part = std::str::from_utf8(&part).ok()?.trim_end_matches('\0');
            (!part.is_empty()).then(|| (format!("PARTUUID={part}"), PathBuf::from("EFI/BOOT")))
        })
}

/// A path for below a mount point: no `/` first, no `..`.
fn clean(path: &Path) -> PathBuf {
    path.components().filter(|c| matches!(c, Component::Normal(_))).collect()
}

/// A variable's text, by its efivarfs name, from the efivarfs at `vars`.
fn text(vars: &Path, name: &str) -> Option<String> {
    efivar::decode(&fs::read(vars.join(name)).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(vars: &Path, name: &str, text: &str) {
        var_in(vars, &efivar::loader(name), text);
    }

    /// By its efivarfs name.
    fn var_in(vars: &Path, file: &str, text: &str) {
        let mut b = vec![6, 0, 0, 0];
        text.encode_utf16().chain([0]).for_each(|c| b.extend(c.to_le_bytes()));
        fs::write(vars.join(file), b).unwrap();
    }

    #[test]
    fn the_stub_then_the_loader_unless_the_option() {
        let d = std::env::temp_dir().join(format!("psboot-home-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let at = |spec: &str, dir: &str| Some((spec.to_string(), PathBuf::from(dir)));
        let none = Path::new("/nonexistent");
        assert_eq!(place_in("quiet", &d, none), None);
        // Apple silicon: no variables, m1n1's ESP.
        let chosen = d.join("chosen");
        fs::create_dir_all(&chosen).unwrap();
        assert_eq!(place_in("quiet", &d, &chosen), None);
        fs::write(chosen.join("asahi,efi-system-partition"), "0dd2a1f3-5c4b-4e2a-9b1c-1234567890ab\0").unwrap();
        assert_eq!(place_in("quiet", &d, &chosen), at("PARTUUID=0dd2a1f3-5c4b-4e2a-9b1c-1234567890ab", "EFI/BOOT"));
        var(&d, "LoaderDevicePartUUID", "6B6F6F74-0000-4000-8000-000000000001");
        assert_eq!(place_in("quiet", &d, none), None);
        var(&d, "LoaderImageIdentifier", "\\EFI\\systemd\\systemd-bootx64.efi");
        assert_eq!(place_in("quiet", &d, &chosen), at("PARTUUID=6B6F6F74-0000-4000-8000-000000000001", "EFI/systemd"));
        // Half of the stub's: still the loader's.
        var(&d, "StubImageIdentifier", "\\psboot.efi");
        assert_eq!(place_in("", &d, none).unwrap().1, Path::new("EFI/systemd"));
        // An older stub's, under the loader's GUID, then the one under psboot's.
        var(&d, "StubDevicePartMBR", "1a2b3c4d-01");
        assert_eq!(place_in("", &d, none), at("PARTUUID=1a2b3c4d-01", ""));
        var_in(&d, &format!("StubDevicePartMBR-{}", efivar::PSBOOT), "5e6f7a8b-02");
        assert_eq!(place_in("", &d, none), at("PARTUUID=5e6f7a8b-02", ""));
        var(&d, "StubDevicePartUUID", "6b6f6f74-0000-4000-8000-000000000002");
        assert_eq!(place_in("", &d, none), at("PARTUUID=6b6f6f74-0000-4000-8000-000000000002", ""));
        var(&d, "StubImageIdentifier", "\\EFI\\Linux/..\\psboot.efi");
        assert_eq!(place_in("", &d, none).unwrap().1, Path::new("EFI/Linux"));
        assert_eq!(place_in("psboot.dir=LABEL=BOOT:/boot/psboot/ quiet", &d, none), at("LABEL=BOOT", "boot/psboot"));
        assert_eq!(place_in("psboot.dir=UUID=1 psboot.dir=/dev/sda1", &d, none), at("/dev/sda1", ""));
        assert_eq!(place_in("psboot.dir=", &d, none), None);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_directory_then_psboot_at_the_top() {
        let d = std::env::temp_dir().join(format!("psboot-home-on-{}", std::process::id()));
        fs::create_dir_all(d.join("EFI/psboot")).unwrap();
        fs::create_dir_all(d.join("real")).unwrap();
        let dev = Path::new("/dev/psboot-test");
        let on = |dir: &str| {
            set(dev.into(), dir.into());
            super::on(dev, &d)
        };
        assert_eq!(on("/EFI/psboot"), [Path::new("EFI/psboot")]);
        fs::create_dir_all(d.join("psboot")).unwrap();
        assert_eq!(on("EFI/psboot"), [Path::new("EFI/psboot"), Path::new("psboot")]);
        assert_eq!(on("EFI/none"), [Path::new("psboot")]);
        assert_eq!(on("psboot"), [Path::new("psboot")]);
        assert_eq!(on(""), [Path::new(""), Path::new("psboot")]);
        std::os::unix::fs::symlink("real", d.join("link")).unwrap();
        assert_eq!(on("link"), [Path::new("psboot")]);
        assert!(super::on(Path::new("/dev/other"), &d).is_empty());
        *HOME.lock().unwrap() = Home { given: false, at: None };
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn no_option_from_a_disk() {
        crate::config::once("psboot.dir=LABEL=other");
        assert_eq!(crate::option("dir").as_deref(), Some("LABEL=other"));
        let none = Path::new("/nonexistent");
        assert_eq!(place_in(&crate::kernel_cmdline(), none, none), None);
    }
}
