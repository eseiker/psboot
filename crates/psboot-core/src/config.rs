//! `config` in the first of psboot's directories ([`crate::home`]) that has one: kernel command line words
//! that come after the kernel's own, so they win. The menu's `set` and `unset` change them for this boot,
//! `save` writes them.
use crate::disk::{KEPT, mount_at, sys_mount, umount};
use crate::text;
use std::ffi::{CStr, CString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Below a root's /boot: what a booted system leaves for psboot, `once` here.
pub const DIR: &str = "psboot";

/// [`DIR`] below the file system on `root`: in its boot directory. That is the file system itself on any
/// partition mounted as /boot (an ESP, an XBOOTLDR, a distribution's own): one with no boot directory of its
/// own (a `boot -> .` link is none), or with EFI or loader at the top.
pub fn dir(root: &Path) -> String {
    let boot = fs::symlink_metadata(root.join("boot")).is_ok_and(|m| m.is_dir());
    let part = !boot || ["EFI", "loader"].iter().any(|d| root.join(d).is_dir());
    if part { DIR.into() } else { format!("boot/{DIR}") }
}

struct Config {
    /// The file system's device, and the file on it.
    dev: PathBuf,
    file: PathBuf,
    words: Vec<String>,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
/// Words for this boot only, from the root's [`DIR`]/once; after the file's, so they win.
static ONCE: Mutex<Vec<String>> = Mutex::new(Vec::new());

const NONE: &str = "psboot's directory was not found";
/// The most bytes of config or once.
const FILE_MAX: u64 = 64 << 10;

/// Where its file system is mounted to write the file.
const AT: &CStr = c"/run/psboot-config";

/// A command line word's key, and its value when it has one.
pub fn key_value(w: &str) -> (&str, Option<&str>) {
    w.split_once('=').map_or((w, None), |(k, v)| (k, Some(v)))
}

/// A command line word's key.
pub fn key(w: &str) -> &str {
    key_value(w).0
}

/// psboot's directories are `dirs` on `dev`, which is mounted on `root`: the first config in them, else one
/// to write in the first, the first time.
pub fn found(dev: &Path, root: &Path, dirs: &[PathBuf]) {
    let mut c = CONFIG.lock().unwrap();
    let files = || dirs.iter().map(|d| d.join("config"));
    let there = |f: &PathBuf| fs::symlink_metadata(root.join(f)).is_ok_and(|m| m.is_file());
    if let (None, Some(file)) = (&*c, files().find(there).or_else(|| files().next())) {
        let text = crate::read_text(root.join(&file), FILE_MAX).unwrap_or_default();
        *c = Some(Config { dev: dev.into(), file, words: text.split_whitespace().map(String::from).collect() });
    }
}

pub fn words() -> Vec<String> {
    CONFIG.lock().unwrap().as_ref().map(|c| c.words.clone()).unwrap_or_default()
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
    put(&mut c.as_mut().ok_or(NONE)?.words, w);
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
    let Some(Config { words: ws, .. }) = c.as_mut() else { return false };
    let n = ws.len();
    ws.retain(|x| key(x) != k);
    ws.len() != n
}

/// Writes the file; returns it and its device.
pub fn save() -> io::Result<(PathBuf, PathBuf)> {
    let c = CONFIG.lock().unwrap();
    let Config { dev, file, words } = c.as_ref().ok_or_else(|| io::Error::other(NONE))?;
    fs::create_dir_all(text(AT))?;
    mount_at(dev, text(AT), 0)?;
    let r = replace(&Path::new(text(AT)).join(file), (words.join(" ") + "\n").as_bytes());
    umount(AT);
    r.map(|()| (file.clone(), dev.clone()))
}

/// `path` with `data` in it, all or nothing: a new file renamed over it. Not through a link.
fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().filter(|d| fs::symlink_metadata(d).is_ok_and(|m| m.is_dir()));
    let dir = dir.ok_or_else(|| io::Error::other(format!("{} is not in a directory", path.display())))?;
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(io::Error::other(format!("{} is not a regular file", path.display())));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.new"));
    let _ = fs::remove_file(&tmp);
    let mut f = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)?;
    let written = f.write_all(data).and_then(|()| f.sync_all()).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written?;
    fs::File::open(dir)?.sync_all()
}

