//! Boot Loader Specification entries of the root mounted on /mnt: type 1
//! (loader/entries/*.conf) and type 2 (EFI/Linux/*.efi, unified kernel images).
use crate::{MNT, log, uki};
use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

/// An entry: the keys psboot uses, as its file has them, and what its unified kernel image says of itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub title: Option<String>,
    pub version: Option<String>,
    pub machine_id: Option<String>,
    pub sort_key: Option<String>,
    /// Empty when it boots a unified kernel image, `efi`.
    pub linux: String,
    pub initrd: Vec<String>,
    pub efi: Option<String>,
    /// A line each.
    pub options: Vec<String>,
    /// The os-release in its UKI, when that is what it boots.
    pub osrel: Option<String>,
}

/// UAPI version order: digit runs numerically, the rest bytewise.
fn vercmp(a: &str, b: &str) -> Ordering {
    fn digits(s: &[u8]) -> (&[u8], &[u8]) {
        let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
        let z = s[..n].iter().take_while(|&&c| c == b'0').count();
        (&s[z..n], &s[n..])
    }
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let ((da, ra), (db, rb)) = (digits(a), digits(b));
                let o = da.len().cmp(&db.len()).then(da.cmp(db));
                if o.is_ne() {
                    return o;
                }
                (a, b) = (ra, rb);
            }
            (Some(x), Some(y)) if x != y => return x.cmp(y),
            _ => (a, b) = (&a[1..], &b[1..]),
        }
    }
}

/// Type 1: `uki` is read as `efi`, the last of a key that is given twice counts, `initrd` and `options` add
/// up, and other keys (`devicetree`, `profile`, `uki-url`) are left out.
fn parse(text: &str) -> Result<Entry, String> {
    let mut e = Entry::default();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        let Some((k, v)) = line.split_once(char::is_whitespace) else { continue };
        let v = v.trim().to_string();
        match k {
            "title" => e.title = Some(v),
            "version" => e.version = Some(v),
            "machine-id" | "machine_id" => e.machine_id = Some(v),
            "sort-key" | "sort_key" => e.sort_key = Some(v),
            "linux" => e.linux = v,
            "initrd" => e.initrd.push(v),
            "efi" | "uki" => e.efi = Some(v),
            "options" => e.options.push(v),
            _ => {}
        }
    }
    if e.linux.is_empty() && e.efi.is_none() { Err("neither linux nor efi".into()) } else { Ok(e) }
}

/// The headers of the UKI `efi` names; `read`: a file whose headers are read already.
fn uki_info(efi: &str, read: Option<(&Path, uki::Info)>) -> Option<uki::Info> {
    let file = resolve(efi)?;
    match read {
        Some((p, i)) if p == file => Some(i),
        _ => uki::info(&file).ok(),
    }
}

/// A UKI's own command line, when its entry gives none, its title and its os-release.
fn with_uki(mut e: Entry, info: Option<uki::Info>) -> Entry {
    let Some(i) = info else { return e };
    if e.options.is_empty() && !i.cmdline.is_empty() {
        e.options.push(i.cmdline);
    }
    let name = uki::osrel(&i.osrel, "PRETTY_NAME").or_else(|| uki::osrel(&i.osrel, "NAME"));
    if e.title.is_none()
        && let Some(n) = name
    {
        e.title = Some(n.to_string());
    }
    if e.version.is_none()
        && let Some(v) = uki::osrel(&i.osrel, "VERSION_ID")
    {
        e.version = Some(v.to_string());
    }
    e.osrel = Some(i.osrel);
    e
}

/// The type 1 files of `dir` that are entries, as they are written.
fn confs(dir: &Path) -> impl Iterator<Item = (PathBuf, Entry)> {
    files(dir, "conf").into_iter().filter_map(|p| match parse(&crate::read_text(&p, 64 << 10).ok()?) {
        Ok(e) => Some((p, e)),
        Err(err) => {
            log!("skipping {}: {err}", p.display());
            None
        }
    })
}

fn type1(dir: &Path) -> Vec<(PathBuf, Entry)> {
    confs(dir)
        .map(|(p, e)| {
            let info = e.efi.as_deref().filter(|_| e.linux.is_empty()).and_then(|f| uki_info(f, None));
            (p, with_uki(e, info))
        })
        .collect()
}

