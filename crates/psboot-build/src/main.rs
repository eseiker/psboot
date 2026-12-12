//! psboot's initramfs, plugins, kernel and UKI from a kernel tree (build/kernel.sh's or a distribution's), and
//! the helpers around them; `usage()` lists the commands.
use psboot_core::cpio::{self, Entry};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

mod bzimage;

type Result<T = ()> = std::result::Result<T, String>;
/// Path, mode, bytes.
type Files = Vec<(String, u32, Vec<u8>)>;

/// The sets that come with psboot-build: their files' paths under sets/, modes and bytes.
const SETS: &[(&str, u32, &[u8])] = include!(concat!(env!("OUT_DIR"), "/sets.rs"));

/// What a plugin, or the initramfs itself (`base`, and `base-<arch>`), is made of: `<name>/set` says which
/// modules and programs, and what is under `<name>/files/` goes in as it is.
#[derive(Default)]
struct Set {
    name: String,
    /// Modules under kernel/: a directory and all below it (or the module of that name), the ones right in a
    /// directory, and ones by name wherever they are.
    dirs: Vec<String>,
    flat: Vec<String>,
    named: Vec<String>,
    /// The ones it loads whatever the devices.
    always: Vec<String>,
    /// Programs: the variable naming the file, and where it goes.
    bins: Vec<(String, String)>,
    /// Path, mode, bytes.
    files: Vec<(String, u32, Vec<u8>)>,
}

impl Set {
    /// Lines of `dir <path>`, `files <path>`, `module <name>`, `always <module>` and `bin <VARIABLE> <path>`;
    /// `#` starts a comment.
    fn parse(name: &str, text: &str) -> Result<Set> {
        let mut s = Set { name: name.into(), ..Default::default() };
        for l in text.lines() {
            let words: Vec<&str> = l.split('#').next().unwrap_or_default().split_whitespace().collect();
            match words[..] {
                [] => {}
                ["dir", d] => s.dirs.push(d.into()),
                ["files", d] => s.flat.push(d.into()),
                ["module", m] => s.named.push(m.into()),
                ["always", m] => s.always.push(m.into()),
                ["bin", var, to] => s.bins.push((var.into(), to.into())),
                _ => return Err(format!("{name}/set: {l}")),
            }
        }
        Ok(s)
    }

    /// Whether a module, as modules.dep names it, is one of its own.
    fn has(&self, m: &str) -> bool {
        let Some(m) = m.strip_prefix("kernel/") else { return false };
        let (dir, file) = m.rsplit_once('/').unwrap_or(("", m));
        let below = |d: &String| m.strip_prefix(d.as_str()).is_some_and(|r| r.starts_with('/') || r.starts_with(".ko"));
        self.dirs.iter().any(below)
            || self.flat.iter().any(|d| d == dir)
            || self.named.iter().any(|n| file.split('.').next() == Some(n))
    }
}

