//! A psboot plugin: a bootc (OCI) image pulled into memory as one squashfs and booted with its own kernel under
//! psboot's live /init, in a tmpfs overlay; nothing is written to a disk.
#![cfg_attr(not(test), no_std)]
extern crate alloc;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
use psboot_plugin::{self as host, Item, Picked, Place};
use psboot_selinux as selinux;

mod blob;
mod files;
mod layer;
mod login;
mod lz4;
mod registry;
mod squashfs;

/// psboot's live /init, from this plugin's .psb.
const LIVE: &str = "/usr/lib/psboot/live";
/// The modules the live /init needs, when the image's kernel has them as modules.
const MODULES: [&str; 3] = ["/loop.ko", "/squashfs.ko", "/overlay.ko"];
/// cpio's limit for one file.
const CPIO_MAX: u64 = u32::MAX as u64;
/// Memory for each byte of layers: the image is about their size, built in memory and copied again by kexec.
const MEMORY_PER_LAYER: (u64, u64) = (12, 5);
/// Memory beside the image and the layer being read: psboot, the kernel, buffers.
const MEMORY_SPARE: u64 = 256 << 20;
/// The most kept aside: a kernel and the few modules and policy files with it are tens of MiB.
const KEPT_MAX: u64 = 512 << 20;

/// The image's platform, and the kernel's name for the architecture (bootc's match-architectures).
#[cfg(target_arch = "x86_64")]
const ARCH: (registry::Platform, &str) = (registry::Platform { arch: "amd64", variant: None }, "x86_64");
#[cfg(target_arch = "aarch64")]
const ARCH: (registry::Platform, &str) = (registry::Platform { arch: "arm64", variant: Some("v8") }, "aarch64");
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("bootc: no OCI platform for this architecture");

struct Bootc;

psboot_plugin::plugin!(Bootc);

/// The image asked for last, for the next prompt to start from: in a file, as the rest of what the plugin holds.
fn last() -> String {
    files::text(&files::tmp("last")).unwrap_or_default()
}

fn remember(r: &str) {
    let _ = files::write(&files::tmp("last"), r.as_bytes());
}

impl host::Plugin for Bootc {
    fn items(&self, place: Place) -> Vec<Item> {
        if place != Place::Network {
            return vec![];
        }
        let sub = "A bootc image from its registry, run in memory".into();
        vec![Item { id: "bootc".into(), title: "Container image…".into(), sub, icon: "net".into(), off: false }]
    }

    fn picked(&self, _place: Place, _id: &str) -> Picked {
        loop {
            let note = "registry/name:tag or registry/name@sha256:digest; http:// for a registry without TLS";
            let Some(r) = host::ask("Container image", note, &last()) else { return Picked::Nothing };
            remember(&r);
            if run(&r) {
                return Picked::Nothing;
            }
        }
    }

    /// An image's name typed in the Network menu's Other: docker:// in front, or none.
    fn address(&self, text: &str) -> Option<Picked> {
        let r = image(text)?;
        remember(r);
        run(r);
        Some(Picked::Nothing)
    }
}

/// `text` when it names an image: no URL but docker://, no spaces.
fn image(text: &str) -> Option<&str> {
    let r = text.strip_prefix("docker://").unwrap_or(text);
    (!r.contains("://") && !r.contains(char::is_whitespace) && registry::parse(r).is_ok()).then_some(r)
}

/// Asks how to log in, pulls `r`, asks SELinux's mode and boots it: false when it did not boot (said why) or Esc was
/// pressed there.
fn run(r: &str) -> bool {
    let Some(login) = login::ask() else { return false };
    let e = boot(r, &login);
    clean();
    if let Some(e) = &e {
        host::tell(&format!("Cannot boot {r}"), e);
    }
    e.is_none()
}

fn clean() {
    for f in ["layer", "initrd", "vmlinuz", "manifest", "config", "token"] {
        files::remove(&files::tmp(f));
    }
}

fn mib(n: u64) -> String {
    format!("{} MiB", n.div_ceil(1 << 20))
}

/// What goes aside from the image: kernels, modules.dep, the modules the live /init loads, bootc's kargs.d, the
/// SELinux policy's config and file contexts.
#[derive(Default)]
struct Kept {
    files: BTreeMap<String, Vec<u8>>,
    size: u64,
}

