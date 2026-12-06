//! Boot Loader Specification entries of a root, the one mounted on /mnt where none is named: type 1
//! (loader/entries/*.conf) and type 2 (EFI/Linux/*.efi, unified kernel images).
use crate::{MNT, log, uki};
use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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
fn uki_info(root: &Path, efi: &str, read: Option<(&Path, uki::Info)>) -> Option<uki::Info> {
    let file = resolve_in(root, efi)?;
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

fn type1(root: &Path, dir: &Path) -> Vec<(PathBuf, Entry)> {
    confs(dir)
        .map(|(p, e)| {
            let info = e.efi.as_deref().filter(|_| e.linux.is_empty()).and_then(|f| uki_info(root, f, None));
            (p, with_uki(e, info))
        })
        .collect()
}

/// UKIs found on their own, as systemd-boot finds them.
fn type2(root: &Path, dir: &Path) -> Vec<(PathBuf, Entry)> {
    files(dir, "efi")
        .into_iter()
        .filter_map(|p| {
            let efi = format!("/{}", p.strip_prefix(root).ok()?.to_string_lossy());
            let i = uki::info(&p).ok()?;
            let id = uki::osrel(&i.osrel, "IMAGE_ID").or_else(|| uki::osrel(&i.osrel, "ID")).map(String::from);
            // The file that boots is the one resolve() finds by this name: one in boot/ comes first.
            let info = uki_info(root, &efi, Some((&p, i)));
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
    fn ver(e: &Entry) -> &str {
        e.version.as_deref().unwrap_or("0")
    }
    let (ka, kb) = (&a.1.sort_key, &b.1.sort_key);
    ka.is_none()
        .cmp(&kb.is_none())
        .then_with(|| ka.cmp(kb))
        .then_with(|| a.1.machine_id.cmp(&b.1.machine_id))
        .then_with(|| vercmp(ver(&b.1), ver(&a.1)))
        .then_with(|| vercmp(&b.0.to_string_lossy(), &a.0.to_string_lossy()))
}

/// Every entry of the root mounted on `root`, in boot order: /boot/loader/entries or
/// loader/entries (an ESP or XBOOTLDR), and EFI/Linux.
pub fn entries_in(root: &Path) -> Vec<(PathBuf, Entry)> {
    let mut v = entries_dir(root).map(|d| type1(root, &d)).unwrap_or_default();
    for d in ["boot/EFI/Linux", "EFI/Linux"] {
        v.extend(type2(root, &root.join(d)));
    }
    v.sort_by(order);
    v
}

/// [`entries_in`] the root on /mnt.
pub fn entries() -> Vec<(PathBuf, Entry)> {
    entries_in(Path::new(MNT))
}

fn entries_dir(root: &Path) -> Option<PathBuf> {
    ["boot/loader/entries", "loader/entries"].iter().map(|d| root.join(d)).find(|d| d.is_dir())
}

/// Whether the root on `root` has entries: the first one says so, and no more of them is read.
pub fn found_in(root: &Path) -> bool {
    let ukis = |d: &str| files(&root.join(d), "efi").iter().any(|p| uki::info(p).is_ok());
    entries_dir(root).is_some_and(|d| confs(&d).next().is_some())
        || ["boot/EFI/Linux", "EFI/Linux"].into_iter().any(ukis)
}

/// The kernel and initrd to kexec: the entry's on `root`, or split out of its UKI.
pub fn boot_files_in(root: &Path, conf: &Path, e: &Entry) -> Result<(PathBuf, PathBuf), String> {
    let missing = |what: &str| format!("{what} of {} not found", conf.display());
    if !e.linux.is_empty() {
        let kernel = resolve_in(root, &e.linux).ok_or_else(|| missing("kernel"))?;
        let initrd = e.initrd.first().and_then(|i| resolve_in(root, i)).ok_or_else(|| missing("initrd"))?;
        return Ok((kernel, initrd));
    }
    let efi = e.efi.as_ref().and_then(|f| resolve_in(root, f)).ok_or_else(|| missing("UKI"))?;
    uki::split(&efi, Path::new("/tmp/psboot")).map_err(|err| format!("{}: {err}", efi.display()))
}

/// [`boot_files_in`] the root on /mnt.
pub fn boot_files(conf: &Path, e: &Entry) -> Result<(PathBuf, PathBuf), String> {
    boot_files_in(Path::new(MNT), conf, e)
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

/// The words of its options.
fn words(e: &Entry) -> impl Iterator<Item = &str> {
    e.options.iter().flat_map(|v| v.split_whitespace())
}

pub fn options(e: &Entry) -> Vec<String> {
    words(e).map(String::from).collect()
}

/// How a system lays out what an entry boots on its root, which a plugin knows (bootc's backends, say).
pub trait Layout: Sync {
    /// The same entry after updates, from its kernel arguments.
    fn id(&self, root: &Path, args: &[&str]) -> Option<String>;
    /// The entry's tree, relative to the root.
    fn tree(&self, args: &[&str]) -> Option<String>;
    /// The trees on the root `top`, besides the root itself.
    fn trees(&self, _top: &Path) -> Vec<PathBuf> {
        vec![]
    }
}

static LAYOUTS: Mutex<Vec<&'static dyn Layout>> = Mutex::new(Vec::new());

pub fn add_layout(l: &'static dyn Layout) {
    LAYOUTS.lock().unwrap().push(l);
}

fn layout<T>(f: impl Fn(&dyn Layout) -> Option<T>) -> Option<T> {
    LAYOUTS.lock().unwrap().iter().find_map(|l| f(*l))
}

/// [`Layout::trees`] of every layout.
pub fn trees(top: &Path) -> Vec<PathBuf> {
    LAYOUTS.lock().unwrap().iter().flat_map(|l| l.trees(top)).collect()
}

/// The same entry after updates: as a [`Layout`] knows it, else the file name.
pub fn entry_id_in(root: &Path, conf: &Path, e: &Entry) -> String {
    let args: Vec<&str> = words(e).collect();
    layout(|l| l.id(root, &args)).unwrap_or_else(|| conf.file_stem().unwrap_or_default().to_string_lossy().into_owned())
}

/// [`entry_id_in`] the root on /mnt.
pub fn entry_id(conf: &Path, e: &Entry) -> String {
    entry_id_in(Path::new(MNT), conf, e)
}

pub fn title(conf: &Path, e: &Entry) -> String {
    e.title.clone().unwrap_or_else(|| conf.display().to_string())
}

/// Whether the entry in `file`, with psboot's `id`, is `want`: the id, or the file's name as systemd-boot
/// names entries, case aside, which may be a glob.
pub fn named(id: &str, file: &Path, want: &str) -> bool {
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    id == want || glob(want.to_lowercase().as_bytes(), name.as_bytes())
}

/// `*` and `?` as in a shell.
fn glob(p: &[u8], s: &[u8]) -> bool {
    match (p.first(), s.first()) {
        (None, _) => s.is_empty(),
        (Some(b'*'), _) => glob(&p[1..], s) || (!s.is_empty() && glob(p, &s[1..])),
        (Some(b'?'), Some(_)) => glob(&p[1..], &s[1..]),
        (Some(a), Some(b)) if a == b => glob(&p[1..], &s[1..]),
        _ => false,
    }
}

/// psboot.entry=: a number from 1, or an entry ([`named`]); `list` is `root`'s.
pub fn pick_in<'a>(root: &Path, list: &'a [(PathBuf, Entry)], want: &str) -> Result<&'a (PathBuf, Entry), String> {
    if let Ok(n) = want.parse::<usize>() {
        return list.get(n.wrapping_sub(1)).ok_or_else(|| format!("no BLS entry number {n}"));
    }
    match list.iter().find(|(p, e)| named(&entry_id_in(root, p, e), p, want)) {
        Some(x) => Ok(x),
        None => {
            log!("no BLS entry {want}; booting the default one");
            list.first().ok_or_else(|| "no BLS entries".to_string())
        }
    }
}

/// [`pick_in`] the root on /mnt.
pub fn pick<'a>(list: &'a [(PathBuf, Entry)], want: &str) -> Result<&'a (PathBuf, Entry), String> {
    pick_in(Path::new(MNT), list, want)
}