/// Every set: the ones that come with psboot-build, and `SETS=<directory>`'s in place of or beside them.
fn sets() -> Result<Vec<Set>> {
    let mut all: BTreeMap<String, (u32, Vec<u8>)> =
        SETS.iter().map(|(p, m, b)| (p.to_string(), (*m, b.to_vec()))).collect();
    let dir = env("SETS");
    let entries = |p: &Path| -> Result<Vec<PathBuf>> {
        let at = |e: io::Error| format!("{}: {e}", p.display());
        fs::read_dir(p).map_err(at)?.map(|e| e.map(|e| e.path()).map_err(at)).collect()
    };
    for set in if dir.is_empty() { vec![] } else { entries(Path::new(&dir))? } {
        let name = set.file_name().unwrap().to_string_lossy().into_owned();
        all.retain(|p, _| !p.starts_with(&format!("{name}/")));
        let mut todo = vec![set];
        while let Some(p) = todo.pop() {
            if p.is_dir() {
                todo.extend(entries(&p)?);
            } else {
                let rel = p.strip_prefix(&dir).unwrap().to_string_lossy().into_owned();
                all.insert(rel, (mode_of(&p), fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?));
            }
        }
    }
    let mut sets: Vec<Set> = vec![];
    for (p, (mode, b)) in all {
        let (name, rest) = p.split_once('/').ok_or(format!("{p}: not in a set"))?;
        if sets.last().is_none_or(|s| s.name != name) {
            sets.push(Set { name: name.into(), ..Default::default() });
        }
        let s = sets.last_mut().unwrap();
        match rest.strip_prefix("files/") {
            Some(to) => s.files.push((to.into(), mode, b)),
            None if rest == "set" => {
                *s = Set { files: std::mem::take(&mut s.files), ..Set::parse(name, &String::from_utf8_lossy(&b))? }
            }
            None => return Err(format!("{p}: neither the set nor one of its files")),
        }
    }
    Ok(sets)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["kernel", vmlinuz, out] => plain(Path::new(vmlinuz), Path::new(out)),
        ["bios", disk, shim] => bios(disk, shim, ""),
        ["bios", disk, shim, cmdline] => bios(disk, shim, cmdline),
        ["uboot-shim", setup, shim, end, out] => uboot_shim(setup, shim, end, out),
        ["sign", key, ref files @ ..] if !files.is_empty() => files.iter().try_for_each(|f| sign(key, Path::new(f))),
        [psboot, tree, out] => build(psboot, tree, out, ""),
        [psboot, tree, out, cmdline] => build(psboot, tree, out, cmdline),
        _ => {
            eprintln!("{}", usage());
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("psboot-build: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> String {
    let mut u = String::from(
        "usage: psboot-build <psboot> <tree> <out> [<kernel arguments>]
         <out>/<NAME>.initrd, .efi (the UKI), psboot-<arch>.linux and a psboot-<arch>-<set>.psb for each set
         not in WITH, from <tree>'s (usr/)lib/modules/<kver>; a set's files/init replaces psboot's /init
       psboot-build sign <key.pem> <plugin.psb>...    signs plugins with a key in db or the MOK list
       psboot-build kernel <vmlinuz> <out>            arm64's plain Image, for U-Boot's booti and QEMU's -kernel
       psboot-build bios <disk> <uboot-shim> [<kernel arguments>]
                                                      makes a BIOS PC's disk start U-Boot, which boots its ESP
       psboot-build uboot-shim <setup.bin> <shim.bin> <end> <out>
                                                      uefi/build.sh's bzImage of the shim, whose _end is <end>
ARCH=x86_64|aarch64     default: this machine's
KVER=<kver>             the kernel, when the tree has several
NAME=<name>             the initrd's and UKI's, default psboot-<arch>
WITH=<set>,...          sets in the initramfs, not plugins
BUSYBOX=<busybox>       static; default: the one on PATH
FIRMWARE=1              the sets' firmware from the tree's (usr/)lib/firmware
INITRD_ONLY=1           no kernel or UKI; a tree without (usr/)lib/modules gives an initramfs without modules
PLUGINS=<set>,...       the only plugins to make, default every set not in WITH
SETS=<dir>              more sets, or ones in place of the built-in ones
STUB=<psboot-stub.efi>  the UKI's stub in place of systemd-stub
PSBOOTCTL=<psbootctl>   in the UKI (made on STUB without ukify, a shell then runs it)
BUILD=<build>           the UKI's version, <crate version>+<build>, by which psbootctl update orders them
SIGN_KEY=<key.pem>      with SIGN_CERT=<cert.pem>: the UKI signed (by ukify) and the plugins
UKIFY_ARGS=<args>       more ukify arguments (the UKI is then made by ukify)
A set's programs (each given, or the set makes no plugin):",
    );
    for s in sets().unwrap_or_default().iter().filter(|s| !s.bins.is_empty()) {
        let vars: Vec<&str> = s.bins.iter().map(|b| b.0.as_str()).collect();
        u.push_str(&format!("\n  {}: {}", s.name, vars.join(", ")));
    }
    u
}

fn copy(from: &Path, to: &Path) -> Result {
    fs::copy(from, to).map(|_| ()).map_err(|e| format!("{}: {e}", to.display()))
}

fn run(c: &mut Command) -> Result {
    let s = c.status().map_err(|e| format!("{c:?}: {e}"))?;
    if s.success() { Ok(()) } else { Err(format!("{c:?}: {s}")) }
}

/// A directory of [`scratch`], removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

/// A new directory under the temporary one, this user's alone: no one else can have made it or guessed its name.
fn scratch() -> Result<Scratch> {
    let mut r = [0u8; 8];
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut r)).map_err(|e| format!("/dev/urandom: {e}"))?;
    let dir = std::env::temp_dir().join(format!("psboot-build-{:016x}", u64::from_ne_bytes(r)));
    fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(Scratch(dir))
}

