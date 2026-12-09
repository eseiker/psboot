//! Boot Loader Specification entries of a root: type 1 (loader/entries/*.conf) and type 2 (EFI/Linux/*.efi),
//! read and ordered as systemd-boot does; and what a root without any boots ([`unlisted`]).
mod pattern;
mod unlisted;
mod version;

use crate::{MNT, log, rooted, uki};
use pattern::glob;
use std::cmp::Ordering;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use version::vercmp;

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
    /// The UKI's profile it boots, from 0, and that profile's ID=.
    pub profile: u32,
    pub profile_id: Option<String>,
    /// Its file's boot counter: tries left, and done.
    pub tries: Option<(u32, u32)>,
    /// The UKI it boots from a URL (`uki-url`).
    pub uki_url: Option<String>,
    /// The UKI file it boots, when that is known without looking `efi` up: one found on its own, or fetched.
    pub file: Option<PathBuf>,
    /// A DeviceTree for its kernel, and overlays over it.
    pub devicetree: Option<String>,
    pub overlays: Vec<String>,
    /// Its id, when its file's name is not it: one found without an entry file ([`unlisted`]).
    pub id: Option<String>,
    /// An EFI program that is not Linux (`efi` that names no UKI, `efi-next-boot`): the firmware starts it.
    pub program: bool,
    /// Its kernel or EFI program is not on its root: systemd-boot leaves such an entry out; psboot sorts it last
    /// and leaves it out of a disk's menu ([`crate::disk`]).
    pub missing: bool,
}

/// A file name's boot counter, `+LEFT[-DONE]` before its extension, as systemd-boot reads it: the name
/// without it, and the two.
pub fn counter(name: &str) -> (String, Option<(u32, u32)>) {
    let none = || (name.to_string(), None);
    let Some((stem, ext)) = name.rsplit_once('.') else { return none() };
    let Some((base, c)) = stem.rsplit_once('+') else { return none() };
    let num = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten();
    let tries = match c.split_once('-') {
        Some((l, d)) => num(l).zip(num(d)),
        None => num(c).map(|l| (l, 0)),
    };
    match tries {
        Some(t) => (format!("{base}.{ext}"), Some(t)),
        None => none(),
    }
}

/// The name its file is renamed to when it boots: a try fewer left, one more done.
fn next(name: &str) -> Option<String> {
    let (plain, (left, done)) = match counter(name) {
        (p, Some(t)) => (p, t),
        _ => return None,
    };
    let (base, ext) = plain.rsplit_once('.')?;
    Some(format!("{base}+{}-{}.{ext}", left.saturating_sub(1), done.saturating_add(1)))
}

/// Counts a boot of the entry in `file` as systemd-boot does: renames it to [`next`], and returns that. None
/// when it has no counter.
pub fn count_boot(file: &Path) -> Option<io::Result<PathBuf>> {
    let to = file.with_file_name(next(file.file_name()?.to_str()?)?);
    Some(rename_new(file, &to).map(|()| to))
}

/// Renames `from` to `to`, never over a file there.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (f, t, cwd) = (c(from)?, c(to)?, libc::AT_FDCWD);
    if unsafe { libc::syscall(libc::SYS_renameat2, cwd, f.as_ptr(), cwd, t.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        // A file system that does not know the flag.
        e if e.raw_os_error() == Some(libc::EINVAL) => match fs::symlink_metadata(to) {
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
            Err(_) => fs::rename(from, to),
        },
        e => Err(e),
    }
}

/// The path of `file`, on the root mounted on `root`, as systemd-bless-boot is told it (LoaderBootCountPath):
/// from the top of the partition with `loader`.
pub fn loader_path(root: &Path, file: &Path) -> Option<String> {
    let rel = file.strip_prefix(top(root)).ok()?.to_string_lossy().into_owned();
    Some(format!("\\{}", rel.replace('/', "\\")))
}

/// The top of the boot partition on `root`: the root itself when it is one, else its /boot.
pub fn top(root: &Path) -> PathBuf {
    let dir = crate::config::dir(root);
    root.join(dir.strip_suffix(crate::config::DIR).unwrap_or_default())
}

/// This machine's architecture as UEFI names it, which an entry's `architecture` must be for it to be shown.
pub const ARCH: &str = if cfg!(target_arch = "x86_64") {
    "x64"
} else if cfg!(target_arch = "x86") {
    "ia32"
} else if cfg!(target_arch = "aarch64") {
    "aa64"
} else if cfg!(target_arch = "arm") {
    "arm"
} else if cfg!(target_arch = "riscv64") {
    "riscv64"
} else if cfg!(target_arch = "riscv32") {
    "riscv32"
} else if cfg!(target_arch = "loongarch64") {
    "loongarch64"
} else {
    "loongarch32"
};

/// The keys that say what an entry boots: an entry has one of them, maybe more than once.
const LOADERS: [&str; 5] = ["linux", "uki", "uki-url", "efi", "efi-next-boot"];

/// Type 1, as systemd-boot reads it (boot_entry_add_type1): `uki` is read as `efi`, `efi-next-boot` is an `efi` that
/// is not Linux whatever it names, the last of a key that is given twice counts, `initrd`, `options` and
/// `devicetree-overlay` add up. Two of [`LOADERS`] (`linux` and
/// `uki`, say) make a bad entry. A `uki-url` of ":<name>" is <name> beside the URL psboot came from
/// (LoaderDeviceURL). None: an entry for another architecture, or one beside a URL when psboot came from none.
fn parse(text: &str) -> Result<Option<Entry>, String> {
    let mut e = Entry::default();
    let mut boots: Option<&str> = None;
    for (k, v) in key_values(text) {
        if LOADERS.contains(&k) {
            if let Some(was) = boots.filter(|was| *was != k) {
                return Err(format!("both {was} and {k}"));
            }
            boots = Some(k);
        }
        let v = v.to_string();
        match k {
            "title" => e.title = Some(v),
            "version" => e.version = Some(v),
            "machine-id" => e.machine_id = Some(v),
            "sort-key" => e.sort_key = Some(v),
            "linux" => e.linux = v,
            "initrd" => e.initrd.push(v),
            "efi" | "uki" | "efi-next-boot" => {
                e.program = k == "efi-next-boot";
                e.efi = Some(v);
            }
            "options" => e.options.push(v),
            "profile" => match number(&v) {
                Some(n) => e.profile = n,
                None => log!("profile {v}: not a number, ignored"),
            },
            "uki-url" => match beside(&v, crate::efivar::text("LoaderDeviceURL").as_deref()) {
                Some(u) => e.uki_url = Some(u),
                None => return Ok(None),
            },
            "devicetree" => e.devicetree = Some(v),
            "devicetree-overlay" => e.overlays.extend(v.split_whitespace().map(String::from)),
            "architecture" if !v.eq_ignore_ascii_case(ARCH) => return Ok(None),
            _ => {}
        }
    }
    match boots {
        None => Err("neither linux nor uki nor efi nor uki-url".into()),
        Some(_) => Ok(Some(e)),
    }
}

