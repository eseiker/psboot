//! psboot's own directory, as GRUB's prefix: `psboot` at the top of the partition its image was started from, as
//! the Boot Loader Interface's variables name it, or what `psboot.dir=<spec>[:<dir>]` on the kernel command line
//! names (no `<dir>`: `psboot` at the top of `<spec>`).
use crate::{disk, efivar, log};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// Its directory at the top of its partition.
const TOP: &str = "psboot";

struct Home {
    /// By [`set`]: not looked for.
    given: bool,
    /// The device, and the directory on it.
    at: Option<(PathBuf, PathBuf)>,
}

static HOME: Mutex<Home> = Mutex::new(Home { given: false, at: None });

/// `dir` on `dev`, exactly, as a plugin knows it.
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

/// Its directory on `dev`, which is mounted on `root`, when that is its device and no part of the directory
/// that is there is a link or a file.
pub fn on(dev: &Path, root: &Path) -> Option<PathBuf> {
    let h = HOME.lock().unwrap();
    let (_, dir) = h.at.as_ref().filter(|a| a.0 == dev)?;
    plain(root, dir).then(|| dir.clone())
}

fn plain(root: &Path, dir: &Path) -> bool {
    let mut p = root.to_path_buf();
    dir.components().all(|c| {
        p.push(c);
        fs::symlink_metadata(&p).map_or(true, |m| m.is_dir())
    })
}

fn place() -> Option<(String, PathBuf)> {
    crate::efivarfs();
    place_in(&crate::kernel_cmdline(), Path::new(crate::text(crate::EFIVARS)))
}

/// Its file system as psboot.root= names one, and the directory on it: the option on `kernel`, the kernel's own
/// command line (empty: none), else the partition the variables in `vars` name.
fn place_in(kernel: &str, vars: &Path) -> Option<(String, PathBuf)> {
    if let Some(v) = crate::option_in(kernel, "dir") {
        let (spec, dir) = v.split_once(':').map_or((v.as_str(), Path::new(TOP)), |(s, d)| (s, Path::new(d)));
        return (!spec.is_empty()).then(|| (spec.into(), clean(dir)));
    }
    // PartMBR is psboot-stub's own: an MBR disk's partition, as Linux's PARTUUID has it.
    let parts = [
        ("StubDevicePartUUID", efivar::LOADER),
        ("StubDevicePartMBR", efivar::PSBOOT),
        ("LoaderDevicePartUUID", efivar::LOADER),
    ];
    let part = parts.iter().find_map(|(part, guid)| text(vars, &format!("{part}-{guid}")))?;
    Some((format!("PARTUUID={part}"), TOP.into()))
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
    fn psboot_on_the_stubs_partition_then_the_loaders_unless_the_option() {
        let d = std::env::temp_dir().join(format!("psboot-home-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let at = |spec: &str, dir: &str| Some((spec.to_string(), PathBuf::from(dir)));
        assert_eq!(place_in("quiet", &d), None);
        // The image's own path does not matter.
        var(&d, "LoaderImageIdentifier", "\\EFI\\systemd\\systemd-bootx64.efi");
        assert_eq!(place_in("quiet", &d), None);
        var(&d, "LoaderDevicePartUUID", "6B6F6F74-0000-4000-8000-000000000001");
        assert_eq!(place_in("quiet", &d), at("PARTUUID=6B6F6F74-0000-4000-8000-000000000001", "psboot"));
        // Under the loader's GUID it is not psboot-stub's.
        var(&d, "StubDevicePartMBR", "1a2b3c4d-01");
        assert_eq!(place_in("", &d), at("PARTUUID=6B6F6F74-0000-4000-8000-000000000001", "psboot"));
        var_in(&d, &format!("StubDevicePartMBR-{}", efivar::PSBOOT), "5e6f7a8b-02");
        assert_eq!(place_in("", &d), at("PARTUUID=5e6f7a8b-02", "psboot"));
        var(&d, "StubDevicePartUUID", "6b6f6f74-0000-4000-8000-000000000002");
        var(&d, "StubImageIdentifier", "\\EFI\\Linux\\psboot.efi");
        assert_eq!(place_in("", &d), at("PARTUUID=6b6f6f74-0000-4000-8000-000000000002", "psboot"));
        // The option's directory exactly, else psboot at the top of its file system.
        assert_eq!(place_in("psboot.dir=LABEL=BOOT:/boot/psboot/ quiet", &d), at("LABEL=BOOT", "boot/psboot"));
        assert_eq!(place_in("psboot.dir=LABEL=BOOT:EFI/../own", &d), at("LABEL=BOOT", "EFI/own"));
        assert_eq!(place_in("psboot.dir=LABEL=BOOT:/", &d), at("LABEL=BOOT", ""));
        assert_eq!(place_in("psboot.dir=UUID=1 psboot.dir=/dev/sda1", &d), at("/dev/sda1", "psboot"));
        assert_eq!(place_in("psboot.dir=", &d), None);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn one_directory_through_no_link() {
        let d = std::env::temp_dir().join(format!("psboot-home-on-{}", std::process::id()));
        fs::create_dir_all(d.join("EFI/psboot")).unwrap();
        fs::create_dir_all(d.join("real")).unwrap();
        let dev = Path::new("/dev/psboot-test");
        let on = |dir: &str| {
            set(dev.into(), dir.into());
            super::on(dev, &d)
        };
        // Not yet there: save makes it.
        assert_eq!(on("psboot"), Some("psboot".into()));
        fs::create_dir_all(d.join("psboot")).unwrap();
        assert_eq!(on("psboot"), Some("psboot".into()));
        assert_eq!(on("/EFI/psboot"), Some("EFI/psboot".into()));
        assert_eq!(on(""), Some("".into()));
        std::os::unix::fs::symlink("real", d.join("link")).unwrap();
        assert_eq!(on("link"), None);
        assert_eq!(on("link/psboot"), None);
        fs::write(d.join("file"), "").unwrap();
        assert_eq!(on("file/psboot"), None);
        assert_eq!(super::on(Path::new("/dev/other"), &d), None);
        *HOME.lock().unwrap() = Home { given: false, at: None };
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn no_option_from_a_disk() {
        crate::config::once("psboot.dir=LABEL=other");
        assert_eq!(crate::option("dir").as_deref(), Some("LABEL=other"));
        assert_eq!(place_in(&crate::kernel_cmdline(), Path::new("/nonexistent")), None);
    }
}