/// Whether `rel` joined to a directory is in it.
fn stays(rel: &str) -> bool {
    !rel.is_empty() && Path::new(rel).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// arm64's Image at `to`: unpacked from Image.gz or an EFI zboot image; other kernels as they are.
fn plain(vmlinuz: &Path, to: &Path) -> Result {
    let dir = scratch()?;
    psboot_core::image::plain(vmlinuz, &dir)
        .map_err(|e| format!("{}: {e}", vmlinuz.display()))
        .and_then(|k| copy(&k, to))
}

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

fn build(psboot: &str, tree: &str, out: &str, cmdline: &str) -> Result {
    let arch = Some(env("ARCH")).filter(|a| !a.is_empty()).unwrap_or_else(|| std::env::consts::ARCH.into());
    let efi = match arch.as_str() {
        "x86_64" => "x64",
        "aarch64" => "aa64",
        a => return Err(format!("no {a}")),
    };
    // The initramfs' own sets, and the plugins'.
    let (base_sets, features): (Vec<Set>, Vec<Set>) = sets()?.into_iter().partition(|s| s.name.starts_with("base"));
    let base_sets: Vec<&Set> =
        base_sets.iter().filter(|s| s.name == "base" || s.name == format!("base-{arch}")).collect();
    let tree = Path::new(tree);
    let initrd_only = env("INITRD_ONLY") == "1";
    let mods_root = ["usr/lib/modules", "lib/modules"].iter().map(|d| tree.join(d)).find(|d| d.is_dir());
    // An initramfs alone may have no modules: the kernel it goes with has what it needs built in.
    let kernel = match mods_root {
        None if initrd_only => None,
        None => return Err("no (usr/)lib/modules in the tree".into()),
        Some(r) => {
            let kver = match env("KVER") {
                k if !k.is_empty() => k,
                _ => only_kernel(&r)?,
            };
            let kdir = r.join(&kver);
            if !kdir.is_dir() {
                return Err(format!("{}: no such kernel", kdir.display()));
            }
            if !kdir.join("modules.dep").exists() {
                run(Command::new("depmod").arg("-b").arg(r.parent().unwrap().parent().unwrap()).arg(&kver))?;
            }
            Some((kdir, kver))
        }
    };
    let keys = signing(&env("SIGN_KEY"), &env("SIGN_CERT"))?;
    let out = Path::new(out);
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let names = |k: &str| -> Vec<String> { env(k).split(',').filter(|s| !s.is_empty()).map(String::from).collect() };
    let (with, wanted) = (names("WITH"), names("PLUGINS"));
    if let Some(w) = with.iter().chain(&wanted).find(|w| !features.iter().any(|f| f.name == **w)) {
        return Err(format!("no feature {w}"));
    }
    let mut left_out = left_out(&features, &with)?;
    if !wanted.is_empty() {
        left_out.extend(features.iter().map(|f| &f.name).filter(|f| !with.contains(f) && !wanted.contains(f)).cloned());
    }

    let dep = match &kernel {
        Some((kdir, _)) => fs::read_to_string(kdir.join("modules.dep")).map_err(|e| e.to_string())?,
        None => String::new(),
    };
    let mut mods = modules(&dep, &base_sets, &features);
    mods.retain(|(s, _)| s.is_none_or(|s| !left_out.contains(&s.name)));
    let w = scratch()?;
    let (files, sizes) = stage(&w, tree, kernel.as_ref().map(|(d, v)| (d.as_path(), v.as_str())), &base_sets, &mods)?;
    let (entries, plugins) = lists(&w, &files, &with, psboot)?;

    let name = Some(env("NAME")).filter(|n| !n.is_empty()).unwrap_or(format!("psboot-{arch}"));
    let initrd = out.join(format!("{name}.initrd"));
    pack(&entries, &initrd)?;
    // Signed with the UKI's key, Secure Boot lets them bring programs.
    for (f, list) in &plugins {
        let to = out.join(format!("psboot-{arch}-{f}.psb"));
        pack(list, &to)?;
        keys.as_ref().map_or(Ok(()), |(key, _)| sign(key, &to))?;
    }
    for (what, n) in sizes {
        println!("{what}: {n} modules{}", if with.iter().any(|w| w == what) { ", in the initramfs" } else { "" });
    }
    drop(w);

    let Some((kdir, kver)) = kernel.filter(|_| !initrd_only) else { return Ok(()) };
    let pe = self::kernel(&arch, tree, &kdir, &kver, out)?;
    uki(efi, &kver, &pe, &initrd, cmdline, keys.as_ref(), &out.join(format!("{name}.efi")))
}

/// The sets none of whose programs are given, which make no plugin. One with only some of them, or in WITH
/// without them, is an error.
fn left_out(features: &[Set], with: &[String]) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for s in features {
        let unset: Vec<&str> = s.bins.iter().map(|(v, _)| v.as_str()).filter(|v| env(v).is_empty()).collect();
        if unset.is_empty() {
            continue;
        }
        let names = unset.join(", ");
        if unset.len() < s.bins.len() {
            return Err(format!("{}: no {names}, though its other programs are given", s.name));
        }
        if with.contains(&s.name) {
            return Err(format!("{}: in WITH, but no {names}", s.name));
        }
        eprintln!("{}: no {names}, no plugin", s.name);
        out.insert(s.name.clone());
    }
    Ok(out)
}

/// The one kernel under `mods_root`; with several, KVER= has to name one.
fn only_kernel(mods_root: &Path) -> Result<String> {
    let at = |e: io::Error| format!("{}: {e}", mods_root.display());
    let mut kvers = vec![];
    for e in fs::read_dir(mods_root).map_err(at)? {
        let e = e.map_err(at)?;
        if e.path().is_dir() {
            kvers.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    kvers.sort();
    match &kvers[..] {
        [k] => Ok(k.clone()),
        [] => Err(format!("{}: no kernel", mods_root.display())),
        _ => Err(format!("{}: kernels {}; KVER= names one", mods_root.display(), kvers.join(", "))),
    }
}

/// The base's modules (None) and each feature's, with the ones modules.dep (`dep`) says they need.
fn modules<'a>(dep: &'a str, base: &[&Set], features: &'a [Set]) -> Vec<(Option<&'a Set>, BTreeSet<&'a str>)> {
    let deps: BTreeMap<&str, Vec<&str>> =
        dep.lines().filter_map(|l| l.split_once(':')).map(|(m, d)| (m, d.split_whitespace().collect())).collect();
    let closure = |want: &dyn Fn(&str) -> bool| -> BTreeSet<&str> {
        let mut set = BTreeSet::new();
        let mut todo: Vec<&str> = deps.keys().copied().filter(|m| want(m)).collect();
        while let Some(m) = todo.pop() {
            if set.insert(m) {
                todo.extend(deps.get(m).into_iter().flatten().copied());
            }
        }
        set
    };
    // A plugin's own are not the base's, though in one of its directories.
    let base = closure(&|m| base.iter().any(|s| s.has(m)) && !features.iter().any(|s| s.has(m)));
    let mut all = vec![];
    for s in features {
        let mut c = closure(&|m| s.has(m));
        c.retain(|m| !base.contains(m));
        all.push((Some(s), c));
    }
    all.insert(0, (None, base));
    all
}

/// Each file of the image: whether it is the base's (None) or a feature's, and its mode.
type Staged<'a> = BTreeMap<PathBuf, (Option<&'a str>, u32)>;