impl layer::Keep for Kept {
    fn wants(&mut self, p: &str) -> bool {
        if let Some(rest) = p.strip_prefix("usr/lib/modules/") {
            let Some((_, f)) = rest.split_once('/') else { return false };
            return f == "vmlinuz" || f == "modules.dep" || f.starts_with("kernel/lib/") || {
                let f = format!("/{f}");
                MODULES.iter().any(|m| f.contains(m))
            };
        }
        p.starts_with("usr/lib/bootc/kargs.d/") && p.ends_with(".toml") || selinux::wanted(p)
    }

    fn fits(&mut self, size: u64) -> Result<(), String> {
        self.size = self.size.saturating_add(size);
        if self.size > KEPT_MAX {
            return Err(format!("more than {} of kernels, modules and policy files", mib(KEPT_MAX)));
        }
        Ok(())
    }

    fn got(&mut self, p: &str, data: Vec<u8>) {
        self.files.insert(p.into(), data);
    }

    /// The layers' sizes said how much the image takes; what they unpack to is known only now.
    fn room(&mut self) -> Result<(), String> {
        match files::meminfo("MemAvailable") {
            Some(free) if free < MEMORY_SPARE => Err(format!("out of memory: {} is free", mib(free))),
            _ => Ok(()),
        }
    }
}

impl Kept {
    /// The newest kernel version with a vmlinuz.
    fn kver(&self) -> Option<String> {
        let v = self.files.keys().filter_map(|k| k.strip_prefix("usr/lib/modules/")?.strip_suffix("/vmlinuz"));
        v.max_by(|a, b| version(a, b)).map(String::from)
    }

    /// The modules for the live /init, dependencies first, as paths under the kernel's modules folder.
    fn modules(&self, kver: &str) -> Vec<String> {
        let dep = self.files.get(&format!("usr/lib/modules/{kver}/modules.dep"));
        let dep = String::from_utf8_lossy(dep.map_or(&[][..], |d| d));
        let deps: BTreeMap<&str, Vec<&str>> = dep
            .lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(m, d)| (m.trim(), d.split_whitespace().collect()))
            .collect();
        let mut out = vec![];
        fn add<'a>(m: &'a str, deps: &BTreeMap<&'a str, Vec<&'a str>>, out: &mut Vec<String>, depth: u32) {
            if depth > 16 || out.iter().any(|o| o == m) {
                return;
            }
            for d in deps.get(m).into_iter().flatten() {
                add(d, deps, out, depth + 1);
            }
            out.push(m.into());
        }
        for m in deps.keys().filter(|m| MODULES.iter().any(|w| format!("/{m}").contains(w))) {
            add(m, &deps, &mut out, 0);
        }
        out
    }

    /// bootc's kernel arguments: `kargs = [...]` of each kargs.d file that fits this machine.
    fn kargs(&self) -> Vec<String> {
        let mut out = vec![];
        for (k, v) in &self.files {
            if !k.starts_with("usr/lib/bootc/kargs.d/") {
                continue;
            }
            let t = String::from_utf8_lossy(v);
            let arches = strings(&t, "match-architectures");
            if arches.is_empty() || arches.iter().any(|a| a == ARCH.1) {
                out.extend(strings(&t, "kargs"));
            }
        }
        out
    }
}

/// Version order: digits by their number, so 6.10 is newer than 6.9.
fn version(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        let number = |s: &[u8]| {
            let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
            let zeros = s[..n].iter().take_while(|&&c| c == b'0').count();
            (n, zeros)
        };
        let ((n, zn), (m, zm)) = (number(a), number(b));
        if n > 0 && m > 0 {
            let (x, y) = (&a[zn..n], &b[zm..m]);
            match x.len().cmp(&y.len()).then(x.cmp(y)) {
                Ordering::Equal => (a, b) = (&a[n..], &b[m..]),
                o => return o,
            }
            continue;
        }
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (x, y) if x != y => return x.cmp(&y),
            _ => (a, b) = (&a[1..], &b[1..]),
        }
    }
}

