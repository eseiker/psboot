//! Boot Loader Specification entries of the root mounted on /mnt: type 1
//! (loader/entries/*.conf) and type 2 (EFI/Linux/*.efi, unified kernel images).
use crate::{MNT, log, uki};
use boot_loader_spec::{BLSEntry, BLSKey, BLSValue};
use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub fn value(v: &BLSValue) -> &str {
    match v {
        BLSValue::Value(s) | BLSValue::ValueWithComment(s, _) => s,
    }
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

/// Type 1, keeping to the keys the parser knows: `uki` is read as `efi`,
/// others (`profile`, `uki-url`) are left out.
fn parse(text: &str) -> Result<BLSEntry, String> {
    let mut known = String::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        let Some((k, v)) = line.split_once(char::is_whitespace) else { continue };
        let k = if k == "uki" { "efi" } else { k };
        if BLSKey::from_str(k).is_ok() {
            known += &format!("{k} {}\n", v.trim());
        }
    }
    BLSEntry::parse(&known)
}

/// A UKI's own command line, when its entry gives none, and its title.
fn with_uki(mut e: BLSEntry, efi: &str) -> BLSEntry {
    let Some(i) = resolve(efi).and_then(|p| uki::info(&p).ok()) else { return e };
    if e.options.is_empty() && !i.cmdline.is_empty() {
        e.options.push(BLSValue::Value(i.cmdline));
    }
    let name = uki::osrel(&i.osrel, "PRETTY_NAME").or_else(|| uki::osrel(&i.osrel, "NAME"));
    if e.title.is_none()
        && let Some(n) = name
    {
        e.title = Some(BLSValue::Value(n.to_string()));
    }
    if e.version.is_none()
        && let Some(v) = uki::osrel(&i.osrel, "VERSION_ID")
    {
        e.version = Some(BLSValue::Value(v.to_string()));
    }
    e
}

fn type1(dir: &Path) -> Vec<(PathBuf, BLSEntry)> {
    files(dir, "conf")
        .into_iter()
        .filter_map(|p| match parse(&crate::read_text(&p, 64 << 10).ok()?) {
            Ok(e) => {
                let efi = e.efi.as_ref().filter(|_| value(&e.linux).is_empty()).map(|v| value(v).to_string());
                Some((
                    p,
                    match efi {
                        Some(f) => with_uki(e, &f),
                        None => e,
                    },
                ))
            }
            Err(err) => {
                log!("skipping {}: {err}", p.display());
                None
            }
        })
        .collect()
}