/// The image's files under `w`: each set's modules unpacked (with FIRMWARE=1 a feature's firmware from the tree),
/// its programs and files (the base's are `base`'s), and the modules' indexes. With them, how many modules each set has.
fn stage<'a>(
    w: &Path,
    tree: &Path,
    kernel: Option<(&Path, &str)>,
    base: &[&'a Set],
    mods: &[(Option<&'a Set>, BTreeSet<&str>)],
) -> Result<(Staged<'a>, Vec<(&'a str, usize)>)> {
    let mut files: Staged = BTreeMap::new();
    let mut add = |rel: &str, what, mode, b: &[u8]| -> Result {
        if !stays(rel) {
            return Err(format!("{rel}: not a path in the image"));
        }
        let p = w.join(rel);
        fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&p, b).map_err(|e| format!("{}: {e}", p.display()))?;
        files.insert(p, (what, mode));
        Ok(())
    };
    let firmware = env("FIRMWARE") == "1";
    let fw_dir = ["usr/lib/firmware", "lib/firmware"].iter().map(|d| tree.join(d)).find(|d| d.is_dir());
    let mut sizes = vec![];
    for (set, mods) in mods {
        let what = set.map(|s| s.name.as_str());
        let mut wanted_fw = BTreeSet::new();
        for (rel, (kdir, kver)) in mods.iter().flat_map(|m| kernel.map(|k| (m, k))) {
            let ko = unpack(&kdir.join(rel))?;
            let name = rel.trim_end_matches(".zst").trim_end_matches(".xz").trim_end_matches(".gz");
            add(&format!("lib/modules/{kver}/{name}"), what, mode_of(&kdir.join(rel)), &ko)?;
            wanted_fw.extend(firmware_names(&ko));
        }
        if let (Some(_), true, Some(fw)) = (set, firmware, &fw_dir) {
            for f in &wanted_fw {
                for ext in ["", ".zst", ".xz"] {
                    let src = fw.join(format!("{f}{ext}"));
                    if let Ok(b) = fs::read(&src) {
                        add(&format!("lib/firmware/{f}{ext}"), what, mode_of(&src), &b)?;
                        break;
                    }
                }
            }
        }
        if let Some(s) = set {
            add(&format!("etc/psboot/features/{}", s.name), what, 0o644, (s.always.join("\n") + "\n").as_bytes())?;
        }
        for s in set.map_or(base.to_vec(), |s| vec![s]) {
            for (var, to) in &s.bins {
                let f = env(var);
                add(to, what, 0o755, &fs::read(&f).map_err(|e| format!("{var}={f}: {e}"))?)?;
            }
            for (to, mode, b) in &s.files {
                add(to, what, *mode, b)?;
            }
        }
        sizes.push((what.unwrap_or("base"), mods.len()));
    }
    let Some((kdir, kver)) = kernel else { return Ok((files, sizes)) };
    for f in ["modules.builtin", "modules.builtin.modinfo", "modules.order"] {
        if let Ok(b) = fs::read(kdir.join(f)) {
            add(&format!("lib/modules/{kver}/{f}"), None, mode_of(&kdir.join(f)), &b)?;
        }
    }
    run(Command::new("depmod").arg("-b").arg(w).arg(kver))?;
    for e in fs::read_dir(w.join("lib/modules").join(kver)).map_err(|e| e.to_string())?.flatten() {
        if e.file_name().to_string_lossy().starts_with("modules.") {
            files.insert(e.path(), (None, 0o644));
        }
    }
    Ok((files, sizes))
}

