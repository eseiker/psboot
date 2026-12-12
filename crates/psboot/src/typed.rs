//! What is typed to boot, at the command line or in an entry's editor: GRUB's `linux` and `initrd`, and `uki`
//! for a unified kernel image, their files on the root mounted on /mnt. Under Secure Boot none of it is taken.
use crate::scratch;
use psboot_core::{MNT, bls, cpio, uki};
use std::fs;
use std::path::{Path, PathBuf};

/// The commands here.
const WORDS: [&str; 3] = ["linux", "initrd", "uki"];

pub(crate) const REFUSED: &str = "Secure Boot: only the menu's entries boot, as they are";

#[derive(Default)]
pub(crate) struct Typed {
    /// The disk mounted on /mnt, when the files are on it; without one they are in psboot's initramfs.
    pub root: Option<PathBuf>,
    linux: Option<(PathBuf, Vec<String>)>,
    initrd: Vec<PathBuf>,
}

impl Typed {
    fn file(&self, f: &str) -> Result<PathBuf, String> {
        let at = match self.root {
            Some(_) => Path::new(MNT).join(f.trim_start_matches('/')),
            None => PathBuf::from(f),
        };
        if at.is_file() { Ok(at) } else { Err(format!("{f}: no such file")) }
    }

    /// `word`, when it is one of the commands here, with what follows it; None for another. `locked`: under
    /// Secure Boot, when it is refused.
    pub fn command(&mut self, word: &str, rest: &str, locked: bool) -> Option<Result<(), String>> {
        if !WORDS.contains(&word) {
            return None;
        }
        Some(if locked { Err(REFUSED.into()) } else { self.take(word, rest) })
    }

    fn take(&mut self, word: &str, rest: &str) -> Result<(), String> {
        if word == "initrd" {
            if rest.trim().is_empty() {
                return Err("initrd <file>".into());
            }
            // As GRUB's: one command names every initrd, and replaces what an earlier one named.
            self.initrd = rest.split_whitespace().map(|f| self.file(f)).collect::<Result<_, _>>()?;
            return Ok(());
        }
        let mut args = rest.split_whitespace();
        let file = self.file(args.next().ok_or_else(|| format!("{word} <file> [<argument>...]"))?)?;
        let kernel = match word {
            "uki" => {
                let (kernel, initrd) = uki::split(&file, Path::new(psboot_core::SCRATCH))
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                self.initrd = vec![initrd];
                kernel
            }
            _ => file,
        };
        self.linux = Some((kernel, args.map(String::from).collect()));
        Ok(())
    }

    /// The kernel, its initramfs and its arguments, as `boot` boots them.
    pub fn files(&self, locked: bool) -> Result<(PathBuf, PathBuf, Vec<String>), String> {
        if locked {
            return Err(REFUSED.into());
        }
        let (kernel, options) = self.linux.clone().ok_or("no linux yet")?;
        let initrd = match &self.initrd[..] {
            [] => no_initrd()?,
            [one] => one.clone(),
            all => bls::joined(all, Path::new(scratch::TYPED_INITRDS)).map_err(|e| format!("initrd: {e}"))?,
        };
        Ok((kernel, initrd, options))
    }
}

/// An empty cpio, which kexec takes for no initramfs.
pub(crate) fn no_initrd() -> Result<PathBuf, String> {
    let none = PathBuf::from(scratch::NO_INITRD);
    fs::write(&none, cpio::EMPTY).map_err(|e| format!("{}: {e}", none.display()))?;
    Ok(none)
}

/// What an entry's lines boot, as its editor has them, each one of the commands here, their files on `root`.
pub(crate) fn lines(
    root: Option<PathBuf>,
    lines: &[String],
    locked: bool,
) -> Result<(PathBuf, PathBuf, Vec<String>), String> {
    let mut t = Typed { root, ..Default::default() };
    for l in lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        let (word, rest) = l.split_once(char::is_whitespace).map_or((l, ""), |(w, r)| (w, r.trim()));
        t.command(word, rest, locked).ok_or_else(|| format!("{word}: only linux, initrd and uki here"))??;
    }
    t.files(locked)
}

/// The files an entry's lines name, as a plugin's `fetch` takes them.
pub(crate) fn named(lines: &[String]) -> Vec<String> {
    lines.iter().filter_map(|l| l.split_whitespace().nth(1)).map(String::from).collect()
}

/// Tab in a line of one of the commands here: the commands, then the file after one, on `root`.
pub(crate) fn complete(before: &str, root: &Path) -> Vec<String> {
    match before.split_once(char::is_whitespace) {
        None => WORDS.iter().filter(|w| w.starts_with(before)).map(|w| w.to_string()).collect(),
        Some((word, rest)) if WORDS.contains(&word) && !rest.trim_start().contains(char::is_whitespace) => {
            files(root, root, rest.trim_start())
        }
        _ => vec![],
    }
}