/// UKIs found on their own, as systemd-boot finds them.
fn type2(dir: &Path) -> Vec<(PathBuf, BLSEntry)> {
    files(dir, "efi")
        .into_iter()
        .filter_map(|p| {
            let rel = p.strip_prefix(MNT).ok()?.to_string_lossy().into_owned();
            let i = uki::info(&p).ok()?;
            let mut e = BLSEntry::parse(&format!("efi /{rel}")).ok()?;
            if let Some(id) = uki::osrel(&i.osrel, "IMAGE_ID").or_else(|| uki::osrel(&i.osrel, "ID")) {
                e.sort_key = Some(BLSValue::Value(id.to_string()));
            }
            Some((p, with_uki(e, &format!("/{rel}"))))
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
fn order(a: &(PathBuf, BLSEntry), b: &(PathBuf, BLSEntry)) -> Ordering {
    let get = |e: &BLSEntry, f: fn(&BLSEntry) -> &Option<BLSValue>| f(e).as_ref().map(|v| value(v).to_string());
    let (ka, kb) = (get(&a.1, |e| &e.sort_key), get(&b.1, |e| &e.sort_key));
    let ver = |e: &BLSEntry| get(e, |e| &e.version).unwrap_or_else(|| "0".into());
    ka.is_none()
        .cmp(&kb.is_none())
        .then_with(|| ka.cmp(&kb))
        .then_with(|| get(&a.1, |e| &e.machine_id).cmp(&get(&b.1, |e| &e.machine_id)))
        .then_with(|| vercmp(&ver(&b.1), &ver(&a.1)))
        .then_with(|| vercmp(&b.0.to_string_lossy(), &a.0.to_string_lossy()))
}

/// Every entry of the root on /mnt, in boot order: /boot/loader/entries or
/// loader/entries (an ESP or XBOOTLDR), and EFI/Linux.
pub fn entries() -> Vec<(PathBuf, BLSEntry)> {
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

/// Whether the root on /mnt has entries.
pub fn found() -> bool {
    !entries().is_empty()
}

/// The kernel and initrd to kexec: the entry's, or split out of its UKI.
pub fn boot_files(conf: &Path, e: &BLSEntry) -> Result<(PathBuf, PathBuf), String> {
    let missing = |what: &str| format!("{what} of {} not found", conf.display());
    if !value(&e.linux).is_empty() {
        let kernel = resolve(value(&e.linux)).ok_or_else(|| missing("kernel"))?;
        let initrd = e.initrd.first().and_then(|i| resolve(value(i))).ok_or_else(|| missing("initrd"))?;
        return Ok((kernel, initrd));
    }
    let efi = e.efi.as_ref().and_then(|f| resolve(value(f))).ok_or_else(|| missing("UKI"))?;
    uki::split(&efi, Path::new("/tmp/psboot")).map_err(|err| format!("{}: {err}", efi.display()))
}

/// The files boot_files() reads, as the entry names them.
pub fn entry_files(e: &BLSEntry) -> Vec<String> {
    let linux = value(&e.linux);
    if linux.is_empty() {
        return e.efi.iter().map(|f| value(f).to_string()).collect();
    }
    [linux].into_iter().chain(e.initrd.first().map(value)).map(String::from).collect()
}

/// The entry's UKI, when that is what it boots.
pub fn uki_file(e: &BLSEntry) -> Option<PathBuf> {
    resolve(value(e.efi.as_ref().filter(|_| value(&e.linux).is_empty())?))
}

/// The os-release in the entry's UKI.
pub fn uki_osrel(e: &BLSEntry) -> Option<String> {
    uki::info(&uki_file(e)?).ok().map(|i| i.osrel)
}

pub fn options(e: &BLSEntry) -> Vec<String> {
    e.options.iter().flat_map(|v| value(v).split_whitespace().map(String::from)).collect()
}

/// The same entry after updates: ostree's deployment, composefs' image, else the file name.
pub fn entry_id(conf: &Path, e: &BLSEntry) -> String {
    let opts = options(e);
    let arg = |k: &str| opts.iter().find_map(|a| a.strip_prefix(k));
    let deployment = arg("ostree=")
        .and_then(|p| fs::read_link(Path::new(MNT).join(p.trim_start_matches('/'))).ok())
        .and_then(|l| Some(l.file_name()?.to_string_lossy().into_owned()));
    deployment
        .or_else(|| arg("composefs=").map(String::from))
        .unwrap_or_else(|| conf.file_stem().unwrap_or_default().to_string_lossy().into_owned())
}

pub fn title(conf: &Path, e: &BLSEntry) -> String {
    e.title.as_ref().map_or_else(|| conf.display().to_string(), |t| value(t).to_string())
}

/// psboot.entry=: a number from 1, or an entry id.
pub fn pick<'a>(list: &'a [(PathBuf, BLSEntry)], want: &str) -> Result<&'a (PathBuf, BLSEntry), String> {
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
        assert_eq!(e.efi.as_ref().map(value), Some("/EFI/bootc/a.efi"));
        assert_eq!(e.title.as_ref().map(value), Some("A UKI"));
        assert_eq!(e.sort_key.as_ref().map(value), Some("bootc-fedora-0"));
        assert!(value(&e.linux).is_empty());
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