/// UKIs found on their own, as systemd-boot finds them.
fn type2(dir: &Path) -> Vec<(PathBuf, Entry)> {
    files(dir, "efi")
        .into_iter()
        .filter_map(|p| {
            let efi = format!("/{}", p.strip_prefix(MNT).ok()?.to_string_lossy());
            let i = uki::info(&p).ok()?;
            let id = uki::osrel(&i.osrel, "IMAGE_ID").or_else(|| uki::osrel(&i.osrel, "ID")).map(String::from);
            // The file that boots is the one resolve() finds by this name: one in boot/ comes first.
            let info = uki_info(&efi, Some((&p, i)));
            Some((p, with_uki(Entry { efi: Some(efi), sort_key: id, ..Default::default() }, info)))
        })
        .collect()
}

fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    // Files only: a link may lead to a device that opening is enough to start (a watchdog).
    fs::read_dir(dir)
        .map(|d| {
            d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == ext) && p.is_file()).collect()
        })
        .unwrap_or_default()
}

/// systemd-boot's order: entries with a sort-key first, by it, then by
/// machine-id; then the newest version; then the file name, descending.
fn order(a: &(PathBuf, Entry), b: &(PathBuf, Entry)) -> Ordering {
    let (ka, kb) = (&a.1.sort_key, &b.1.sort_key);
    let ver = |e: &'_ Entry| e.version.as_deref().unwrap_or("0").to_string();
    ka.is_none()
        .cmp(&kb.is_none())
        .then_with(|| ka.cmp(kb))
        .then_with(|| a.1.machine_id.cmp(&b.1.machine_id))
        .then_with(|| vercmp(&ver(&b.1), &ver(&a.1)))
        .then_with(|| vercmp(&b.0.to_string_lossy(), &a.0.to_string_lossy()))
}

/// Every entry of the root on /mnt, in boot order: /boot/loader/entries or
/// loader/entries (an ESP or XBOOTLDR), and EFI/Linux.
pub fn entries() -> Vec<(PathBuf, Entry)> {
    let mnt = Path::new(MNT);
    let mut v = entries_dir().map(|d| type1(&d)).unwrap_or_default();
    for d in ["boot/EFI/Linux", "EFI/Linux"] {
        v.extend(type2(&mnt.join(d)));
    }
    v.sort_by(order);
    v
}

pub fn entries_dir() -> Option<PathBuf> {
    ["boot/loader/entries", "loader/entries"].iter().map(|d| Path::new(MNT).join(d)).find(|d| d.is_dir())
}

/// Whether the root on /mnt has entries: the first one says so, and no more of them is read.
pub fn found() -> bool {
    let ukis = |d: &str| files(&Path::new(MNT).join(d), "efi").iter().any(|p| uki::info(p).is_ok());
    entries_dir().is_some_and(|d| confs(&d).next().is_some()) || ["boot/EFI/Linux", "EFI/Linux"].into_iter().any(ukis)
}

/// The kernel and initrd to kexec: the entry's, or split out of its UKI.
pub fn boot_files(conf: &Path, e: &Entry) -> Result<(PathBuf, PathBuf), String> {
    let missing = |what: &str| format!("{what} of {} not found", conf.display());
    if !e.linux.is_empty() {
        let kernel = resolve(&e.linux).ok_or_else(|| missing("kernel"))?;
        let initrd = e.initrd.first().and_then(|i| resolve(i)).ok_or_else(|| missing("initrd"))?;
        return Ok((kernel, initrd));
    }
    let efi = e.efi.as_ref().and_then(|f| resolve(f)).ok_or_else(|| missing("UKI"))?;
    uki::split(&efi, Path::new("/tmp/psboot")).map_err(|err| format!("{}: {err}", efi.display()))
}

/// The files boot_files() reads, as the entry names them.
pub fn entry_files(e: &Entry) -> Vec<String> {
    if e.linux.is_empty() {
        return e.efi.iter().cloned().collect();
    }
    [&e.linux].into_iter().chain(e.initrd.first()).cloned().collect()
}