/// The strings of the TOML array `key = [...]` in `t`: basic ones with their escapes, literal ones, comments
/// between them.
fn strings(t: &str, key: &str) -> Vec<String> {
    let Some(at) = t.lines().position(|l| l.split('=').next().is_some_and(|k| k.trim() == key)) else {
        return vec![];
    };
    let rest: String = t.lines().skip(at).collect::<Vec<_>>().join("\n");
    let Some(array) = rest.split_once('=').and_then(|(_, v)| v.trim_start().strip_prefix('[')) else { return vec![] };
    let mut c = array.chars();
    let mut out = vec![];
    while let Some(q) = c.next() {
        match q {
            ']' => break,
            '#' => drop(c.by_ref().find(|&x| x == '\n')),
            '"' | '\'' => {
                let mut s = String::new();
                loop {
                    match c.next() {
                        None => return out,
                        Some(x) if x == q => break,
                        Some('\\') if q == '"' => s.extend(c.next().map(|e| match e {
                            'n' => '\n',
                            't' => '\t',
                            e => e,
                        })),
                        Some(x) => s.push(x),
                    }
                }
                out.push(s);
            }
            _ => {}
        }
    }
    out
}

/// A cpio (newc) header and name, padded; an error for a size newc cannot hold.
fn cpio(name: &str, mode: u32, size: u64) -> Result<Vec<u8>, String> {
    let too_big = |_| format!("{name}: more than one initrd file holds");
    let (size, namesize) = (u32::try_from(size).map_err(too_big)?, u32::try_from(name.len() + 1).map_err(too_big)?);
    let f = [0, mode, 0, 0, 1, 0, size, 0, 0, 0, 0, namesize, 0];
    let mut h = String::from("070701");
    for x in f {
        h += &format!("{x:08x}");
    }
    let mut b = h.into_bytes();
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    b.resize(b.len().next_multiple_of(4), 0);
    Ok(b)
}

/// Pulls `r`, builds its initrd (with `login` for the live /init) and asks psboot to boot it: why it did not, None
/// for Esc.
fn boot(r: &str, login: &str) -> Option<String> {
    let mut c = match registry::parse(r) {
        Ok(r) => registry::Client::new(r),
        Err(e) => return Some(e),
    };
    host::busy(&format!("Reading {r}"));
    let layers = match c.layers(&ARCH.0) {
        Ok(l) => l,
        Err(e) => return Some(e),
    };
    let total: u64 = layers.iter().map(|l| l.size).sum();
    let biggest = layers.iter().map(|l| l.size).max().unwrap_or(0);
    let (n, d) = MEMORY_PER_LAYER;
    let need = total / d * n + biggest + MEMORY_SPARE;
    let free = files::meminfo("MemAvailable").unwrap_or(0);
    if need > free {
        return Some(format!("{} of layers needs about {} of memory; {} is free", mib(total), mib(need), mib(free)));
    }
    match build(&mut c, &layers, r, login) {
        Ok(Some((kernel, initrd, options))) => Some(host::boot(r, &kernel, &initrd, &options, "")),
        Ok(None) => None,
        Err(e) => Some(e),
    }
}

/// Labels the image's files from its own SELinux policy, whatever their layers said, as bootc deploys it: the
/// policy, or why there is none to label with.
fn label<O: squashfs::Out>(w: &mut squashfs::Writer<O>, kept: &Kept) -> Result<Option<selinux::Policy>, String> {
    let policy = selinux::policy(&mut |p| kept.files.get(p).cloned())?;
    if let Some(p) = &policy {
        w.relabel(selinux::XATTR, &mut |path, mode| {
            // As setfiles writes it.
            p.labels.lookup(path, selinux::Kind::of(mode)).map(|c| [c.as_bytes(), b"\0"].concat())
        });
    }
    Ok(policy)
}

/// The layer `l`, downloaded to `at`, into the image once it is what its digest names.
fn unpack<O: squashfs::Out>(
    at: &str,
    l: &registry::Layer,
    w: &mut squashfs::Writer<O>,
    gone: &mut layer::Gone,
    kept: &mut Kept,
) -> Result<(), String> {
    if files::digest(at)? != l.digest {
        return Err(format!("{}: the registry sent something else", l.digest));
    }
    let tar = || blob::Tar::new(&l.media, blob::Blob::new(files::open(at)?));
    let later = layer::unpack(&mut tar()?, w, gone, kept)?;
    if !later.is_empty() {
        layer::links(&mut tar()?, w, &later, kept)?;
    }
    Ok(())
}