/// The files `word` may be the start of: the ones in its directory whose names start as it ends, a directory
/// with a / after it. A `word` that starts with / is below `root`, another below `dir`.
pub(crate) fn files(root: &Path, dir: &Path, word: &str) -> Vec<String> {
    let (path, name) = word.rfind('/').map_or(("", word), |i| word.split_at(i + 1));
    let at = if word.starts_with('/') { root.join(path.trim_start_matches('/')) } else { dir.join(path) };
    let found = fs::read_dir(at).into_iter().flatten().flatten().filter_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        // A hidden one when its dot is typed.
        let fits = n.starts_with(name) && (name.starts_with('.') || !n.starts_with('.'));
        fits.then(|| format!("{path}{n}{}", if e.path().is_dir() { "/" } else { "" }))
    });
    let mut found: Vec<String> = found.collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("psboot-{name}-{}", std::process::id()));
        fs::create_dir_all(d.join("boot/loader")).unwrap();
        for f in ["boot/vmlinuz-1", "boot/vmlinuz-2", "boot/initrd.img", "boot/.hidden"] {
            fs::write(d.join(f), "").unwrap();
        }
        d
    }

    #[test]
    fn linux_and_initrd() {
        let d = dir("typed");
        let (k, i) = (d.join("boot/vmlinuz-1"), d.join("boot/initrd.img"));
        let mut t = Typed::default();
        assert_eq!(t.command("ls", "", false), None);
        assert_eq!(t.files(false), Err("no linux yet".into()));
        assert_eq!(t.command("linux", "", false), Some(Err("linux <file> [<argument>...]".into())));
        assert_eq!(t.command("initrd", "", false), Some(Err("initrd <file>".into())));
        assert_eq!(t.command("linux", "/no/kernel quiet", false), Some(Err("/no/kernel: no such file".into())));
        // Not a unified kernel image.
        assert!(t.command("uki", &k.display().to_string(), false).is_some_and(|r| r.is_err()));
        assert_eq!(t.command("linux", &format!("{}  root=/dev/vda1 rw ", k.display()), false), Some(Ok(())));
        assert_eq!(t.command("initrd", &i.display().to_string(), false), Some(Ok(())));
        assert_eq!(t.files(false), Ok((k.clone(), i.clone(), vec!["root=/dev/vda1".to_string(), "rw".into()])));
        let two = format!("{} {}", i.display(), d.join("boot/vmlinuz-2").display());
        assert_eq!(t.command("initrd", &two, false), Some(Ok(())));
        assert_eq!(t.initrd.len(), 2);
        assert_eq!(t.command("initrd", &i.display().to_string(), false), Some(Ok(())));
        assert_eq!(t.initrd, [i]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn secure_boot_takes_nothing() {
        let d = dir("locked");
        let k = d.join("boot/vmlinuz-1").display().to_string();
        let mut t = Typed::default();
        for word in WORDS {
            assert_eq!(t.command(word, &k, true), Some(Err(REFUSED.into())), "{word}");
        }
        // Nothing was taken, and what was taken before does not boot either.
        assert_eq!(t.files(false), Err("no linux yet".into()));
        assert_eq!(t.command("linux", &k, false), Some(Ok(())));
        assert_eq!(t.command("initrd", &k, false), Some(Ok(())));
        assert_eq!(t.files(true), Err(REFUSED.into()));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn edited_lines() {
        let d = dir("lines");
        let (k, i) = (d.join("boot/vmlinuz-2"), d.join("boot/initrd.img"));
        let entry = [format!(" linux {}  quiet rw", k.display()), String::new(), format!("initrd {}", i.display())];
        assert_eq!(named(&entry), [k.display().to_string(), i.display().to_string()]);
        assert_eq!(lines(None, &entry, false), Ok((k, i, vec!["quiet".to_string(), "rw".into()])));
        for (bad, why) in [
            ("insmod evil", "insmod: only linux, initrd and uki here"),
            ("linux /no/kernel", "/no/kernel: no such file"),
            ("initrd", "initrd <file>"),
        ] {
            assert_eq!(lines(None, &[entry[0].clone(), bad.into()], false), Err(why.into()));
        }
        assert_eq!(lines(None, &[], false), Err("no linux yet".into()));
        // Under Secure Boot an edited entry does not boot, whatever its lines.
        assert_eq!(lines(None, &entry, true), Err(REFUSED.into()));
        assert_eq!(lines(None, &[], true), Err(REFUSED.into()));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn completes_files() {
        let d = dir("files");
        let root = Path::new("/");
        assert_eq!(files(root, &d, ""), ["boot/"]);
        assert_eq!(files(root, &d, "boot/"), ["boot/initrd.img", "boot/loader/", "boot/vmlinuz-1", "boot/vmlinuz-2"]);
        assert_eq!(files(root, &d, "boot/vm"), ["boot/vmlinuz-1", "boot/vmlinuz-2"]);
        assert_eq!(files(root, &d, "boot/."), ["boot/.hidden"]);
        assert_eq!(files(root, &d, "none/x"), Vec::<String>::new());
        // From the top: below the root, as `linux` takes its file.
        assert_eq!(files(&d, &d, "/boot/i"), ["/boot/initrd.img"]);
        assert_eq!(complete("linux /boot/l", &d), ["/boot/loader/"]);
        assert_eq!(complete("initrd  /boot/i", &d), ["/boot/initrd.img"]);
        // Not a kernel's arguments, and not another command's.
        assert_eq!(complete("linux /boot/vmlinuz-1 /bo", &d), Vec::<String>::new());
        assert_eq!(complete("cat /bo", &d), Vec::<String>::new());
        assert_eq!((complete("i", &d), complete("", &d).len()), (vec!["initrd".to_string()], 3));
        fs::remove_dir_all(d).unwrap();
    }
}