/// The initramfs' list (busybox, psboot, init, the base's files and those of the features in `with`: every
/// module's index is the base's), and each other feature's, its plugin. A set's own `init` in the initramfs
/// replaces psboot's.
fn lists<'a>(w: &Path, files: &Staged<'a>, with: &[String], psboot: &str) -> Result<(Files, BTreeMap<&'a str, Files>)> {
    let busybox = Some(env("BUSYBOX")).filter(|b| !b.is_empty()).or_else(|| {
        std::env::split_paths(&env("PATH"))
            .map(|d| d.join("busybox"))
            .find(|p| p.exists())
            .map(|p| p.display().to_string())
    });
    let busybox = busybox.ok_or("no busybox")?;
    let read = |p: &str| fs::read(p).map_err(|e| format!("{p}: {e}"));
    let (bb, ps) = (read(&busybox)?, read(psboot)?);
    let top = ["bin", "dev", "proc", "sys", "mnt", "tmp", "lib", "lib/modules"].map(String::from);
    let mut entries: Files = top.iter().map(|d| (d.clone(), cpio::DIR | 0o755, vec![])).collect();
    entries.push(("sbin".into(), cpio::LINK | 0o777, b"bin".to_vec()));
    entries.push(("bin/busybox".into(), cpio::FILE | 0o755, bb));
    entries.push(("bin/psboot".into(), cpio::FILE | 0o755, ps));
    let own_init = files.iter().any(|(p, (what, _))| {
        p.strip_prefix(w).is_ok_and(|r| r == Path::new("init")) && what.is_none_or(|f| with.iter().any(|x| x == f))
    });
    if !own_init {
        entries.push(("init".into(), cpio::FILE | 0o755, INIT.as_bytes().to_vec()));
    }
    let mut plugins: BTreeMap<&str, Files> = BTreeMap::new();
    // Each list's directories, so that one goes in once.
    let mut dirs_of: BTreeMap<Option<&str>, BTreeSet<String>> = BTreeMap::new();
    dirs_of.insert(None, top.into());
    for (p, (what, mode)) in files {
        let rel = p.strip_prefix(w).unwrap().to_string_lossy().into_owned();
        let b = fs::read(p).map_err(|e| e.to_string())?;
        let mut dirs = vec![];
        let mut d = Path::new(&rel).parent();
        while let Some(x) = d.filter(|x| !x.as_os_str().is_empty()) {
            dirs.push((x.to_string_lossy().into_owned(), cpio::DIR | 0o755, vec![]));
            d = x.parent();
        }
        let plugin = what.filter(|f| !with.iter().any(|x| x == f));
        let list = match plugin {
            Some(f) => plugins.entry(f).or_default(),
            None => &mut entries,
        };
        let seen = dirs_of.entry(plugin).or_default();
        list.extend(dirs.into_iter().rev().filter(|x| seen.insert(x.0.clone())));
        list.push((rel, cpio::FILE | mode, b));
    }
    Ok((entries, plugins))
}

/// A file's permissions; 0644 when it cannot be read.
fn mode_of(p: &Path) -> u32 {
    fs::metadata(p).map_or(0o644, |m| m.permissions().mode() & 0o777)
}

/// `list` as a cpio archive, zstd, at `to`.
fn pack(list: &Files, to: &Path) -> Result {
    let c = cpio::write(list.iter().map(|(n, m, b)| Entry::new(n, *m, b))).map_err(|e| e.to_string())?;
    let mut z = Command::new("zstd")
        .args(["-q", "-19", "-T0", "-c"])
        .stdin(Stdio::piped())
        .stdout(fs::File::create(to).map_err(|e| e.to_string())?)
        .spawn()
        .map_err(|e| format!("zstd: {e}"))?;
    z.stdin.take().unwrap().write_all(&c).map_err(|e| e.to_string())?;
    run_wait(z)?;
    println!("{}: {} KiB", to.display(), fs::metadata(to).map_or(0, |m| m.len() / 1024));
    Ok(())
}

/// The tree's kernel as `psboot-<arch>.linux` in `out`; returns the one a UKI is made of.
fn kernel(arch: &str, tree: &Path, kdir: &Path, kver: &str, out: &Path) -> Result<PathBuf> {
    let vmlinuz = [kdir.join("vmlinuz"), tree.join(format!("boot/vmlinuz-{kver}"))]
        .into_iter()
        .find(|p| p.exists())
        .ok_or("no vmlinuz")?;
    let linux = out.join(format!("psboot-{arch}.linux"));
    if arch == "aarch64" { plain(&vmlinuz, &linux) } else { copy(&vmlinuz, &linux) }?;
    fs::set_permissions(&linux, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    // systemd-stub takes an EFI zboot image as it is.
    let mut head = [0u8; 8];
    fs::File::open(&vmlinuz).and_then(|mut f| f.read_exact(&mut head)).map_err(|e| e.to_string())?;
    Ok(if &head[4..8] == b"zimg" { vmlinuz } else { linux })
}

/// What a signed UKI's command line ends with. Under Secure Boot the stub ignores load options when the UKI has a
/// command line, so a signed one has its own, locked down: psboot's kernel has no distribution's patch that does
/// it under Secure Boot.
const SIGNED: &str = "lockdown=integrity";

/// The UKI's version of a build: in CI `nightly.<commit's UTC time, YYYYMMDDhhmmss>-g<commit>`.
fn version(build: &str) -> Option<String> {
    Some(build).filter(|b| !b.is_empty()).map(|b| format!("{}+{b}", env!("CARGO_PKG_VERSION")))
}

/// SIGN_KEY= and SIGN_CERT=, which sign the UKI and the plugins: both or neither.
fn signing(key: &str, cert: &str) -> Result<Option<(String, String)>> {
    match (key, cert) {
        ("", "") => Ok(None),
        ("", _) | (_, "") => Err("SIGN_KEY= and SIGN_CERT= go together".into()),
        (k, c) => Ok(Some((k.into(), c.into()))),
    }
}

/// PSBOOTCTL= gzipped, for the UKI's [`psboot_core::uki::CTL`] section.
fn psbootctl() -> Result<Option<Vec<u8>>> {
    let c = env("PSBOOTCTL");
    if c.is_empty() {
        return Ok(None);
    }
    let b = fs::read(&c).map_err(|e| format!("{c}: {e}"))?;
    let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::best());
    gz.write_all(&b).map_err(|e| e.to_string())?;
    gz.finish().map(Some).map_err(|e| e.to_string())
}

