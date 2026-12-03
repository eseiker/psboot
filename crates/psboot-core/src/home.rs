//! psboot's own directories, the only ones on the disks it reads for itself: its config here, and what
//! psboot_psb takes. They are the directory its image was started from, named by the boot loader
//! interface's EFI variables (the stub's, with psboot-stub's own for a partition of an MBR disk, else the
//! loader's), and `psboot` at the top of that file system.
//! `psboot.dir=<spec>[:<dir>]` names the first instead, and where there are no variables (no UEFI, an image
//! from memory); it counts on the kernel's own command line only, as a disk would name itself. A machine
//! that knows better [`set`]s it.
use crate::{disk, log};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The boot loader interface's variables.
const LOADER: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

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

/// Looks for its device, before the disks are scanned, unless it was [`set`].
pub fn find() {
    static PLACE: OnceLock<Option<(String, PathBuf)>> = OnceLock::new();
    let mut h = HOME.lock().unwrap();
    if h.given {
        return;
    }
    let Some((spec, dir)) = PLACE.get_or_init(place) else { return };
    let at = disk::node(spec).map(|dev| (dev, dir.clone()));
    match &at {
        Some((dev, dir)) if at != h.at => log!("its directory: /{} on {}", dir.display(), dev.display()),
        Some(_) => {}
        None => log!("no {spec}, which its directory is on"),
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
    place_in(&crate::kernel_cmdline(), Path::new("/sys/firmware/efi/efivars"))
}

/// Its file system as psboot.root= names one, and the directory: the option on `kernel`, the kernel's own
/// command line (empty: none), else the variables in `vars`.
fn place_in(kernel: &str, vars: &Path) -> Option<(String, PathBuf)> {
    if let Some(v) = crate::option_in(kernel, "dir") {
        let (spec, dir) = v.split_once(':').unwrap_or((&v, ""));
        return (!spec.is_empty()).then(|| (spec.into(), clean(Path::new(dir))));
    }
    // PartMBR is psboot-stub's own: an MBR disk's partition, as Linux's PARTUUID has it.
    let pairs = [("StubDevicePartUUID", "Stub"), ("StubDevicePartMBR", "Stub"), ("LoaderDevicePartUUID", "Loader")];
    pairs.iter().find_map(|(part, who)| {
        let part = text(vars, part)?;
        let image = clean(Path::new(&text(vars, &format!("{who}ImageIdentifier"))?.replace('\\', "/")));
        Some((format!("PARTUUID={part}"), image.parent()?.into()))
    })
}

/// A path for below a mount point: no `/` first, no `..`.
fn clean(path: &Path) -> PathBuf {
    path.components().filter(|c| matches!(c, Component::Normal(_))).collect()
}

/// A variable's text: UTF-16 up to its NUL, after the attributes efivarfs puts first.
fn text(vars: &Path, name: &str) -> Option<String> {
    let b = fs::read(vars.join(format!("{name}-{LOADER}"))).ok()?;
    let w = b.get(4..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    Some(String::from_utf16_lossy(&w.take_while(|&c| c != 0).collect::<Vec<_>>())).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(vars: &Path, name: &str, text: &str) {
        let mut b = vec![6, 0, 0, 0];
        text.encode_utf16().chain([0]).for_each(|c| b.extend(c.to_le_bytes()));
        fs::write(vars.join(format!("{name}-{LOADER}")), b).unwrap();
    }

    #[test]
    fn the_stub_then_the_loader_unless_the_option() {
        let d = std::env::temp_dir().join(format!("psboot-home-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let at = |spec: &str, dir: &str| Some((spec.to_string(), PathBuf::from(dir)));
        assert_eq!(place_in("quiet", &d), None);
        var(&d, "LoaderDevicePartUUID", "6B6F6F74-0000-4000-8000-000000000001");
        assert_eq!(place_in("quiet", &d), None);
        var(&d, "LoaderImageIdentifier", "\\EFI\\systemd\\systemd-bootx64.efi");
        assert_eq!(place_in("quiet", &d), at("PARTUUID=6B6F6F74-0000-4000-8000-000000000001", "EFI/systemd"));
        // Half of the stub's: still the loader's.
        var(&d, "StubImageIdentifier", "\\psboot.efi");
        assert_eq!(place_in("", &d).unwrap().1, Path::new("EFI/systemd"));
        var(&d, "StubDevicePartMBR", "1a2b3c4d-01");
        assert_eq!(place_in("", &d), at("PARTUUID=1a2b3c4d-01", ""));
        var(&d, "StubDevicePartUUID", "6b6f6f74-0000-4000-8000-000000000002");
        assert_eq!(place_in("", &d), at("PARTUUID=6b6f6f74-0000-4000-8000-000000000002", ""));
        var(&d, "StubImageIdentifier", "\\EFI\\Linux/..\\psboot.efi");
        assert_eq!(place_in("", &d).unwrap().1, Path::new("EFI/Linux"));
        assert_eq!(place_in("psboot.dir=LABEL=BOOT:/boot/psboot/ quiet", &d), at("LABEL=BOOT", "boot/psboot"));
        assert_eq!(place_in("psboot.dir=UUID=1 psboot.dir=/dev/sda1", &d), at("/dev/sda1", ""));
        assert_eq!(place_in("psboot.dir=", &d), None);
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
        assert_eq!(place_in(&crate::kernel_cmdline(), Path::new("/nonexistent")), None);
    }
}