/// [`dir`]/once: arguments for one boot only, which the booted system can write
/// when the boot loader's command line is out of its reach. Removed (and
/// synced) before they are used, so a boot they break is not tried again.
pub fn take_once(root: &Path) -> Option<String> {
    let path = root.join(dir(root)).join("once");
    let args = crate::read_text(&path, FILE_MAX).ok()?;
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
    let remount = |flags| sys_mount(None, &at, None, libc::MS_REMOUNT | KEPT | flags, None);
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
        assert_eq!(CONFIG.lock().unwrap().as_ref().unwrap().file, Path::new("psboot/config"));
        set("psboot.menu=5").unwrap();
        set("amdgpu.dc=1").unwrap();
        assert!(unset("quiet") && !unset("quiet"));
        assert_eq!(super::words(), ["psboot.menu=5", "amdgpu.dc=1"]);
    }

    #[test]
    fn keys_and_values() {
        assert_eq!((key("a=b=c"), key("quiet"), key("=")), ("a", "quiet", ""));
        assert_eq!(
            [key_value("a=b=c"), key_value("quiet"), key_value("a=")],
            [("a", Some("b=c")), ("quiet", None), ("a", Some(""))]
        );
        // An option is the last word with its key that has a value.
        assert_eq!(crate::option_in("psboot.menu=3 menu=4 psboot.menu", "menu").as_deref(), Some("3"));
        assert_eq!(crate::option_in("psboot.menu=3 psboot.menu=", "menu").as_deref(), Some(""));
        assert_eq!(crate::option_in("psboot.menus=3 psboot.shell", "shell"), None);
    }

    #[test]
    fn once_is_used_once() {
        let d = std::env::temp_dir().join(format!("psboot-once-{}", std::process::id()));
        fs::create_dir_all(d.join("psboot")).unwrap();
        fs::write(d.join("psboot/once"), "psboot.uefi=1\n uboot.stop=efi\n").unwrap();
        assert_eq!(take_once(&d).as_deref(), Some("psboot.uefi=1 uboot.stop=efi"));
        assert_eq!(take_once(&d), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn in_the_boot_directory() {
        let d = std::env::temp_dir().join(format!("psboot-dir-{}", std::process::id()));
        fs::create_dir_all(d.join("boot")).unwrap();
        assert_eq!(dir(&d), "boot/psboot");
        // An ESP that has entries, and a psboot directory from before.
        fs::create_dir_all(d.join("loader/entries")).unwrap();
        assert_eq!(dir(&d), "psboot");
        fs::remove_dir_all(&d).unwrap();
        // A /boot partition of its own, with the link some distributions put there.
        fs::create_dir_all(&d).unwrap();
        assert_eq!(dir(&d), "psboot");
        std::os::unix::fs::symlink(".", d.join("boot")).unwrap();
        assert_eq!(dir(&d), "psboot");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn replaced_whole_and_not_through_a_link() {
        let d = std::env::temp_dir().join(format!("psboot-replace-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        replace(&d.join("config"), b"one\n").unwrap();
        replace(&d.join("config"), b"two\n").unwrap();
        assert_eq!(fs::read(d.join("config")).unwrap(), b"two\n");
        fs::write(d.join("elsewhere"), "kept").unwrap();
        std::os::unix::fs::symlink("elsewhere", d.join("link")).unwrap();
        assert!(replace(&d.join("link"), b"x").is_err());
        std::os::unix::fs::symlink(".", d.join("dir")).unwrap();
        assert!(replace(&d.join("dir/config"), b"x").is_err());
        assert_eq!(fs::read(d.join("elsewhere")).unwrap(), b"kept");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 4);
        fs::remove_dir_all(d).unwrap();
    }
}