/// An entry file's keys and values as systemd-boot's line_get_key_value reads them: lines end at a CR or LF;
/// the key ends at a space or tab; a value is what follows those, without the quotes around it.
fn key_values(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let blank = |c: char| c == ' ' || c == '\t';
    text.split(['\n', '\r']).map(move |l| l.trim_matches(blank)).filter(|l| !l.starts_with('#')).filter_map(move |l| {
        let (k, v) = l.split_once(blank)?;
        let v = v.trim_start_matches(blank);
        Some((k, unquote(v)))
    })
}

fn unquote(v: &str) -> &str {
    match v.chars().next() {
        Some(q @ ('"' | '\'')) if v.ends_with(q) => v.get(1..v.len() - 1).unwrap_or_default(),
        _ => v,
    }
}

/// A `profile`: digits only, below u32::MAX.
fn number(v: &str) -> Option<u32> {
    let digits = !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| v.parse().ok()).flatten().filter(|n| *n < u32::MAX)
}

/// `url`, or for ":<name>" <name> beside `origin`; None without one.
fn beside(url: &str, origin: Option<&str>) -> Option<String> {
    let Some(name) = url.strip_prefix(':') else { return Some(url.into()) };
    let origin = origin?;
    let dir = &origin[..origin.rfind('/').map_or(origin.len(), |i| i + 1)];
    Some(format!("{dir}{name}"))
}

/// The first of `keys` an os-release has: systemd-boot's name, version and sort-key of a UKI.
fn first<'a>(osrel: &'a str, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| uki::osrel(osrel, k))
}

const NAME: [&str; 4] = ["PRETTY_NAME", "IMAGE_ID", "NAME", "ID"];
const VERSION: [&str; 4] = ["IMAGE_VERSION", "VERSION", "VERSION_ID", "BUILD_ID"];
const SORT_KEY: [&str; 2] = ["IMAGE_ID", "ID"];

/// A UKI's own command line, when its entry gives none, its title and version, and its os-release; the title as
/// systemd-boot gives a profile's.
fn with_uki(mut e: Entry, info: Option<uki::Info>) -> Entry {
    let Some(i) = info else { return e };
    if e.options.is_empty() && !i.cmdline.is_empty() {
        e.options.push(i.cmdline);
    }
    if e.title.is_none()
        && let Some(n) = first(&i.osrel, &NAME)
    {
        let (title, id) = (uki::osrel(&i.profile, "TITLE"), uki::osrel(&i.profile, "ID"));
        e.title = Some(match (title, id) {
            (Some(t), _) => format!("{n} ({t})"),
            _ if e.profile == 0 => n.to_string(),
            (_, Some(id)) => format!("{n} ({id})"),
            _ => format!("{n} (Profile #{})", e.profile + 1),
        });
    }
    e.profile_id = uki::osrel(&i.profile, "ID").map(str::to_lowercase);
    e.version = e.version.or_else(|| first(&i.osrel, &VERSION).map(String::from));
    e.osrel = Some(i.osrel);
    e
}

/// GRUB's `$name` and `${name}` in an entry, as GRUB's blscfg reads it (Fedora's `$tuned_initrd` and
/// `$tuned_params`): from `env`, empty when it has none; an `initrd` line with one is a list.
fn grub_vars(e: &mut Entry, env: &[(String, String)]) {
    e.linux = expand(&e.linux, env).trim().to_string();
    let initrd = std::mem::take(&mut e.initrd).into_iter().flat_map(|i| match i.contains('$') {
        true => expand(&i, env).split_whitespace().map(String::from).collect(),
        false => vec![i],
    });
    e.initrd = initrd.collect();
    e.options = e.options.iter().map(|o| expand(o, env)).collect();
}

fn expand(s: &str, env: &[(String, String)]) -> String {
    let (mut out, mut rest) = (String::new(), s);
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, tail) = match after.strip_prefix('{').and_then(|a| a.split_once('}')) {
            Some(split) => split,
            None => after.split_at(after.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(after.len())),
        };
        match name {
            "" => out.push('$'),
            n => out.push_str(env.iter().find(|(k, _)| k == n).map_or("", |(_, v)| v)),
        }
        rest = tail;
    }
    out + rest
}

/// The type 1 files of `dir` that are entries, as they are written.
fn confs(dir: &Path) -> impl Iterator<Item = (PathBuf, Entry)> {
    files(dir, "conf").into_iter().filter_map(|p| {
        let skip = |why: String| log!("skipping {}: {why}", p.display());
        let text = crate::read_text(&p, ENTRY_MAX).map_err(|e| skip(e.to_string())).ok()?;
        let e = parse(&text).map_err(|e| skip(e.to_string())).ok()??;
        Some((p, e))
    })
}

/// Whether a profile's CONDITION_TPM= and CONDITION_SECUREBOOT= hold, and CONDITION_NETBOOT= (psboot reads a
/// disk's UKIs: no network boot).
fn shown(profile: &str) -> bool {
    let state = |key: &str| match key {
        "CONDITION_TPM" => crate::tpm::there(),
        "CONDITION_SECUREBOOT" => crate::kexec::locked_down(),
        _ => false,
    };
    ["CONDITION_TPM", "CONDITION_SECUREBOOT", "CONDITION_NETBOOT"]
        .into_iter()
        .all(|k| uki::osrel(profile, k).and_then(crate::boolean).is_none_or(|want| want == state(k)))
}

/// The entry files of `dir` as systemd-boot takes them: ending in .`ext`, the case aside, and not hidden or
/// `auto-` (its own entries' names).
fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let named = |p: &Path| {
        let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        n.strip_suffix(ext).is_some_and(|s| s.ends_with('.')) && !n.starts_with('.') && !n.starts_with("auto-")
    };
    // Files only: a link may lead to a device that opening is enough to start (a watchdog).
    fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| named(p) && p.is_file()).collect())
        .unwrap_or_default()
}

/// What systemd-boot orders an entry by (boot_entry_compare), worked out once.
struct Rank<'a> {
    missing: bool,
    dead: bool,
    sort_key: Option<&'a str>,
    machine_id: Option<&'a str>,
    version: &'a str,
    profile: u32,
    /// Its id without a profile: the file name, lowercase, without a boot counter.
    id: String,
    /// A UKI's profile after the first, found on its own.
    profiled: bool,
    tries: Option<(u32, u32)>,
}

impl<'a> Rank<'a> {
    fn of(file: &Path, e: &'a Entry) -> Self {
        Rank {
            missing: e.missing,
            dead: e.tries.is_some_and(|(left, _)| left == 0),
            sort_key: e.sort_key.as_deref(),
            machine_id: e.machine_id.as_deref(),
            version: e.version.as_deref().unwrap_or_default(),
            profile: e.profile,
            id: counter(&file.file_name().unwrap_or_default().to_string_lossy()).0.to_lowercase(),
            profiled: !profile(file, e).is_empty(),
            tries: e.tries,
        }
    }

