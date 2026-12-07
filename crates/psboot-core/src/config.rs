//! `config` in the first of psboot's directories ([`crate::home`]) that has one: kernel command line words
//! that come after the kernel's own, so they win. The menu's `set` and `unset` change them for this boot,
//! `save` writes them.
use crate::disk::{mount_at, umount};
use crate::text;
use std::ffi::CStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Below a root's /boot: what a booted system leaves for psboot (ubootefi.var).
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
    /// Why the file there was not read: `save` does not write over it.
    unread: Option<String>,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
/// Words for this boot only, from PsbootOptionsOneShot; after the file's, so they win.
static ONCE: Mutex<Vec<String>> = Mutex::new(Vec::new());

const NONE: &str = "psboot's directory was not found";
/// The most bytes of config.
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
        let (words, unread) = read(&root.join(&file));
        if let Some(why) = &unread {
            crate::log!("{}: not read: {why}", file.display());
        }
        *c = Some(Config { dev: dev.into(), file, words, unread });
    }
}

/// The file's words, none when there is no file; and why not when it is there but was not read.
fn read(file: &Path) -> (Vec<String>, Option<String>) {
    match crate::read_text(file, FILE_MAX) {
        Ok(t) => (t.split_whitespace().map(String::from).collect(), None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (vec![], None),
        Err(e) => (vec![], Some(e.to_string())),
    }
}

pub fn words() -> Vec<String> {
    CONFIG.lock().unwrap().as_ref().map(|c| c.words.clone()).unwrap_or_default()
}

/// In place of a word with the same key, else at the end.
pub fn put(ws: &mut Vec<String>, w: &str) {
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
    let Config { dev, file, words, unread } = c.as_ref().ok_or_else(|| io::Error::other(NONE))?;
    if let Some(why) = unread {
        return Err(io::Error::other(format!("{} was not read ({why}): not written over", file.display())));
    }
    fs::create_dir_all(text(AT))?;
    mount_at(dev, text(AT), 0)?;
    let r = replace(&Path::new(text(AT)).join(file), (words.join(" ") + "\n").as_bytes());
    umount(AT);
    r.map(|()| (file.clone(), dev.clone()))
}

/// `path` with `data` in it, all or nothing: a new file renamed over it. Not through a link.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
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
    fn a_file_not_read_is_not_an_empty_one() {
        let d = std::env::temp_dir().join(format!("psboot-config-read-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        assert_eq!(read(&d.join("config")), (vec![], None));
        fs::write(d.join("config"), "psboot.menu=3 quiet\n").unwrap();
        assert_eq!(read(&d.join("config")), (vec!["psboot.menu=3".into(), "quiet".into()], None));
        fs::write(d.join("config"), [b'a', 0xff]).unwrap();
        assert!(read(&d.join("config")).1.is_some());
        fs::remove_dir_all(d).unwrap();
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
