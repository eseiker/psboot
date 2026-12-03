//! `config` in the first of psboot's directories ([`crate::home`]) that has one: kernel command line words
//! that come after the kernel's own, so they win. The menu's `set` and `unset` change them for this boot,
//! `save` writes them.
use crate::disk::{mount_at, umount};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Below a root (its /boot/psboot): what a booted system leaves for psboot, `once` here.
pub const DIR: &str = "boot/psboot";

/// The file system's device, the file on it, and the words.
static CONFIG: Mutex<Option<(PathBuf, PathBuf, Vec<String>)>> = Mutex::new(None);
/// Words for this boot only, from the root's [`DIR`]/once; after the file's, so they win.
static ONCE: Mutex<Vec<String>> = Mutex::new(Vec::new());

const NONE: &str = "psboot's directory was not found";

fn key(w: &str) -> &str {
    w.split_once('=').map_or(w, |(k, _)| k)
}

/// psboot's directories are `dirs` on `dev`, which is mounted on `root`: the first config in them, else one
/// to write in the first, the first time.
pub fn found(dev: &Path, root: &Path, dirs: &[PathBuf]) {
    let mut c = CONFIG.lock().unwrap();
    let files = || dirs.iter().map(|d| d.join("config"));
    let there = |f: &PathBuf| fs::symlink_metadata(root.join(f)).is_ok_and(|m| m.is_file());
    if let (None, Some(file)) = (&*c, files().find(there).or_else(|| files().next())) {
        let text = crate::read_text(root.join(&file), 64 << 10).unwrap_or_default();
        *c = Some((dev.into(), file, text.split_whitespace().map(String::from).collect()));
    }
}

pub fn words() -> Vec<String> {
    CONFIG.lock().unwrap().as_ref().map(|c| c.2.clone()).unwrap_or_default()
}

/// In place of a word with the same key, else at the end.
fn put(ws: &mut Vec<String>, w: &str) {
    match ws.iter_mut().find(|x| key(x) == key(w)) {
        Some(x) => *x = w.into(),
        None => ws.push(w.into()),
    }
}

pub fn set(w: &str) -> Result<(), String> {
    let mut c = CONFIG.lock().unwrap();
    let (_, _, ws) = c.as_mut().ok_or(NONE)?;
    put(ws, w);
    Ok(())
}

/// A word for this boot only; `save` leaves it out.
pub fn once(w: &str) {
    put(&mut ONCE.lock().unwrap(), w);
}

pub fn once_words() -> Vec<String> {
    ONCE.lock().unwrap().clone()
}

pub fn unset(k: &str) -> bool {
    let mut c = CONFIG.lock().unwrap();
    let Some((_, _, ws)) = c.as_mut() else { return false };
    let n = ws.len();
    ws.retain(|x| key(x) != k);
    ws.len() != n
}

/// Writes the file; returns it and its device.
pub fn save() -> io::Result<(PathBuf, PathBuf)> {
    let c = CONFIG.lock().unwrap();
    let (dev, file, ws) = c.as_ref().ok_or_else(|| io::Error::other(NONE))?;
    let at = "/run/psboot-config";
    fs::create_dir_all(at)?;
    mount_at(dev, at, 0)?;
    let r = fs::write(Path::new(at).join(file), ws.join(" ") + "\n");
    unsafe { libc::sync() };
    umount(c"/run/psboot-config");
    r.map(|()| (file.clone(), dev.clone()))
}

/// [`DIR`]/once: arguments for one boot only, which the booted system can write
/// when the boot loader's command line is out of its reach. Removed (and
/// synced) before they are used, so a boot they break is not tried again.
pub fn take_once(root: &Path) -> Option<String> {
    let path = root.join(DIR).join("once");
    let args = crate::read_text(&path, 64 << 10).ok()?;
    if let Err(e) = writable(root, || fs::remove_file(&path)) {
        crate::log!("cannot remove {} ({e}); not using it", path.display());
        return None;
    }
    unsafe { libc::sync() };
    Some(args.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Runs `f` with `root` mounted read-write, when it is mounted read-only.
fn writable(root: &Path, f: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let at = CString::new(root.as_os_str().as_bytes())?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(at.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if st.f_flag & libc::ST_RDONLY == 0 {
        return f();
    }
    // A remount without them would take them off.
    const KEPT: libc::c_ulong = libc::MS_REMOUNT | libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC;
    let remount = |flags| {
        let r = unsafe { libc::mount(std::ptr::null(), at.as_ptr(), std::ptr::null(), KEPT | flags, std::ptr::null()) };
        if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    };
    remount(0)?;
    let r = f();
    remount(libc::MS_RDONLY)?;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        let d = std::env::temp_dir().join(format!("psboot-config-{}", std::process::id()));
        fs::create_dir_all(d.join("psboot")).unwrap();
        fs::write(d.join("psboot/config"), "psboot.menu=3 quiet\n").unwrap();
        found(Path::new("/dev/none"), &d, &[]);
        found(Path::new("/dev/esp"), &d, &["EFI/psboot".into(), "psboot".into()]);
        found(Path::new("/dev/other"), &d, &["".into()]);
        fs::remove_dir_all(&d).unwrap();
        assert_eq!(CONFIG.lock().unwrap().as_ref().unwrap().1, Path::new("psboot/config"));
        set("psboot.menu=5").unwrap();
        set("amdgpu.dc=1").unwrap();
        assert!(unset("quiet") && !unset("quiet"));
        assert_eq!(super::words(), ["psboot.menu=5", "amdgpu.dc=1"]);
    }

    #[test]
    fn once_is_used_once() {
        let d = std::env::temp_dir().join(format!("psboot-once-{}", std::process::id()));
        fs::create_dir_all(d.join(DIR)).unwrap();
        fs::write(d.join(DIR).join("once"), "psboot.uefi=1\n uboot.stop=efi\n").unwrap();
        assert_eq!(take_once(&d).as_deref(), Some("psboot.uefi=1 uboot.stop=efi"));
        assert_eq!(take_once(&d), None);
        fs::remove_dir_all(&d).unwrap();
    }
}