/// The UKI at `to`, of the kernel `pe` and `initrd`: on STUB without ukify, unless it is signed (`keys`) or
/// UKIFY_ARGS are given.
fn uki(
    efi: &str,
    kver: &str,
    pe: &Path,
    initrd: &Path,
    cmdline: &str,
    keys: Option<&(String, String)>,
    to: &Path,
) -> Result {
    let cmdline = match keys {
        None => cmdline.to_string(),
        Some(_) => format!("{cmdline} {SIGNED}").trim().to_string(),
    };
    let cmdline = cmdline.as_str();
    let osrel = format!("ID=psboot\nNAME=psboot\nPRETTY_NAME=\"psboot ({kver})\"\n");
    let (stub, ukify_args) = (env("STUB"), env("UKIFY_ARGS"));
    let version = version(&env("BUILD"));
    let ctl = psbootctl()?;
    if !stub.is_empty() && keys.is_none() && ukify_args.is_empty() {
        let read = |p: &Path| fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
        let (linux, initrd) = (read(pe)?, read(initrd)?);
        let mut parts = vec![(".osrel", osrel.as_bytes())];
        if let Some(v) = &version {
            parts.push((psboot_core::uki::VERSION, v.as_bytes()));
        }
        if !cmdline.is_empty() {
            parts.push((".cmdline", cmdline.as_bytes()));
        }
        parts.extend([(".initrd", &initrd[..]), (".linux", &linux[..])]);
        if let Some(c) = &ctl {
            parts.push((psboot_core::uki::CTL, c));
        }
        let b = psboot_core::uki::build(&read(Path::new(&stub))?, &parts).map_err(|e| format!("{stub}: {e}"))?;
        return fs::write(to, b).map_err(|e| format!("{}: {e}", to.display()));
    }
    let mut u = Command::new("ukify");
    u.args(["build", "--efi-arch", efi, "--linux"]).arg(pe).arg("--initrd").arg(initrd);
    if !stub.is_empty() {
        u.args(["--stub", &stub]);
    }
    if !cmdline.is_empty() {
        u.args(["--cmdline", cmdline]);
    }
    if let Some(v) = &version {
        u.arg(format!("--section={}:{v}", psboot_core::uki::VERSION));
    }
    let dir = scratch()?;
    if let Some(c) = &ctl {
        let gz = dir.join("psbctl.gz");
        fs::write(&gz, c).map_err(|e| format!("{}: {e}", gz.display()))?;
        u.arg(format!("--section={}:@{}", psboot_core::uki::CTL, gz.display()));
    }
    if let Some((key, cert)) = keys {
        u.args(["--secureboot-private-key", key, "--secureboot-certificate", cert]);
    }
    // A kernel signed on its own would start without the UKI's command line, not locked down.
    u.arg("--os-release").arg(osrel).arg("--no-sign-kernel");
    u.args(ukify_args.split_whitespace()).arg("--output").arg(to);
    run(u.stdout(Stdio::null()))
}

/// Signs a plugin (psboot_sig) with an RSA key, in place of a signature it has.
fn sign(key: &str, f: &Path) -> Result {
    let b = fs::read(f).map_err(|e| format!("{}: {e}", f.display()))?;
    let data = psboot_sig::split(&b).0;
    let mut c = Command::new("openssl")
        .args(["dgst", "-sha256", "-sign", key])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("openssl: {e}"))?;
    c.stdin.take().unwrap().write_all(&psboot_sig::message(data)).map_err(|e| e.to_string())?;
    let o = c.wait_with_output().map_err(|e| e.to_string())?;
    if !o.status.success() || o.stdout.is_empty() {
        return Err(format!("openssl dgst -sign {key}: {}", o.status));
    }
    fs::write(f, psboot_sig::append(data, &o.stdout)).map_err(|e| format!("{}: {e}", f.display()))?;
    println!("{}: signed", f.display());
    Ok(())
}

fn run_wait(mut c: std::process::Child) -> Result {
    let s = c.wait().map_err(|e| e.to_string())?;
    if s.success() { Ok(()) } else { Err(format!("zstd: {s}")) }
}