    /// Entries whose kernel is not there last, then those without tries left; those with a sort-key first, by it, machine-id, newest version and
    /// profile; then by id, newest first; a UKI's profiles in order; then the most tries left, the fewest done.
    fn cmp(&self, o: &Self) -> Ordering {
        let keyed = || match (self.sort_key, o.sort_key) {
            (Some(a), Some(b)) => a
                .cmp(b)
                .then(self.machine_id.cmp(&o.machine_id))
                .then_with(|| vercmp(o.version, self.version))
                .then(self.profile.cmp(&o.profile)),
            _ => Ordering::Equal,
        };
        let tries = || match (self.tries, o.tries) {
            (Some((la, da)), Some((lb, db))) => lb.cmp(&la).then(da.cmp(&db)),
            _ => Ordering::Equal,
        };
        self.missing
            .cmp(&o.missing)
            .then(self.dead.cmp(&o.dead))
            .then(self.sort_key.is_none().cmp(&o.sort_key.is_none()))
            .then_with(keyed)
            .then_with(|| vercmp(&o.id, &self.id))
            .then_with(|| if self.profiled && o.profiled { self.profile.cmp(&o.profile) } else { Ordering::Equal })
            .then_with(tries)
    }
}

fn sort(v: &mut Vec<(PathBuf, Entry)>) {
    let order = {
        let ranks: Vec<Rank> = v.iter().map(|(p, e)| Rank::of(p, e)).collect();
        let mut order: Vec<usize> = (0..v.len()).collect();
        order.sort_by(|&a, &b| ranks[a].cmp(&ranks[b]));
        order
    };
    *v = order.into_iter().map(|i| std::mem::take(&mut v[i])).collect();
}

/// Where type 1 entries are: the first of these on a root that is there, its /boot or an ESP or XBOOTLDR.
const ENTRY_DIRS: [&str; 2] = ["boot/loader/entries", "loader/entries"];
/// Where type 2 entries (UKIs found on their own) are.
const UKI_DIRS: [&str; 2] = ["boot/EFI/Linux", "EFI/Linux"];
/// The most of an entry file that is read.
const ENTRY_MAX: u64 = 64 << 10;

/// A root mounted on a directory, and its entries.
#[derive(Clone, Copy)]
pub struct Root<'a>(pub &'a Path);

/// The root psboot boots from, mounted on [`MNT`].
pub fn mounted() -> Root<'static> {
    Root(Path::new(MNT))
}

