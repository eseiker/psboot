//! psboot/config, on the first file system with a psboot/ directory: kernel command line words that
//! come after the kernel's own, so they win. The menu's `set` and `unset` change them for this boot,
//! `save` writes them.
use crate::disk::{mount_at, umount};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The file system's device, and the words.
static CONFIG: Mutex<Option<(PathBuf, Vec<String>)>> = Mutex::new(None);
/// Words for this boot only, from the root's psboot/once; after the file's, so they win.
static ONCE: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn key(w: &str) -> &str {
    w.split_once('=').map_or(w, |(k, _)| k)
}

/// `root` is `dev` mounted: its psboot/config, if it is the first with a psboot/ directory.
pub fn found(dev: &Path, root: &Path) {
    let mut c = CONFIG.lock().unwrap();
    if c.is_none() && root.join("psboot").is_dir() {
        let text = crate::read_text(root.join("psboot/config"), 64 << 10).unwrap_or_default();
        *c = Some((dev.into(), text.split_whitespace().map(String::from).collect()));
    }
}

pub fn words() -> Vec<String> {
    CONFIG.lock().unwrap().as_ref().map(|c| c.1.clone()).unwrap_or_default()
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
    let (_, ws) = c.as_mut().ok_or("no file system has a psboot directory")?;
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
    let Some((_, ws)) = c.as_mut() else { return false };
    let n = ws.len();
    ws.retain(|x| key(x) != k);
    ws.len() != n
}

/// Writes psboot/config; returns its device.
pub fn save() -> io::Result<PathBuf> {
    let c = CONFIG.lock().unwrap();
    let (dev, ws) = c.as_ref().ok_or_else(|| io::Error::other("no file system has a psboot directory"))?;
    let at = "/run/psboot-config";
    fs::create_dir_all(at)?;
    mount_at(dev, at, 0)?;
    let r = fs::write(Path::new(at).join("psboot/config"), ws.join(" ") + "\n");
    unsafe { libc::sync() };
    umount(c"/run/psboot-config");
    r.map(|()| dev.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        *CONFIG.lock().unwrap() = Some((PathBuf::new(), vec!["psboot.menu=3".into(), "quiet".into()]));
        set("psboot.menu=5").unwrap();
        set("amdgpu.dc=1").unwrap();
        assert!(unset("quiet") && !unset("quiet"));
        assert_eq!(super::words(), ["psboot.menu=5", "amdgpu.dc=1"]);
    }
}