/// A module uncompressed, for busybox's modprobe.
fn unpack(p: &Path) -> Result<Vec<u8>> {
    let at = |e: io::Error| format!("{}: {e}", p.display());
    let read = || fs::read(p).map_err(at);
    match p.extension().and_then(|e| e.to_str()).unwrap_or_default() {
        "ko" => read(),
        "zst" => psboot_core::unzstd(&read()?, u64::MAX).map_err(at),
        "gz" => {
            let mut ko = vec![];
            flate2::read::MultiGzDecoder::new(&read()?[..]).read_to_end(&mut ko).map_err(at)?;
            Ok(ko)
        }
        // No crate of psboot's reads it.
        "xz" => {
            let o = Command::new("xz").args(["-d", "-c"]).arg(p).output().map_err(|e| format!("xz: {e}"))?;
            if !o.status.success() {
                return Err(format!("xz -d {}: {}", p.display(), o.status));
            }
            Ok(o.stdout)
        }
        _ => Err(format!("{}: unknown compression", p.display())),
    }
}

/// `firmware=` of a module's .modinfo.
fn firmware_names(ko: &[u8]) -> Vec<String> {
    ko.split(|&c| c == 0)
        .filter_map(|s| s.strip_prefix(b"firmware="))
        .filter_map(|s| std::str::from_utf8(s).ok())
        .map(String::from)
        .collect()
}