impl Root<'_> {
    /// Every entry, in boot order; of a file system without any, what it boots without ([`Root::unlisted`]).
    pub fn entries(self) -> Vec<(PathBuf, Entry)> {
        let mut v = self.entries_dir().map(|d| self.type1(&d)).unwrap_or_default();
        let mut seen = vec![];
        for d in UKI_DIRS.iter().filter_map(|d| self.real(d)) {
            v.extend(self.type2(&d, &mut seen));
        }
        sort(&mut v);
        if v.is_empty()
            && let Some((uuid, subvolume)) = crate::disk::whole(self.0)
        {
            return self.unlisted(&uuid, subvolume.as_deref());
        }
        v
    }

    /// What it boots without Boot Loader Specification entries, as the file system `uuid` or its btrfs
    /// `subvolume`: the Linux entries of its GRUB configuration, else the kernels in its /boot.
    pub fn unlisted(self, uuid: &str, subvolume: Option<&str>) -> Vec<(PathBuf, Entry)> {
        unlisted::entries(self, uuid, subvolume)
    }

    /// Whether it has entries: the first one says so, and no more of them is read.
    pub fn found(self) -> bool {
        let ukis = |d: PathBuf| files(&d, "efi").iter().filter_map(|p| self.uki(p)).any(|p| uki::info(&p).is_ok());
        self.entries_dir().is_some_and(|d| confs(&d).next().is_some())
            || UKI_DIRS.iter().filter_map(|d| self.real(d)).any(ukis)
    }

    fn entries_dir(self) -> Option<PathBuf> {
        ENTRY_DIRS.iter().filter_map(|d| self.real(d)).find(|d| d.is_dir())
    }

    /// `rel` on the root, through no link that leads out of it ([`rooted::real`]).
    fn real(self, rel: impl AsRef<Path>) -> Option<PathBuf> {
        rooted::real(self.0, rel).ok()
    }

    /// The file a UKI `listed` in its directory is, a link followed as the root has it.
    fn uki(self, listed: &Path) -> Option<PathBuf> {
        self.real(listed.strip_prefix(self.0).ok()?).filter(|f| f.is_file())
    }

    /// GRUB's variables in its entries come from the root's [`Root::grubenv`].
    fn type1(self, dir: &Path) -> Vec<(PathBuf, Entry)> {
        let env = std::cell::OnceCell::new();
        confs(dir)
            .map(|(p, mut e)| {
                if [&e.linux].into_iter().chain(&e.initrd).chain(&e.options).any(|v| v.contains('$'))
                    && let Some(env) = env.get_or_init(|| self.grubenv())
                {
                    grub_vars(&mut e, env);
                }
                e.tries = counter(&p.file_name().unwrap_or_default().to_string_lossy()).1;
                let file = e.efi.as_deref().filter(|_| e.linux.is_empty()).and_then(|f| self.resolve(f));
                e.missing = match (&e.efi, e.linux.is_empty()) {
                    (_, false) => self.resolve(&e.linux).is_none(),
                    (efi, true) => efi.is_some() && file.is_none(),
                };
                e.program |= file.as_deref().is_some_and(uki::program);
                let info = file.filter(|_| !e.program).and_then(|f| info_of(&f, e.profile));
                (p, with_uki(e, info))
            })
            .collect()
    }

    /// GRUB's environment block on the root (grub2-editenv's), its variables; None without one.
    fn grubenv(self) -> Option<Vec<(String, String)>> {
        const AT: [&str; 4] = ["boot/grub2/grubenv", "grub2/grubenv", "boot/grub/grubenv", "grub/grubenv"];
        let f = AT.iter().filter_map(|p| self.real(p)).find(|f| f.is_file())?;
        let text = crate::read_text(&f, 64 << 10).ok()?;
        let vars = text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('='));
        Some(vars.map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }

    /// UKIs found on their own, as systemd-boot finds them: an entry for each profile whose conditions hold and
    /// whose os-release names it. Each boots its own file; one `seen` in another directory already (boot/ is a
    /// link to the root, as on a /boot of its own) is left out.
    fn type2(self, dir: &Path, seen: &mut Vec<(u64, u64)>) -> Vec<(PathBuf, Entry)> {
        let mut v = vec![];
        for p in files(dir, "efi") {
            let Some(efi) = p.strip_prefix(self.0).ok().map(|r| format!("/{}", r.to_string_lossy())) else { continue };
            let Some(file) = self.uki(&p) else { continue };
            let Some(id) = file_id(&file).filter(|f| !seen.contains(f)) else { continue };
            seen.push(id);
            let Ok(own) = uki::info(&file) else { continue };
            let tries = counter(&p.file_name().unwrap_or_default().to_string_lossy()).1;
            for n in 0..own.profiles {
                let shown = |i: &uki::Info| shown(&i.profile) && first(&i.osrel, &NAME).is_some();
                let Some(i) = info_of(&file, n).filter(shown) else { continue };
                let sort_key = first(&i.osrel, &SORT_KEY).map(String::from);
                let e = Entry {
                    efi: Some(efi.clone()),
                    file: Some(file.clone()),
                    sort_key,
                    profile: n,
                    tries,
                    ..Default::default()
                };
                v.push((p.clone(), with_uki(e, Some(i))));
            }
        }
        v
    }

    /// The kernel and initrd to kexec: the entry's, its initrds joined in order, or split out of its UKI, the
    /// files it writes for that in `scratch`.
    pub fn boot_files(self, conf: &Path, e: &Entry, scratch: &Path) -> Result<(PathBuf, PathBuf), String> {
        let missing = |what: &str| format!("{what} of {} not found", conf.display());
        if !e.linux.is_empty() {
            let kernel = self.resolve(&e.linux).ok_or_else(|| missing("kernel"))?;
            let initrds: Vec<PathBuf> = e
                .initrd
                .iter()
                .map(|i| self.resolve(i).ok_or_else(|| missing(&format!("initrd {i}"))))
                .collect::<Result<_, _>>()?;
            let initrd = match &initrds[..] {
                [one] => one.clone(),
                all => joined(all, &scratch.join("initrds")).map_err(|err| format!("{}: {err}", conf.display()))?,
            };
            return Ok((kernel, initrd));
        }
        let efi = self.uki_file(e).ok_or_else(|| missing("UKI"))?;
        crate::open_file(&efi, 0)
            .and_then(|mut f| uki::split_at(&mut f, scratch, e.profile))
            .map_err(|err| format!("{}: {err}", efi.display()))
    }

    /// The entry's UKI, when that is what it boots.
    pub fn uki_file(self, e: &Entry) -> Option<PathBuf> {
        if !e.linux.is_empty() {
            return None;
        }
        e.file.clone().or_else(|| self.resolve(e.efi.as_ref()?))
    }

    /// The same entry after updates: as a [`Layout`] knows it, else the file name; a UKI in EFI/Linux whose name
    /// one in boot/EFI/Linux has too, as EFI/Linux/<name>.
    pub fn entry_id(self, conf: &Path, e: &Entry) -> String {
        let args: Vec<&str> = words(e).collect();
        let name = counter(&conf.file_name().unwrap_or_default().to_string_lossy()).0;
        let stem = || {
            if let Some(id) = &e.id {
                return id.clone();
            }
            let dir = if self.namesake(conf) { format!("{}/", UKI_DIRS[1]) } else { String::new() };
            dir + &Path::new(&name).file_stem().unwrap_or_default().to_string_lossy() + &profile(conf, e)
        };
        layout(|l| l.id(self.0, &args)).unwrap_or_else(stem)
    }

    /// Whether `file` is a UKI in EFI/Linux, and boot/EFI/Linux has another by its name, which systemd-boot names
    /// as it does (an ESP's and an XBOOTLDR's).
    fn namesake(self, file: &Path) -> bool {
        let plain = |p: &Path| counter(&p.file_name().unwrap_or_default().to_string_lossy()).0.to_lowercase();
        let id = |p: &Path| self.uki(p).as_deref().and_then(file_id);
        let [boot, top] = UKI_DIRS.map(|d| self.real(d));
        file.parent().is_some_and(|d| Some(d) == top.as_deref())
            && files(&boot.unwrap_or_default(), "efi").iter().any(|o| plain(o) == plain(file) && id(o) != id(file))
    }

    /// psboot.entry=: the entry of `list`, the root's, that `want` names ([`named`]); else the first.
    pub fn pick<'l>(self, list: &'l [(PathBuf, Entry)], want: Option<&str>) -> Result<&'l (PathBuf, Entry), String> {
        let Some(want) = want else { return list.first().ok_or_else(|| "no BLS entries".to_string()) };
        match list.iter().find(|(p, e)| named(&self.entry_id(p, e), &loader_id(p, e), want)) {
            Some(x) => Ok(x),
            None => {
                log!("no BLS entry {want}; booting the default one");
                list.first().ok_or_else(|| "no BLS entries".to_string())
            }
        }
    }

    /// The entry's tree: the root itself, unless a [`Layout`] says otherwise.
    pub fn tree(self, args: &[String]) -> PathBuf {
        self.0.join(tree_of(args).unwrap_or_default().trim_start_matches('/'))
    }

    /// A file an entry names, relative to /boot, which may be a directory of the root, as it is or as the
    /// root's btrfs subvolume moves it ([`crate::fslayout`]); found as the root sees it ([`rooted::real`]), never
    /// out of it.
    pub fn resolve(self, p: &str) -> Option<PathBuf> {
        self.resolve_in(p, crate::disk::subvolume(self.0).as_deref())
    }

    fn resolve_in(self, p: &str, subvolume: Option<&str>) -> Option<PathBuf> {
        let p = p.trim_start_matches('/');
        if Path::new(p).components().any(|c| c == std::path::Component::ParentDir) {
            return None;
        }
        let at = |p: &str| [Path::new("boot").join(p), p.into()];
        crate::fslayout::paths(p, subvolume).flat_map(at).filter_map(|p| self.real(p)).find(|f| f.is_file())
    }
}

/// The headers of profile `n` of the UKI `file`.
fn info_of(file: &Path, n: u32) -> Option<uki::Info> {
    uki::info_at(&mut crate::open_file(file, 0).ok()?, n).ok()
}

/// A file's device and inode: the same file by two names has the one.
fn file_id(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// `files` one after the other in `to`, each padded to 4 bytes, as the kernel reads concatenated cpio archives;
/// none is an empty archive, which kexec_file_load takes for no initrd.
pub fn joined(files: &[PathBuf], to: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(to.parent().unwrap_or(to))?;
    let mut out = fs::File::create(to)?;
    if files.is_empty() {
        out.write_all(crate::cpio::EMPTY)?;
    }
    for f in files {
        let n = io::copy(&mut crate::open_file(f, 0)?, &mut out)?;
        out.write_all(&[0; 3][..(n.next_multiple_of(4) - n) as usize])?;
    }
    Ok(to.to_path_buf())
}

/// The files [`Root::boot_files`] reads, as the entry names them.
pub fn entry_files(e: &Entry) -> Vec<String> {
    if e.uki_url.is_some() {
        return vec![];
    }
    if e.linux.is_empty() {
        return e.efi.iter().cloned().collect();
    }
    [&e.linux].into_iter().chain(&e.initrd).chain(e.devicetree.as_ref()).cloned().collect()
}

fn words(e: &Entry) -> impl Iterator<Item = &str> {
    e.options.iter().flat_map(|v| v.split_whitespace())
}

pub fn options(e: &Entry) -> Vec<String> {
    words(e).map(String::from).collect()
}

/// How a system lays out what an entry boots on its root, as a plugin knows it.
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

/// The entry's tree relative to its root, as a [`Layout`] knows it.
pub fn tree_of(args: &[String]) -> Option<String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    layout(|l| l.tree(&args))
}

