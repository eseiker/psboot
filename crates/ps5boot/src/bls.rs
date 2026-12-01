//! Boot Loader Specification entries of the root mounted on /mnt.
use crate::{MNT, fail};
use boot_loader_spec::{BLSEntry, BLSValue};
use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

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

pub fn entries(dir: &Path) -> Vec<(PathBuf, BLSEntry)> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "conf"))
        .filter_map(|p| match BLSEntry::parse(&fs::read_to_string(&p).ok()?) {
            Ok(e) => Some((p, e)),
            Err(err) => {
                log!("skipping {}: {err}", p.display());
                None
            }
        })
        .collect();
    let ver = |e: &BLSEntry| e.version.as_ref().map_or("0", value).to_string();
    v.sort_by(|(pa, a), (pb, b)| vercmp(&ver(b), &ver(a)).then_with(|| pb.cmp(pa)));
    v
}

pub fn entries_dir() -> Option<PathBuf> {
    ["boot/loader/entries", "loader/entries"]
        .iter()
        .map(|d| Path::new(MNT).join(d))
        .find(|d| d.is_dir())
}

pub fn options(e: &BLSEntry) -> Vec<String> {
    e.options
        .iter()
        .flat_map(|v| value(v).split_whitespace().map(String::from))
        .collect()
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
        .unwrap_or_else(|| {
            conf.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
}

pub fn title(conf: &Path, e: &BLSEntry) -> String {
    e.title
        .as_ref()
        .map_or_else(|| conf.display().to_string(), |t| value(t).to_string())
}

/// ps5boot.entry=: a number from 1, or an id from ps5boot-entries.txt.
pub fn pick<'a>(list: &'a [(PathBuf, BLSEntry)], want: &str, dir: &Path) -> &'a (PathBuf, BLSEntry) {
    if let Ok(n) = want.parse::<usize>() {
        return list
            .get(n.wrapping_sub(1))
            .unwrap_or_else(|| fail(format!("no BLS entry number {n} in {}", dir.display())));
    }
    match list.iter().find(|(p, e)| entry_id(p, e) == want) {
        Some(x) => x,
        None => {
            log!("no BLS entry {want}; booting the default one");
            list.first()
                .unwrap_or_else(|| fail(format!("no BLS entries in {}", dir.display())))
        }
    }
}

/// The stage-1 the entry's deployment carries (ps5-platform), for its kernel.
pub fn deployment_stage1(options: &[String]) -> Option<PathBuf> {
    let root = options
        .iter()
        .find_map(|a| a.strip_prefix("ostree="))
        .map_or_else(
            || PathBuf::from(MNT),
            |p| Path::new(MNT).join(p.trim_start_matches('/')),
        );
    Some(root.join("usr/lib/ps5-boot/stage1.img")).filter(|f| f.is_file())
}

/// Relative to /boot, which may be a directory of the root.
pub fn resolve(p: &str) -> Option<PathBuf> {
    let p = p.trim_start_matches('/');
    [Path::new(MNT).join("boot").join(p), Path::new(MNT).join(p)]
        .into_iter()
        .find(|f| f.is_file())
}