const INIT: &str = r#"#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin:/sbin:/usr/bin:/usr/sbin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
mount -t securityfs securityfs /sys/kernel/security 2>/dev/null
[ -e /etc/mtab ] || { mkdir -p /etc && ln -s /proc/mounts /etc/mtab; }
exec </dev/console >/dev/console 2>&1
# A shell on the console's own terminal, which /dev/console cannot be; by hand for a busybox without cttyhack.
shell() {
    if [ -e /bin/cttyhack ]; then
        setsid cttyhack sh
    else
        tty=/dev/$(sed 's/.* //' /sys/class/tty/console/active 2>/dev/null)
        [ "$tty" != /dev/tty0 ] || tty=/dev/tty1
        [ -c "$tty" ] || tty=/dev/console
        setsid -c sh <>"$tty" >&0 2>&1
    fi
}
# Leaving the shell goes back to the menu. Locked down (Secure Boot) there is no shell; a kernel without
# securityfs is locked down by its command line.
locked() {
    if [ -e /sys/kernel/security/lockdown ]; then
        ! grep -q '\[none\]' /sys/kernel/security/lockdown
    else
        grep -qE '(^| )lockdown=(integrity|confidentiality)( |$)' /proc/cmdline
    fi
}
while :; do
    psboot
    if locked; then
        echo "psboot: Secure Boot: no shell; the menu again in 5 s"
        sleep 5
    else
        echo "psboot: dropping to a shell; exit goes back to the menu"
        shell
    fi
    # What psboot started, which its plugins stop.
    for h in /usr/lib/psboot/exit/*; do [ -f "$h" ] && sh "$h"; done
done
"#;

/// A BIOS PC's disk: the shim in its BIOS boot partition (or after the MBR),
/// started by the MBR; U-Boot boots the ESP's psboot.efi with cmdline.
fn bios(disk: &str, shim: &str, cmdline: &str) -> Result {
    let s = fs::read(shim).map_err(|e| format!("{shim}: {e}"))?;
    let d = fs::OpenOptions::new().read(true).write(true).open(disk).map_err(|e| format!("{disk}: {e}"))?;
    let lba = psboot_efi::bios::install(&d, &s, cmdline).map_err(|e| format!("{disk}: {e}"))?;
    println!("{disk}: the shim at LBA {lba}, the MBR starts it");
    Ok(())
}

fn uboot_shim(setup: &str, shim: &str, end: &str, out: &str) -> Result {
    let read = |p: &str| fs::read(p).map_err(|e| format!("{p}: {e}"));
    let end = end.parse().map_err(|e| format!("{end}: {e}"))?;
    let image = bzimage::image(&read(setup)?, &read(shim)?, end)?;
    fs::write(out, image).map_err(|e| format!("{out}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads() {
        let all = sets().unwrap();
        let pad = all.iter().find(|s| s.name == "pad").unwrap();
        assert_eq!(pad.files.len(), 3);
        for (to, _, b) in &pad.files {
            assert!(
                to.starts_with("usr/share/psboot/pads/") && psboot_ui::pad::add(std::str::from_utf8(b).unwrap()),
                "{to}"
            );
        }
    }

    #[test]
    fn keymaps() {
        let all = sets().unwrap();
        let keymap = all.iter().find(|s| s.name == "keymap").unwrap();
        assert_eq!(keymap.files.len(), 6);
        for (to, _, b) in &keymap.files {
            let name = to.strip_prefix("usr/share/psboot/keymaps/").unwrap();
            assert!(psboot_ui::keymap::add(name, std::str::from_utf8(b).unwrap()), "{to}");
        }
    }

    /// What zstd, gzip and xz make of a module is the module again, as their -d has it.
    #[test]
    fn unpacks() {
        let dir = scratch().unwrap();
        // What packs well, then what does not.
        let mut ko = b"\x7fELF\0license=GPL\0firmware=rtl_bt/a.bin\0".repeat(4000);
        let mut x = 1u32;
        ko.extend((0..200_000).map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        }));
        let plain = dir.join("m.ko");
        fs::write(&plain, &ko).unwrap();
        assert!(unpack(&plain).unwrap() == ko);
        for (tool, ext) in [("zstd", "zst"), ("gzip", "gz"), ("xz", "xz")] {
            let Ok(o) = Command::new(tool).arg("-c").arg(&plain).output() else { continue };
            let p = dir.join(format!("m.ko.{ext}"));
            // A file may be one frame after another.
            fs::write(&p, [&o.stdout[..], &o.stdout].concat()).unwrap();
            assert!(unpack(&p).unwrap() == [&ko[..], &ko].concat(), "{ext}");
            fs::write(&p, &o.stdout[..o.stdout.len() / 2]).unwrap();
            assert!(unpack(&p).is_err(), "{ext}");
        }
        assert!(unpack(&dir.join("m.ko.bz2")).is_err());
    }

    #[test]
    fn init_is_a_script() {
        let mut sh = Command::new("sh").arg("-n").stdin(Stdio::piped()).spawn().unwrap();
        sh.stdin.take().unwrap().write_all(INIT.as_bytes()).unwrap();
        assert!(sh.wait().unwrap().success());
        assert!(INIT.contains("cttyhack sh") && INIT.contains("setsid -c sh"));
    }

    #[test]
    fn modinfo() {
        assert_eq!(firmware_names(b"\0license=GPL\0firmware=rtl_bt/a.bin\0firmware=b\0x"), ["rtl_bt/a.bin", "b"]);
    }

    #[test]
    fn set() {
        let all = sets().unwrap();
        let base = all.iter().find(|s| s.name == "base").unwrap();
        for m in [
            "kernel/drivers/scsi/sd_mod.ko.xz",
            "kernel/drivers/gpu/drm/tiny/simpledrm.ko.zst",
            "kernel/drivers/hid/hid-sony.ko",
            "kernel/crypto/xts.ko",
            "kernel/fs/nls/nls_utf8.ko",
        ] {
            assert!(base.has(m), "{m}");
        }
        for m in [
            "kernel/drivers/scsi/qla2xxx/qla2xxx.ko.xz",
            "kernel/drivers/gpu/drm/amd/amdgpu/amdgpu.ko.zst",
            "kernel/drivers/hidden/x.ko",
            "kernel/fs/nls_other/x.ko",
            "updates/drivers/ata/x.ko",
        ] {
            assert!(!base.has(m), "{m}");
        }
        let pad = all.iter().find(|s| s.name == "pad").unwrap();
        assert!(pad.has("kernel/drivers/hid/hid-sony.ko") && !pad.has("kernel/drivers/hid/hid-sony-x.ko"));
        let s = Set::parse("x", "dir a/b # c\nalways m\nbin V usr/sbin/v\n").unwrap();
        assert_eq!(
            (s.dirs, s.always, s.bins),
            (vec!["a/b".to_string()], vec!["m".to_string()], vec![("V".into(), "usr/sbin/v".into())])
        );
        assert!(Set::parse("x", "dir\n").is_err() && Set::parse("x", "file a b\n").is_err());
    }

    #[test]
    fn one_kernel_or_kver() {
        let dir = scratch().unwrap();
        assert!(only_kernel(&dir).is_err());
        fs::create_dir(dir.join("6.1.0")).unwrap();
        fs::write(dir.join("README"), "").unwrap();
        assert_eq!(only_kernel(&dir).unwrap(), "6.1.0");
        fs::create_dir(dir.join("6.2.0")).unwrap();
        assert!(only_kernel(&dir).unwrap_err().contains("6.1.0, 6.2.0"));
    }

    #[test]
    fn scratch_is_private() {
        let (a, b) = (scratch().unwrap(), scratch().unwrap());
        assert_ne!(a.0, b.0);
        assert_eq!(fs::metadata(&*a).unwrap().permissions().mode() & 0o7777, 0o700);
        let at = a.0.clone();
        drop(a);
        assert!(!at.exists());
    }

    #[test]
    fn build_version() {
        assert_eq!(version(""), None);
        let v = version("nightly.20261209000000-gabc1234").unwrap();
        assert_eq!(v, format!("{}+nightly.20261209000000-gabc1234", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn sign_key_and_cert() {
        assert_eq!(signing("", ""), Ok(None));
        assert_eq!(signing("db.key", "db.crt"), Ok(Some(("db.key".into(), "db.crt".into()))));
        assert!(signing("db.key", "").is_err() && signing("", "db.crt").is_err());
    }

    #[test]
    fn only_paths_in_the_image() {
        assert!(stays("lib/firmware/rtl_bt/a.bin") && stays("init") && stays("./usr/bin/x"));
        assert!(!stays("/etc/passwd") && !stays("lib/firmware/../../../x") && !stays("..") && !stays(""));
    }
}