/// The kernel, initrd and arguments; None for Esc.
fn build(
    c: &mut registry::Client,
    layers: &[registry::Layer],
    r: &str,
    login: &str,
) -> Result<Option<(String, String, String)>, String> {
    let initrd = files::tmp("initrd");
    let head = cpio("root.squashfs", 0o100600, 0)?;
    let mut out = files::File(files::create(&initrd)?);
    squashfs::Out::write_at(&mut out, 0, &head)?;
    let mut w = squashfs::Writer::new(out, head.len() as u64);
    let mut gone = layer::Gone::default();
    let mut kept = Kept::default();
    let n = layers.len();
    for (i, l) in layers.iter().enumerate().rev() {
        let what = format!("Layer {} of {n}, {}", n - i, mib(l.size));
        host::busy(&format!("{r}: {what}, downloading"));
        let at = files::tmp("layer");
        c.get(&format!("blobs/{}", l.digest), &at, l.size, None)?;
        host::busy(&format!("{r}: {what}, unpacking ({} so far)", mib(w.size())));
        unpack(&at, l, &mut w, &mut gone, &mut kept)?;
        files::remove(&at);
    }
    let kver = kept.kver().ok_or("no kernel in /usr/lib/modules")?;
    if kept.files.contains_key("etc/selinux/config") {
        host::busy(&format!("{r}: labelling its files for SELinux"));
    }
    let policy = label(&mut w, &kept);
    let (mut out, size) = w.finish(0)?;
    if size > CPIO_MAX {
        return Err(format!("the image is {}: more than one initrd file holds", mib(size)));
    }
    // The image's size in its cpio header, then the rest of the initrd.
    squashfs::Out::write_at(&mut out, 54, format!("{size:08x}").as_bytes())?;
    let mut end = head.len() as u64 + size;
    let mut add = |out: &mut files::File, name: &str, mode: u32, data: &[u8]| -> Result<(), String> {
        let mut b = cpio(name, mode, data.len() as u64)?;
        b.extend_from_slice(data);
        b.resize(b.len().next_multiple_of(4), 0);
        squashfs::Out::write_at(out, end, &b)?;
        end += b.len() as u64;
        Ok(())
    };
    add(&mut out, "init", 0o100755, &files::read(LIVE, 16 << 20)?)?;
    add(&mut out, "lib", 0o40755, &[])?;
    add(&mut out, "lib/modules", 0o40755, &[])?;
    let modules = kept.modules(&kver);
    for m in &modules {
        let data =
            kept.files.get(&format!("usr/lib/modules/{kver}/{m}")).ok_or_else(|| format!("{m}: not in the image"))?;
        let name = m.rsplit('/').next().unwrap_or(m);
        add(&mut out, &format!("lib/modules/{name}"), 0o100644, data)?;
    }
    let order: String = modules.iter().map(|m| format!("{}\n", m.rsplit('/').next().unwrap_or(m))).collect();
    add(&mut out, "lib/modules/order", 0o100644, order.as_bytes())?;
    if !login.is_empty() {
        add(&mut out, "login", 0o100600, login.as_bytes())?;
    }
    add(&mut out, "TRAILER!!!", 0, &[])?;
    let kernel = files::tmp("vmlinuz");
    files::write(&kernel, &kept.files[&format!("usr/lib/modules/{kver}/vmlinuz")])?;
    let own = String::from_utf8(files::read("/proc/cmdline", 1 << 16)?).unwrap_or_default();
    let consoles = own.split_whitespace().filter(|a| a.starts_with("console="));
    let Some(mode) = login::selinux(&policy) else { return Ok(None) };
    let options: Vec<String> = kept
        .kargs()
        .into_iter()
        .chain(consoles.map(String::from))
        .chain((!mode.is_empty()).then(|| mode.to_string()))
        .collect();
    let Some(options) = host::ask(&format!("Kernel arguments for {r}"), "Esc goes back", &options.join(" ")) else {
        return Ok(None);
    };
    Ok(Some((kernel, initrd, options)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kargs() {
        let t = "match-architectures = [\"x86_64\", \"aarch64\"]\nkargs = [\n  \"a=1\",\n  \"b\"\n]\n";
        assert_eq!(strings(t, "kargs"), ["a=1", "b"]);
        assert_eq!(strings(t, "match-architectures"), ["x86_64", "aarch64"]);
        assert!(strings(t, "x").is_empty());
        let t = "kargs = [\"ip=[2001:db8::1]::[2001:db8::fe]\", # ]\n 'a=\\b', \"q=\\\"x y\\\"\"]\nother = [\"o\"]\n";
        assert_eq!(strings(t, "kargs"), ["ip=[2001:db8::1]::[2001:db8::fe]", "a=\\b", "q=\"x y\""]);
        assert!(
            strings("kargs = [\"a\", \"unfinished", "kargs") == ["a"]
                && strings("kargs = 1\nother = [\"o\"]", "kargs").is_empty()
        );
        let mut k = Kept::default();
        k.files.insert("usr/lib/modules/6.1/vmlinuz".into(), vec![]);
        k.files.insert("usr/lib/modules/6.9/vmlinuz".into(), vec![]);
        assert_eq!(k.kver().unwrap(), "6.9");
        k.files.insert("usr/lib/modules/6.10/vmlinuz".into(), vec![]);
        assert_eq!(k.kver().unwrap(), "6.10");
        k.files.remove("usr/lib/modules/6.10/vmlinuz");
        for (older, newer) in [("6.9.12-200.fc40", "6.10.3-100.fc40"), ("6.9.4-9.x", "6.9.4-10.x"), ("6.9", "6.9.1")] {
            assert_eq!(version(older, newer), Ordering::Less, "{older} {newer}");
            assert_eq!(version(newer, older), Ordering::Greater, "{older} {newer}");
        }
        assert_eq!(version("6.09", "6.9"), Ordering::Equal);
        let dep = "kernel/fs/squashfs/squashfs.ko.xz: kernel/lib/lz4/lz4_decompress.ko.xz\nkernel/lib/lz4/lz4_decompress.ko.xz:\nkernel/fs/overlayfs/overlay.ko.xz:\nkernel/fs/ext4/ext4.ko.xz: kernel/fs/jbd2/jbd2.ko.xz\n";
        k.files.insert("usr/lib/modules/6.9/modules.dep".into(), dep.into());
        assert_eq!(
            k.modules("6.9"),
            [
                "kernel/fs/overlayfs/overlay.ko.xz",
                "kernel/lib/lz4/lz4_decompress.ko.xz",
                "kernel/fs/squashfs/squashfs.ko.xz"
            ]
        );
        use layer::Keep;
        assert!(k.wants("usr/lib/modules/6.9/kernel/fs/squashfs/squashfs.ko.xz"));
        assert!(!k.wants("usr/lib/modules/6.9/kernel/fs/ext4/ext4.ko.xz"));
        assert!(k.wants("usr/lib/bootc/kargs.d/10-a.toml"));
    }

    #[test]
    fn images() {
        assert_eq!(image("quay.io/fedora/fedora-bootc:42"), Some("quay.io/fedora/fedora-bootc:42"));
        assert_eq!(image("docker://alpine"), Some("alpine"));
        assert_eq!(image("ftp://a/b"), None);
        assert_eq!(image("a b"), None);
        remember("quay.io/a/b:1");
        assert_eq!(last(), "quay.io/a/b:1");
    }

    #[test]
    fn cpio_header() {
        let h = cpio("init", 0o100755, 5).unwrap();
        assert_eq!(&h[..6], b"070701");
        assert_eq!(&h[54..62], b"00000005");
        assert_eq!(h.len() % 4, 0);
        assert!(cpio("big", 0o100644, CPIO_MAX + 1).is_err());
    }

    /// A layer that is not what its digest names puts nothing in the image.
    #[test]
    fn layer_checked_first() {
        let dir = std::env::temp_dir().join(format!("psboot-digest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tar = dir.join("layer.tar");
        let k = "usr/lib/modules/6.9/vmlinuz";
        let sh = format!("mkdir -p {k}; rmdir {k}; echo k > {k}; tar -cf layer.tar usr");
        assert!(std::process::Command::new("sh").args(["-ec", &sh]).current_dir(&dir).status().unwrap().success());
        let tar = tar.to_str().unwrap();
        let mut l = registry::Layer { digest: files::digest(tar).unwrap(), size: 0, media: "tar".into() };
        let unpacked = |l: &registry::Layer| {
            let (mut w, mut kept) = (squashfs::Writer::new(vec![], 0), Kept::default());
            let r = unpack(tar, l, &mut w, &mut layer::Gone::default(), &mut kept);
            (r.is_ok(), w.find(k).is_some(), kept.files.len())
        };
        assert_eq!(unpacked(&l), (true, true, 1));
        l.digest = format!("sha256:{}", "0".repeat(64));
        assert_eq!(unpacked(&l), (false, false, 0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A layer's files labelled in the squashfs from the image's file_contexts, over the labels the layer had.
    #[test]
    fn selinux_labels() {
        let dir = std::env::temp_dir().join(format!("psboot-selinux-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sh = |s: &str| {
            let r = std::process::Command::new("sh").arg("-ec").arg(s).current_dir(&dir).output().unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        };
        sh("f=l/etc/selinux/targeted/contexts/files; mkdir -p $f l/usr/bin l/sysroot/ostree/repo/objects/aa
            printf 'SELINUX=enforcing\nSELINUXTYPE=targeted\n' > l/etc/selinux/config
            printf '%s\n' '/.* system_u:object_r:default_t:s0' '/ -d system_u:object_r:root_t:s0' \
                '/usr/bin(/.*)? system_u:object_r:bin_t:s0' '/usr/bin/sh -l system_u:object_r:sh_link_t:s0' \
                '/etc(/.*)? system_u:object_r:etc_t:s0' '/keep <<none>>' > $f/file_contexts
            # As an ostree layer has it: the file in the repository, its real path a hard link to it.
            o=l/sysroot/ostree/repo/objects/aa/bb.file; echo x > $o; ln $o l/usr/bin/tool
            ln -s tool l/usr/bin/sh; echo k > l/keep
            tar --format=pax --sort=name --pax-option='SCHILY.xattr.security.selinux:=system_u:object_r:layer_t:s0' \
                -C l -cf layer.tar .");
        let mut w = squashfs::Writer::new(vec![], 0);
        let mut kept = Kept::default();
        let open = || blob::Blob::new(files::open(dir.join("layer.tar").to_str().unwrap()).unwrap());
        let mut tar = blob::Tar::new("tar", open()).unwrap();
        layer::unpack(&mut tar, &mut w, &mut layer::Gone::default(), &mut kept).unwrap();
        let p = label(&mut w, &kept).unwrap().unwrap();
        assert_eq!((p.mode.as_str(), p.name.as_str()), ("enforcing", "targeted"));
        let (out, size) = w.finish(0).unwrap();
        std::fs::write(dir.join("img"), &out[..size as usize]).unwrap();
        let x = dir.join("x");
        let r = std::process::Command::new("unsquashfs").arg("-d").arg(&x).arg(dir.join("img")).output().unwrap();
        let root = std::fs::read_to_string("/proc/self/status").unwrap().lines().any(|l| l.starts_with("Uid:\t0\t"));
        if !r.status.success() && !root {
            // Writing security.* xattrs takes CAP_SYS_ADMIN.
            eprintln!("selinux_labels: not checked, not root");
            return;
        }
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let get = |p: &str| {
            let mut b = [0u8; 256];
            let n = rustix::fs::lgetxattr(x.join(p).to_str().unwrap(), "security.selinux", &mut b).unwrap();
            String::from_utf8(b[..n].to_vec()).unwrap()
        };
        assert_eq!(get(""), "system_u:object_r:root_t:s0\0");
        assert_eq!(get("etc/selinux/config"), "system_u:object_r:etc_t:s0\0");
        assert_eq!(get("usr/bin/tool"), "system_u:object_r:bin_t:s0\0");
        assert_eq!(get("sysroot/ostree/repo/objects/aa/bb.file"), "system_u:object_r:bin_t:s0\0");
        assert_eq!(get("usr/bin/sh"), "system_u:object_r:sh_link_t:s0\0");
        assert_eq!(get("sysroot"), "system_u:object_r:default_t:s0\0");
        assert_eq!(get("keep"), "system_u:object_r:layer_t:s0");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