/// The entry's id as systemd-boot gives it, in LoaderEntries: its file's name, lowercase, and a UKI's profile
/// after the first, as `@<ID=>` or `@<number>`.
pub fn loader_id(file: &Path, e: &Entry) -> String {
    if let Some(id) = &e.id {
        return id.clone();
    }
    (counter(&file.file_name().unwrap_or_default().to_string_lossy()).0 + &profile(file, e)).to_lowercase()
}

fn profile(file: &Path, e: &Entry) -> String {
    if e.profile == 0 || file.extension().is_none_or(|x| !x.eq_ignore_ascii_case("efi")) {
        return String::new();
    }
    format!("@{}", e.profile_id.clone().unwrap_or_else(|| e.profile.to_string()))
}

pub fn title(conf: &Path, e: &Entry) -> String {
    e.title.clone().unwrap_or_else(|| conf.display().to_string())
}

/// Whether the entry with psboot's `id` and systemd-boot's [`loader_id`] is `want`: the one, or the other
/// case aside, which may be a glob.
pub fn named(id: &str, loader_id: &str, want: &str) -> bool {
    id == want || glob(want.to_lowercase().as_bytes(), loader_id.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uki_url_and_devicetree() {
        assert_eq!(beside(":b.efi", Some("http://h/d/a.efi")).unwrap(), "http://h/d/b.efi");
        assert_eq!(beside("https://x/y.efi", None).unwrap(), "https://x/y.efi");
        assert_eq!(beside(":b.efi", None), None);
        assert_eq!(parse("uki-url :b.efi\n"), Ok(None), "hidden, as systemd-boot hides it");
        let e = parse("uki-url http://h/a.efi\ndevicetree /dtb/x.dtb\ndevicetree-overlay /a.dtbo /b.dtbo")
            .unwrap()
            .unwrap();
        assert_eq!(e.uki_url.as_deref(), Some("http://h/a.efi"));
        assert_eq!((e.devicetree.as_deref(), e.overlays.len()), (Some("/dtb/x.dtb"), 2));
        assert!(entry_files(&e).is_empty());
    }

    #[test]
    fn as_systemd_boot_names_them() {
        let f = &loader_id(Path::new("/mnt/loader/entries/os_Fedora-44-1.conf"), &Entry::default());
        assert!(named("abc", f, "os_fedora-44-1.conf") && named("abc", f, "os_*-1.conf"));
        assert!(named("abc", f, "abc") && !named("abc", f, "os_fedora") && !named("abc", f, "*-2.conf"));
        // A UKI's profiles after the first: by their ID=, else their number; not an entry file's.
        let uki = Path::new("/mnt/EFI/Linux/Fedora.efi");
        let p = |n, id: Option<&str>| Entry { profile: n, profile_id: id.map(String::from), ..Default::default() };
        assert_eq!(
            [loader_id(uki, &p(0, Some("a"))), loader_id(uki, &p(1, Some("rescue"))), loader_id(uki, &p(2, None))],
            ["fedora.efi", "fedora.efi@rescue", "fedora.efi@2"]
        );
        assert_eq!(loader_id(Path::new("/l/e.conf"), &p(1, None)), "e.conf");
    }

    #[test]
    fn keys_the_parser_does_not_know() {
        let e = parse("# a comment\ntitle\tA UKI #1\n  # indented\nuki /EFI/os/a.efi\nprofile 1\nsort-key fedora-0\n");
        let e = e.unwrap().unwrap();
        assert_eq!(e.efi.as_deref(), Some("/EFI/os/a.efi"));
        assert_eq!(e.title.as_deref(), Some("A UKI #1"));
        assert_eq!(e.sort_key.as_deref(), Some("fedora-0"));
        assert!(e.linux.is_empty());
        // The last of a key, every initrd and options line; neither linux nor efi is no entry.
        let e = parse("linux /a\nlinux\t/k\ninitrd /i1\ninitrd /i2\noptions a#b\noptions c\nmachine-id m\n")
            .unwrap()
            .unwrap();
        assert_eq!(
            (e.linux.as_str(), e.initrd.len(), options(&e), e.machine_id.as_deref()),
            ("/k", 2, vec!["a#b".to_string(), "c".into()], Some("m"))
        );
        assert!(parse("title x\noptions y\n").is_err() && parse("linux\n").is_err());
        // Only systemd-boot's spellings of a key.
        let e = parse("linux /k\nmachine_id m\nsort_key s\nTitle T\n").unwrap().unwrap();
        assert_eq!((e.machine_id, e.sort_key, e.title), (None, None, None));
        // An entry for another architecture is hidden; one for this one, or for any, is not.
        let other = if ARCH == "x64" { "aa64" } else { "x64" };
        assert_eq!(parse(&format!("linux /k\narchitecture {other}\n")), Ok(None));
        let here = parse(&format!("linux /k\narchitecture {}\n", ARCH.to_uppercase())).unwrap();
        assert!(here.is_some() && parse("linux /k\n").unwrap().is_some());
    }

    #[test]
    fn lines_as_systemd_boot_reads_them() {
        let e = parse("title \"A title\"\r\nversion 'v1'\rlinux \t /k\t \noptions \"a b\" c\"\nsort-key \"\n").unwrap();
        let e = e.unwrap();
        assert_eq!((e.title.as_deref(), e.version.as_deref(), e.linux.as_str()), (Some("A title"), Some("v1"), "/k"));
        // The first and last character go when they are the same quote, inner ones or not; one alone is empty.
        assert_eq!((options(&e), e.sort_key.as_deref()), (vec!["a".to_string(), "b\"".into(), "c".into()], Some("")));
        assert_eq!(parse("title 'mixed\"\nlinux /k\n").unwrap().unwrap().title.as_deref(), Some("'mixed\""));
        // A key without a value is no line; a profile that is not a number leaves the one before.
        let e = parse("linux /k\ntitle\ntitle   \nprofile 2\nprofile x\nprofile -1\nprofile 4294967295\n").unwrap();
        assert_eq!(e.map(|e| (e.title, e.profile)), Some((None, 2)));
    }

    #[test]
    fn what_boots_it_once() {
        // Two keys that say what boots it: a bad entry, whichever comes first; the same key twice: the last.
        for two in [
            "linux /k\nuki /u.efi\n",
            "uki /u.efi\nlinux /k\n",
            "efi /a.efi\nuki /u.efi\n",
            "linux /k\nuki-url http://h/u.efi\n",
        ] {
            assert!(parse(two).is_err(), "{two}");
        }
        assert_eq!(parse("linux /k\nefi-next-boot /x.efi\n"), Err("both linux and efi-next-boot".into()));
        let next = parse("efi-next-boot /x.efi\n").unwrap().unwrap();
        assert_eq!((next.efi.as_deref(), next.program), (Some("/x.efi"), true));
        assert_eq!(parse("uki /a.efi\nuki /b.efi\n").unwrap().unwrap().efi.as_deref(), Some("/b.efi"));
        // Hidden for another architecture whatever came before; bad when the second loader comes first.
        let other = if ARCH == "x64" { "aa64" } else { "x64" };
        assert_eq!(parse(&format!("linux /k\narchitecture {other}\nuki /u.efi\n")), Ok(None));
        assert!(parse(&format!("linux /k\nuki /u.efi\narchitecture {other}\n")).is_err());
    }

    #[test]
    fn entry_file_names() {
        let d = root(
            "names",
            &[
                ("loader/entries/a.CONF", "linux /k\n"),
                ("loader/entries/.hidden.conf", "linux /k\n"),
                ("loader/entries/auto-windows.conf", "linux /k\n"),
                ("loader/entries/Auto-x.conf", "linux /k\n"),
                ("loader/entries/conf", "linux /k\n"),
                ("loader/entries/b.conf", "linux /k\n"),
            ],
        );
        let mut names: Vec<_> = Root(&d).entries().iter().map(|(p, e)| loader_id(p, e)).collect();
        names.sort();
        assert_eq!(names, ["a.conf", "b.conf"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn systemd_boot_order() {
        let e = |name: &str, text: &str| {
            let mut e = parse(&format!("linux /k\n{text}")).unwrap().unwrap();
            e.tries = counter(name).1;
            (PathBuf::from(name), e)
        };
        let mut v = vec![
            e("os-9.conf", "version 9"),
            e("dead+0-3.conf", "sort-key a"),
            e("os-10.conf", "version 1"),
            e("b-old.conf", "sort-key b\nversion 1.1"),
            e("b-new.conf", "sort-key b\nversion 1.10"),
            e("b-other.conf", "sort-key b\nmachine-id 2\nversion 9"),
            e("a.conf", "sort-key a\nversion 1"),
            e("t+1-2.conf", ""),
            e("t+1-1.conf", ""),
            e("t+3.conf", ""),
        ];
        sort(&mut v);
        let names: Vec<_> = v.iter().map(|(p, _)| p.to_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "a.conf",
                "b-new.conf",
                "b-old.conf",
                "b-other.conf",
                "t+3.conf",
                "t+1-1.conf",
                "t+1-2.conf",
                "os-10.conf",
                "os-9.conf",
                "dead+0-3.conf"
            ]
        );
    }

    /// What the root `d` boots an entry with, written inside it.
    fn files(d: &Path, conf: &Path, e: &Entry) -> Result<(PathBuf, PathBuf), String> {
        Root(d).boot_files(conf, e, &d.join("scratch"))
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
                ("boot/loader/entries/b.conf", "version 6.10\nlinux /vmlinuz-6.10\noptions root=LABEL=os rw\n"),
                ("boot/loader/entries/c.conf", "version 6.1\nlinux /none\ninitrd /none\noptions quiet\n"),
                ("boot/loader/entries/neither.conf", "title Neither\n"),
                ("boot/loader/entries/link.conf", "-> a.conf"),
                ("boot/loader/entries/a.txt", "linux /vmlinuz-6.2\n"),
                // An ESP's place, when /boot has none.
                ("loader/entries/esp.conf", "linux /vmlinuz-6.2\n"),
                ("boot/vmlinuz-6.2", "kernel"),
                ("boot/initrd-6.2", "initrd"),
                ("boot/ucode", "UC"),
                ("vmlinuz-6.10", "kernel"),
            ],
        );
        let list = Root(&d).entries();
        let names: Vec<_> = list.iter().map(|(p, _)| p.strip_prefix(&d).unwrap().to_str().unwrap()).collect();
        let dir = "boot/loader/entries";
        // c's kernel is not there: systemd-boot leaves it out, psboot puts it last.
        assert_eq!(names, [format!("{dir}/b.conf"), format!("{dir}/a.conf"), format!("{dir}/c.conf")]);
        assert!(Root(&d).found());
        let [(b, eb), (a, ea), (c, ec)] = &list[..] else { panic!("{list:?}") };
        assert_eq!([ea.missing, eb.missing, ec.missing], [false, false, true]);
        assert_eq!((title(a, ea), title(b, eb)), ("A".to_string(), b.display().to_string()));
        // Without a Layout (a plugin's), by file name.
        let ids = [Root(&d).entry_id(a, ea), Root(&d).entry_id(b, eb), Root(&d).entry_id(c, ec)];
        assert_eq!(ids, ["a", "b", "c"]);
        // /boot is a directory of the root, or the root itself.
        assert_eq!(files(&d, a, ea), Ok((d.join("boot/vmlinuz-6.2"), d.join("boot/initrd-6.2"))));
        assert_eq!(Root(&d).resolve("/vmlinuz-6.10"), Some(d.join("vmlinuz-6.10")));
        // From a btrfs top level, the root mounted as its subvolume.
        assert_eq!(Root(&d).resolve_in("/root/boot/vmlinuz-6.2", Some("/root")), Some(d.join("boot/vmlinuz-6.2")));
        assert_eq!(Root(&d).resolve("/root/boot/vmlinuz-6.2"), None, "no subvolume: the path is as it says");
        let above = format!("/../../{}/vmlinuz-6.10", d.file_name().unwrap().display());
        assert_eq!(Root(&d).resolve(&above), None, "a path that climbs out, even back in");
        // Every initrd, in order, each padded to 4 bytes; none is an empty one.
        let two = Entry { initrd: vec!["/initrd-6.2".into(), "/ucode".into()], ..ea.clone() };
        let (_, joined) = files(&d, a, &two).unwrap();
        assert_eq!(fs::read(joined).unwrap(), b"initrd\0\0UC\0\0");
        let (k, none) = files(&d, b, eb).unwrap();
        assert_eq!((k, fs::read(none).unwrap()), (d.join("vmlinuz-6.10"), crate::cpio::EMPTY.to_vec()));
        let gone = Entry { initrd: vec!["/initrd-6.2".into(), "/gone".into()], ..two };
        assert_eq!(files(&d, a, &gone), Err(format!("initrd /gone of {} not found", a.display())));
        assert_eq!(files(&d, c, ec), Err(format!("kernel of {} not found", c.display())));
        // An id, its file's name; the first for none, or for one that is not there: a number is no place in the list.
        let pick = |want| Root(&d).pick(&list, want).map(|(p, _)| p);
        assert_eq!([pick(Some("a")), pick(Some("b.conf")), pick(Some("c"))], [Ok(a), Ok(b), Ok(c)]);
        assert_eq!([pick(None), pick(Some("gone")), pick(Some("2"))], [Ok(b), Ok(b), Ok(b)]);
        assert_eq!(Root(&d).pick(&[], Some("gone")).map(|(p, _)| p), Err("no BLS entries".into()));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn grub_variables() {
        let env = "# GRUB Environment Block\nsaved_entry=f\ntuned_params=mitigations=off\ntuned_initrd=/t.img\n####";
        let d = root(
            "grubenv",
            &[
                ("boot/grub2/grubenv", env),
                (
                    "boot/loader/entries/f.conf",
                    "linux /k\ninitrd /i.img $tuned_initrd\noptions ro $tuned_params ${none}x\n",
                ),
                ("boot/k", "K"),
            ],
        );
        let [(_, e)] = &Root(&d).entries()[..] else { panic!() };
        assert_eq!(e.initrd, ["/i.img", "/t.img"]);
        assert_eq!(options(e), ["ro", "mitigations=off", "x"]);
        // Without a grubenv, as systemd-boot: the line as it is.
        fs::remove_file(d.join("boot/grub2/grubenv")).unwrap();
        let [(_, e)] = &Root(&d).entries()[..] else { panic!() };
        assert_eq!(e.initrd, ["/i.img $tuned_initrd"]);
        assert_eq!(
            (expand("$", &[]), expand("a$b-c ${d}e", &[("d".into(), "D".into())])),
            ("$".into(), "a-c De".into())
        );
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn efi_programs_that_are_not_linux() {
        let d = root(
            "programs",
            &[
                ("loader/entries/shell.conf", "title Shell\nefi /tools/shell.efi\noptions -nostartup\n"),
                ("loader/entries/uki.conf", "efi /EFI/Linux/test.efi\n"),
                ("loader/entries/next.conf", "efi-next-boot /EFI/Linux/test.efi\n"),
                ("loader/entries/gone.conf", "efi /tools/gone.efi\n"),
                ("loader/entries/text.conf", "efi /tools/text.efi\n"),
                ("tools/text.efi", "not a PE"),
                ("EFI/Linux/junk", ""),
            ],
        );
        fs::rename(uki::tests::fake(&d.join("tools"), &[(".text", b"code")]), d.join("tools/shell.efi")).unwrap();
        uki::tests::fake(&d.join("EFI/Linux"), &[(".osrel", b"NAME=Fedora"), (".linux", b"KERNEL")]);
        let list = Root(&d).type1(&d.join("loader/entries"));
        let of = |name: &str| &list.iter().find(|(p, _)| p.ends_with(name)).unwrap().1;
        // A PE without a .linux, and what efi-next-boot names; a UKI, a file that is no PE and none are not.
        let programs = ["shell.conf", "next.conf", "uki.conf", "gone.conf", "text.conf"].map(|n| of(n).program);
        assert_eq!(programs, [true, true, false, false, false]);
        let shell = of("shell.conf");
        assert_eq!((shell.title.as_deref(), options(shell)), (Some("Shell"), vec!["-nostartup".to_string()]));
        assert_eq!((of("uki.conf").title.as_deref(), &of("next.conf").title), (Some("Fedora"), &None));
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
            [(".osrel", rel.as_bytes()), (".cmdline", b"root=LABEL=os rw\n\0"), (".linux", b"KERNEL")];
        let uki = uki::tests::fake(&d.join("EFI/Linux"), &parts);
        let list = Root(&d).entries();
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
            file: Some(uki.clone()),
            options: vec!["root=LABEL=os rw".into()],
            osrel: Some(rel.into()),
            ..Default::default()
        };
        assert_eq!(*ef, made);
        assert_eq!(
            (Root(&d).entry_id(found, ef), entry_files(ef)),
            ("test".to_string(), vec!["/EFI/Linux/test.efi".to_string()])
        );
        // An entry that names it keeps its own title and options.
        let kept = Entry {
            title: Some("By its entry".into()),
            sort_key: None,
            file: None,
            options: vec!["from=entry".into()],
            ..made
        };
        assert_eq!(*en, kept);
        assert_eq!((eg.title.as_deref(), &eg.osrel, eg.options.len()), (None, &None, 0));
        assert_eq!(files(&d, gone, eg), Err(format!("UKI of {} not found", gone.display())));
        fs::remove_file(d.join("loader/entries/named.conf")).unwrap();
        fs::remove_file(d.join("loader/entries/gone.conf")).unwrap();
        assert!(Root(&d).found());
        fs::remove_file(uki).unwrap();
        assert!(!Root(&d).found() && Root(&d).entries().is_empty());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn never_a_file_out_of_the_root() {
        let out = root("out", &[("vmlinuz", "OUT"), ("entries/x.conf", "linux /vmlinuz\n")]);
        uki::tests::fake(&out, &[(".osrel", b"NAME=Out"), (".linux", b"OUT")]);
        let link = |to: &str| format!("-> {}", out.join(to).display());
        let d = root(
            "in",
            &[
                ("boot/vmlinuz-1", "IN"),
                ("boot/vmlinuz-out", &link("vmlinuz")),
                ("boot/vmlinuz-up", "-> ../../../../../../../../../vmlinuz"),
                // An absolute link is the root's own path, not psboot's.
                ("boot/vmlinuz-abs", "-> /boot/vmlinuz-1"),
                ("boot/loader/entries/out.conf", "linux /vmlinuz-out\n"),
                ("boot/loader/entries/abs.conf", "linux /vmlinuz-abs\n"),
                ("EFI/Linux/out.efi", &link("test.efi")),
            ],
        );
        let r = Root(&d);
        assert_eq!([r.resolve("/vmlinuz-out"), r.resolve("vmlinuz-up")], [None, None]);
        assert_eq!(r.resolve("/vmlinuz-abs"), Some(d.join("boot/vmlinuz-1")));
        let list = r.entries();
        let got: Vec<_> = list.iter().map(|(p, e)| (loader_id(p, e), files(&d, p, e).map(|(k, _)| k))).collect();
        let conf = d.join("boot/loader/entries/out.conf");
        assert_eq!(
            got,
            [
                ("abs.conf".to_string(), Ok(d.join("boot/vmlinuz-1"))),
                ("out.conf".into(), Err(format!("kernel of {} not found", conf.display())))
            ],
            "no UKI by a link out"
        );
        // Entries in a directory out of the root, by a link: none.
        fs::remove_dir_all(d.join("boot/loader")).unwrap();
        std::os::unix::fs::symlink(&out, d.join("boot/loader")).unwrap();
        assert!(r.entries().is_empty() && !r.found());
        fs::remove_dir_all(d).unwrap();
        fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn a_unified_kernel_image_by_one_name_in_two_places() {
        let d = root("namesake", &[]);
        let (boot, top) = (d.join("boot/EFI/Linux"), d.join("EFI/Linux"));
        fs::create_dir_all(&boot).unwrap();
        fs::create_dir_all(&top).unwrap();
        uki::tests::fake(&boot, &[(".osrel", b"NAME=Boot\nID=a"), (".linux", b"BOOT")]);
        uki::tests::fake(&top, &[(".osrel", b"NAME=Top\nID=a"), (".linux", b"TOP")]);
        // Two entries, each booting its own file; systemd-boot's id is the file's name for both, psboot's differs.
        let list = Root(&d).entries();
        let got: Vec<_> = list
            .iter()
            .map(|(p, e)| {
                let k = fs::read(files(&d, p, e).unwrap().0).unwrap();
                (e.title.clone().unwrap(), loader_id(p, e), Root(&d).entry_id(p, e), k)
            })
            .collect();
        let want = |t: &str, id: &str, k: &[u8]| (t.to_string(), "test.efi".to_string(), id.to_string(), k.to_vec());
        assert_eq!(got, [want("Boot", "test", b"BOOT"), want("Top", "EFI/Linux/test", b"TOP")]);
        assert_eq!(Root(&d).pick(&list, Some("EFI/Linux/test")).unwrap().1.title.as_deref(), Some("Top"));
        // The one file by both names (boot/ a link to the root, as on a /boot of its own): one entry.
        fs::remove_dir_all(d.join("boot")).unwrap();
        std::os::unix::fs::symlink(".", d.join("boot")).unwrap();
        let list = Root(&d).entries();
        let got: Vec<_> = list.iter().map(|(p, e)| (e.title.clone().unwrap(), Root(&d).entry_id(p, e))).collect();
        assert_eq!(got, [("Top".to_string(), "test".to_string())]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn boot_counting() {
        assert_eq!(counter("a+3.conf"), ("a.conf".into(), Some((3, 0))));
        assert_eq!(counter("a-b+0-4.efi"), ("a-b.efi".into(), Some((0, 4))));
        assert_eq!([counter("a+x.conf").1, counter("a+3-.conf").1, counter("a.conf").1], [None, None, None]);
        assert_eq!(
            [next("a+3.conf"), next("a+1-2.conf"), next("a+0-3.conf")].map(Option::unwrap),
            ["a+2-1.conf", "a+0-3.conf", "a+0-4.conf"]
        );
        let d = root(
            "count",
            &[
                ("boot/loader/entries/old+0-3.conf", "title Bad\nversion 9\nlinux /k\n"),
                ("boot/loader/entries/new+2-1.conf", "title New\nversion 2\nlinux /k\n"),
                ("boot/loader/entries/plain.conf", "title Plain\nversion 1\nlinux /k\n"),
            ],
        );
        let list = Root(&d).entries();
        let ids: Vec<_> = list.iter().map(|(p, e)| (loader_id(p, e), Root(&d).entry_id(p, e), e.tries)).collect();
        assert_eq!(
            ids,
            [
                ("plain.conf".to_string(), "plain".to_string(), None),
                ("new.conf".into(), "new".into(), Some((2, 1))),
                ("old.conf".into(), "old".into(), Some((0, 3))),
            ]
        );
        let to = count_boot(&list[1].0).unwrap().unwrap();
        assert_eq!(loader_path(&d, &to).unwrap(), "\\loader\\entries\\new+1-2.conf");
        assert!(d.join("boot/loader/entries/new+1-2.conf").is_file());
        assert!(count_boot(&list[0].0).is_none());
        // Never over an entry there already.
        fs::write(d.join("boot/loader/entries/new+0-3.conf"), "linux /other\n").unwrap();
        assert_eq!(count_boot(&to).unwrap().unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(to.is_file() && fs::read(d.join("boot/loader/entries/new+0-3.conf")).unwrap() == b"linux /other\n");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn names_and_versions_of_a_unified_kernel_image() {
        let made = |osrel: &str| {
            let i = uki::Info { cmdline: String::new(), osrel: osrel.into(), profiles: 1, profile: String::new() };
            let e = with_uki(Entry::default(), Some(i));
            (e.title, e.version)
        };
        let some = |t: &str, v: &str| (Some(t.to_string()), Some(v.to_string()));
        assert_eq!(made("ID=os\nBUILD_ID=7\nNAME=N\nVERSION_ID=1"), some("N", "1"));
        assert_eq!(made("ID=os\nIMAGE_ID=img\nVERSION=2 (two)\nIMAGE_VERSION=3"), some("img", "3"));
        assert_eq!(made("ID=os\nBUILD_ID=7"), some("os", "7"));
        assert_eq!(made("ID=a\nID=b"), (Some("b".into()), None), "the last of a key");
        // One that its os-release does not name is not found on its own.
        let d = root("unnamed", &[]);
        fs::create_dir_all(d.join("EFI/Linux")).unwrap();
        uki::tests::fake(&d.join("EFI/Linux"), &[(".osrel", b"VERSION_ID=1"), (".linux", b"K")]);
        assert!(Root(&d).entries().is_empty());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn profiles_of_a_unified_kernel_image() {
        let d = root("profiles", &[("loader/entries/p.conf", "uki /EFI/Linux/test.efi\nprofile 1\n")]);
        let parts: [(&str, &[u8]); 9] = [
            (".osrel", b"NAME=Fedora\nID=fedora"),
            (".cmdline", b"base"),
            (".linux", b"KERNEL"),
            (".profile", b"ID=default"),
            (".profile", b"ID=rescue\nTITLE=Rescue"),
            (".cmdline", b"rescue"),
            (".initrd", b"CPIO"),
            (".profile", b"ID=hidden\nCONDITION_TPM=yes\nCONDITION_SECUREBOOT=yes"),
            (".profile", b""),
        ];
        fs::create_dir_all(d.join("EFI/Linux")).unwrap();
        let uki = uki::tests::fake(&d.join("EFI/Linux"), &parts);
        let list = Root(&d).entries();
        let got: Vec<_> = list
            .iter()
            .map(|(p, e)| (loader_id(p, e), e.title.clone().unwrap_or_default(), options(e).join(" ")))
            .collect();
        let want = [
            ("test.efi", "Fedora", "base"),
            ("test.efi@rescue", "Fedora (Rescue)", "rescue"),
            ("test.efi@3", "Fedora (Profile #4)", "base"),
            ("p.conf", "Fedora (Rescue)", "rescue"),
        ];
        assert_eq!(got, want.map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())));
        let (k, i) = files(&d, &uki, &list[1].1).unwrap();
        assert_eq!((fs::read(k).unwrap(), fs::read(i).unwrap()), (b"KERNEL".to_vec(), b"CPIO".to_vec()));
        let (_, i) = files(&d, &uki, &list[0].1).unwrap();
        assert_eq!(fs::read(i).unwrap(), crate::cpio::EMPTY);
        fs::remove_dir_all(d).unwrap();
    }
}