/// The entry's tree relative to its root, as a [`Layout`] knows it.
pub fn tree_of(args: &[String]) -> Option<String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    layout(|l| l.tree(&args))
}

/// The entry's tree on the root on /mnt: the root itself, unless a [`Layout`] says otherwise.
pub fn tree(args: &[String]) -> PathBuf {
    Path::new(MNT).join(tree_of(args).unwrap_or_default().trim_start_matches('/'))
}

/// Relative to /boot, which may be a directory of the root on `root`.
pub fn resolve_in(root: &Path, p: &str) -> Option<PathBuf> {
    let p = p.trim_start_matches('/');
    // From the btrfs top level when the root is mounted as its subvolume: /root/boot/vmlinuz on Fedora.
    let below = p.split_once('/').map(|(_, rest)| rest);
    [Some(p), below].into_iter().flatten().flat_map(|p| [root.join("boot").join(p), root.join(p)]).find(|f| f.is_file())
}

/// [`resolve_in`] the root on /mnt.
pub fn resolve(p: &str) -> Option<PathBuf> {
    resolve_in(Path::new(MNT), p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_systemd_boot_names_them() {
        let f = Path::new("/mnt/loader/entries/bootc_Fedora-44-1.conf");
        assert!(named("abc", f, "bootc_fedora-44-1.conf") && named("abc", f, "bootc_*-1.conf"));
        assert!(named("abc", f, "abc") && !named("abc", f, "bootc_fedora") && !named("abc", f, "*-2.conf"));
        assert!(glob(b"a?c*", b"abcdef") && !glob(b"a?c", b"ac"));
    }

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

    #[test]
    fn version_order() {
        use Ordering::{Equal, Greater, Less};
        for (a, b, o) in [
            ("", "", Equal),
            ("", "1", Less),
            ("1", "2", Less),
            ("9", "10", Less),
            ("007", "7", Equal),
            ("6.9.12", "6.10.0", Less),
            ("6.10.0", "6.10.0", Equal),
            ("6.10", "6.10.0", Less),
            ("6.2.0-100", "6.2.0-99", Greater),
            ("44.20260101.0", "44.20251231.3", Greater),
            ("fc44", "fc9", Greater),
            ("1a", "10", Less),
            ("1a", "1b", Less),
            ("1.a", "1.1", Greater),
        ] {
            assert_eq!((vercmp(a, b), vercmp(b, a)), (o, o.reverse()), "{a} and {b}");
        }
    }

    /// A root in the temp directory: its files with their text, or the link one is (`-> <target>`).
    fn root(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("psboot-bls-{name}-{}", std::process::id()));
        for (f, text) in files {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            match text.strip_prefix("-> ") {
                Some(to) => std::os::unix::fs::symlink(to, d.join(f)).unwrap(),
                None => fs::write(d.join(f), text).unwrap(),
            }
        }
        d
    }

    #[test]
    fn entries_of_a_root() {
        let d = root(
            "type1",
            &[
                ("boot/loader/entries/a.conf", "title A\nversion 6.2\nlinux /vmlinuz-6.2\ninitrd /initrd-6.2\n"),
                (
                    "boot/loader/entries/b.conf",
                    "version 6.10\nlinux /vmlinuz-6.10\noptions ostree=/ostree/boot.1/os/abc/0 rw\n",
                ),
                ("boot/loader/entries/c.conf", "version 6.1\nlinux /none\ninitrd /none\noptions composefs=fed quiet\n"),
                ("boot/loader/entries/neither.conf", "title Neither\n"),
                ("boot/loader/entries/link.conf", "-> a.conf"),
                ("boot/loader/entries/a.txt", "linux /vmlinuz-6.2\n"),
                // An ESP's place, when /boot has none.
                ("loader/entries/esp.conf", "linux /vmlinuz-6.2\n"),
                ("boot/vmlinuz-6.2", "kernel"),
                ("boot/initrd-6.2", "initrd"),
                ("vmlinuz-6.10", "kernel"),
            ],
        );
        let list = entries_in(&d);
        let names: Vec<_> = list.iter().map(|(p, _)| p.strip_prefix(&d).unwrap().to_str().unwrap()).collect();
        let dir = "boot/loader/entries";
        assert_eq!(names, [format!("{dir}/b.conf"), format!("{dir}/a.conf"), format!("{dir}/c.conf")]);
        assert!(found_in(&d));
        let [(b, eb), (a, ea), (c, ec)] = &list[..] else { panic!("{list:?}") };
        assert_eq!((title(a, ea), title(b, eb)), ("A".to_string(), b.display().to_string()));
        // Without a Layout (a plugin's), by file name.
        let ids = [entry_id_in(&d, a, ea), entry_id_in(&d, b, eb), entry_id_in(&d, c, ec)];
        assert_eq!(ids, ["a", "b", "c"]);
        // /boot is a directory of the root, or the root itself.
        assert_eq!(boot_files_in(&d, a, ea), Ok((d.join("boot/vmlinuz-6.2"), d.join("boot/initrd-6.2"))));
        assert_eq!(resolve_in(&d, "/vmlinuz-6.10"), Some(d.join("vmlinuz-6.10")));
        assert_eq!(boot_files_in(&d, b, eb), Err(format!("initrd of {} not found", b.display())));
        assert_eq!(boot_files_in(&d, c, ec), Err(format!("kernel of {} not found", c.display())));
        // A number from 1, an id, and the first for an id that is not there.
        let pick = |want| pick_in(&d, &list, want).map(|(p, _)| p);
        assert_eq!([pick("2"), pick("a"), pick("b"), pick("c"), pick("gone")], [Ok(a), Ok(a), Ok(b), Ok(c), Ok(b)]);
        assert_eq!((pick("0"), pick("4")), (Err("no BLS entry number 0".into()), Err("no BLS entry number 4".into())));
        assert_eq!(pick_in(&d, &[], "gone").map(|(p, _)| p), Err("no BLS entries".into()));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unified_kernel_images_of_a_root() {
        let d = root(
            "type2",
            &[
                ("loader/entries/named.conf", "title By its entry\nuki /EFI/Linux/test.efi\noptions from=entry\n"),
                ("loader/entries/gone.conf", "efi /EFI/Linux/gone.efi\n"),
                ("EFI/Linux/junk.efi", "not one"),
            ],
        );
        let rel = "PRETTY_NAME=\"Fedora Linux 44\"\nID=fedora\nVERSION_ID=44";
        let parts: [(&str, &[u8]); 3] =
            [(".osrel", rel.as_bytes()), (".cmdline", b"composefs=abc rw\n\0"), (".linux", b"KERNEL")];
        let uki = uki::tests::fake(&d.join("EFI/Linux"), &parts);
        let list = entries_in(&d);
        // The one found on its own has its ID for a sort-key, so it is first; then the one with a version.
        let [(found, ef), (named, en), (gone, eg)] = &list[..] else { panic!("{list:?}") };
        assert_eq!(
            (found, named, gone),
            (&uki, &d.join("loader/entries/named.conf"), &d.join("loader/entries/gone.conf"))
        );
        let made = Entry {
            title: Some("Fedora Linux 44".into()),
            version: Some("44".into()),
            sort_key: Some("fedora".into()),
            efi: Some("/EFI/Linux/test.efi".into()),
            options: vec!["composefs=abc rw".into()],
            osrel: Some(rel.into()),
            ..Default::default()
        };
        assert_eq!(*ef, made);
        assert_eq!(
            (entry_id_in(&d, found, ef), entry_files(ef)),
            ("test".to_string(), vec!["/EFI/Linux/test.efi".to_string()])
        );
        // An entry that names it keeps its own title and options.
        let kept =
            Entry { title: Some("By its entry".into()), sort_key: None, options: vec!["from=entry".into()], ..made };
        assert_eq!(*en, kept);
        assert_eq!((eg.title.as_deref(), &eg.osrel, eg.options.len()), (None, &None, 0));
        assert_eq!(boot_files_in(&d, gone, eg), Err(format!("UKI of {} not found", gone.display())));
        fs::remove_file(d.join("loader/entries/named.conf")).unwrap();
        fs::remove_file(d.join("loader/entries/gone.conf")).unwrap();
        assert!(found_in(&d));
        // Another file by its name in boot/ is the one that boots: the entry is made of that one.
        fs::create_dir_all(d.join("boot/EFI/Linux")).unwrap();
        let boot = uki::tests::fake(&d.join("boot/EFI/Linux"), &[(".osrel", b"NAME=Other\nID=boot"), (".linux", b"K")]);
        let made: Vec<_> = entries_in(&d).into_iter().map(|(_, e)| (e.sort_key.unwrap(), e.title.unwrap())).collect();
        assert_eq!(made, [("boot".to_string(), "Other".to_string()), ("fedora".into(), "Other".into())]);
        fs::remove_file(boot).unwrap();
        fs::remove_file(uki).unwrap();
        assert!(!found_in(&d) && entries_in(&d).is_empty());
        fs::remove_dir_all(d).unwrap();
    }
}