/// The entry's UKI, when that is what it boots.
pub fn uki_file(e: &Entry) -> Option<PathBuf> {
    resolve(e.efi.as_ref().filter(|_| e.linux.is_empty())?)
}

pub fn options(e: &Entry) -> Vec<String> {
    e.options.iter().flat_map(|v| v.split_whitespace().map(String::from)).collect()
}

/// The same entry after updates: ostree's deployment, composefs' image, else the file name.
pub fn entry_id(conf: &Path, e: &Entry) -> String {
    let opts = options(e);
    let arg = |k: &str| opts.iter().find_map(|a| a.strip_prefix(k));
    let deployment = arg("ostree=")
        .and_then(|p| fs::read_link(Path::new(MNT).join(p.trim_start_matches('/'))).ok())
        .and_then(|l| Some(l.file_name()?.to_string_lossy().into_owned()));
    deployment
        .or_else(|| arg("composefs=").map(String::from))
        .unwrap_or_else(|| conf.file_stem().unwrap_or_default().to_string_lossy().into_owned())
}

pub fn title(conf: &Path, e: &Entry) -> String {
    e.title.clone().unwrap_or_else(|| conf.display().to_string())
}

/// psboot.entry=: a number from 1, or an entry id.
pub fn pick<'a>(list: &'a [(PathBuf, Entry)], want: &str) -> Result<&'a (PathBuf, Entry), String> {
    if let Ok(n) = want.parse::<usize>() {
        return list.get(n.wrapping_sub(1)).ok_or_else(|| format!("no BLS entry number {n}"));
    }
    match list.iter().find(|(p, e)| entry_id(p, e) == want) {
        Some(x) => Ok(x),
        None => {
            log!("no BLS entry {want}; booting the default one");
            list.first().ok_or_else(|| "no BLS entries".to_string())
        }
    }
}

/// The entry's root: its ostree deployment, or the root itself.
pub fn deployment(options: &[String]) -> PathBuf {
    options
        .iter()
        .find_map(|a| a.strip_prefix("ostree="))
        .map_or_else(|| PathBuf::from(MNT), |p| Path::new(MNT).join(p.trim_start_matches('/')))
}

/// Relative to /boot, which may be a directory of the root.
pub fn resolve(p: &str) -> Option<PathBuf> {
    let p = p.trim_start_matches('/');
    [Path::new(MNT).join("boot").join(p), Path::new(MNT).join(p)].into_iter().find(|f| f.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_the_parser_does_not_know() {
        let e = parse("title\tA UKI # comment\nuki /EFI/bootc/a.efi\nprofile 1\nsort-key bootc-fedora-0\n").unwrap();
        assert_eq!(e.efi.as_deref(), Some("/EFI/bootc/a.efi"));
        assert_eq!(e.title.as_deref(), Some("A UKI"));
        assert_eq!(e.sort_key.as_deref(), Some("bootc-fedora-0"));
        assert!(e.linux.is_empty());
        // The last of a key, every initrd and options line; neither linux nor efi is no entry.
        let e = parse("linux /a\nlinux\t/k\ninitrd /i1\ninitrd /i2\noptions a b\noptions c\nmachine_id m\n").unwrap();
        assert_eq!(
            (e.linux.as_str(), e.initrd.len(), options(&e), e.machine_id.as_deref()),
            ("/k", 2, vec!["a".to_string(), "b".into(), "c".into()], Some("m"))
        );
        assert!(parse("title x\noptions y\n").is_err() && parse("linux\n").is_err());
    }

    #[test]
    fn systemd_boot_order() {
        let e = |name: &str, text: &str| (PathBuf::from(name), parse(&format!("linux /k\n{text}")).unwrap());
        let mut v = [
            e("ostree-1.conf", "version 1"),
            e("bootc_fedora-44-0.conf", "version 44\nsort-key bootc-fedora-1"),
            e("ostree-2.conf", "version 2"),
            e("bootc_fedora-44-1.conf", "version 44\nsort-key bootc-fedora-0"),
        ];
        v.sort_by(order);
        let names: Vec<_> = v.iter().map(|(p, _)| p.to_str().unwrap()).collect();
        assert_eq!(names, ["bootc_fedora-44-1.conf", "bootc_fedora-44-0.conf", "ostree-2.conf", "ostree-1.conf"]);
    }
}
