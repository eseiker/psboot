//! Makes psboot's images from a kernel and its modules (build/kernel.sh's, or a distribution's):
//! `psboot-<arch>.initrd` (psboot, busybox, the base drivers), a plugin
//! `psboot-<arch>-<feature>.psb` (a cpio archive, zstd) for each feature
//! that is not in it, `psboot-<arch>.linux` and the UKI `psboot-<arch>.efi`. The base
//! initramfs' modules.dep and modules.alias name every plugin's modules too,
//! so psboot loads them once a plugin is unpacked.
//!
//! Usage: psboot-build <psboot, static> <tree with (usr/)lib/modules/<kver>> <out> [<kernel arguments>]
//! ARCH=x86_64|aarch64 (default: this machine's); BUSYBOX=<static busybox>; WITH=<features in the
//! initramfs, comma-separated>; NAME=<the initrd's and UKI's name, psboot-<arch> by default>; FIRMWARE=1: the features' firmware from the tree's (usr/)lib/firmware,
//! else psboot reads it from the disk; UKIFY_ARGS: more ukify arguments (signing); STUB=<stub/'s psboot-stub.efi> for the UKI
//! in place of systemd-stub (it takes the initrd a loader gives too), without ukify unless signing; WPA_SUPPLICANT=<static
//! wpa_supplicant> (build/hostap.sh) for the wifi plugin; UBOOT_SHIM=<uboot-shim> (uefi/build.sh) for the uefi one;
//! PSBOOT_FILES=<libpsboot_files.so> for the files one, PSBOOT_HTTPS=<libpsboot_https.so> for the https one. With
//! UKIFY_ARGS' --secureboot-private-key the plugins are signed with it: under Secure Boot psboot takes programs only
//! from signed ones.
//! psboot-build sign <key.pem> <plugin.psb>...: signs plugins, with a key in db or the MOK list.
//! psboot-build kernel <vmlinuz> <out>: arm64's plain Image, which U-Boot's booti and QEMU's -kernel take.
use psboot_core::cpio::{self, Entry};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

type Result<T = ()> = std::result::Result<T, String>;
/// Path, mode, bytes.
type Files = Vec<(String, u32, Vec<u8>)>;

/// A feature's modules: directories or files under kernel/, and
/// the ones it loads whatever the devices.
struct Set {
    name: &'static str,
    dirs: &'static [&'static str],
    always: &'static [&'static str],
    /// Programs: the variable naming the file, and where it goes.
    bins: &'static [(&'static str, &'static str)],
    /// Files that come with psboot: where they go, and their bytes.
    files: &'static [(&'static str, &'static [u8])],
}

const BASE: &[&str] = &[
    "drivers/ata",
    "drivers/block",
    "drivers/hid",
    "drivers/input/keyboard",
    "drivers/input/serio",
    "drivers/md",
    "drivers/mmc",
    "drivers/nvme",
    "drivers/pci/controller",
    "drivers/thunderbolt",
    "drivers/usb/host",
    "drivers/usb/storage",
    "drivers/virtio",
    "fs/btrfs",
    "fs/efivarfs",
    "fs/ext4",
    "fs/fat",
    "fs/nls",
    "fs/xfs",
    "crypto",
];
// Laptop touchpads: PS/2 and I2C HID behind the SoC's I2C.
const BASE_X86: &[&str] = &["arch/x86/crypto", "drivers/i2c/busses", "drivers/input/mouse"];
// Boards: their USB, PHYs, clocks, power and buses.
const BASE_ARM: &[&str] = &[
    "arch/arm64/crypto",
    "drivers/clk",
    "drivers/gpio",
    "drivers/i2c",
    "drivers/mfd",
    "drivers/phy",
    "drivers/pinctrl",
    "drivers/power",
    "drivers/regulator",
    "drivers/reset",
    "drivers/soc",
    "drivers/usb/chipidea",
    "drivers/usb/dwc2",
    "drivers/usb/dwc3",
    "drivers/usb/musb",
    "drivers/usb/phy",
];
const FEATURES: &[Set] = &[
    Set { name: "bt", dirs: &["drivers/bluetooth", "net/bluetooth"], always: &["hidp"], bins: &[], files: &[] },
    // Game pads: their drivers, which load when the kernel finds one, and the profiles that name their buttons.
    Set {
        name: "pad",
        dirs: &[
            "drivers/hid/hid-nintendo",
            "drivers/hid/hid-playstation",
            "drivers/hid/hid-sony",
            "drivers/input/joystick",
        ],
        always: &[],
        bins: &[],
        files: &[
            ("usr/share/psboot/pads/nintendo", include_bytes!("pads/nintendo")),
            ("usr/share/psboot/pads/other", include_bytes!("pads/other")),
            ("usr/share/psboot/pads/playstation", include_bytes!("pads/playstation")),
            ("usr/share/psboot/pads/xbox", include_bytes!("pads/xbox")),
        ],
    },
    // Wired: the common PC and board adapters, USB ones and VMs'; all of drivers/net/ethernet is 15 MB.
    Set {
        name: "net",
        dirs: &[
            "drivers/net/ethernet/aquantia",
            "drivers/net/ethernet/broadcom/genet",
            "drivers/net/ethernet/broadcom/tg3",
            "drivers/net/ethernet/cadence",
            "drivers/net/ethernet/freescale/fec",
            "drivers/net/ethernet/intel/e1000",
            "drivers/net/ethernet/intel/e1000e",
            "drivers/net/ethernet/intel/igb",
            "drivers/net/ethernet/intel/igc",
            "drivers/net/ethernet/realtek",
            "drivers/net/ethernet/stmicro",
            "drivers/net/usb",
            "drivers/net/virtio_net",
            "net/packet",
        ],
        always: &["af_packet"],
        bins: &[],
        files: &[],
    },
    // Wi-Fi: the common PC, USB and board chips' drivers, and wpa_supplicant.
    Set {
        name: "wifi",
        dirs: &[
            "drivers/net/wireless/ath/ath9k",
            "drivers/net/wireless/ath/ath10k",
            "drivers/net/wireless/ath/ath11k",
            "drivers/net/wireless/broadcom/brcm80211",
            "drivers/net/wireless/intel/iwlwifi",
            "drivers/net/wireless/mediatek/mt76",
            "drivers/net/wireless/realtek/rtl8xxxu",
            "drivers/net/wireless/realtek/rtw88",
            "drivers/net/wireless/realtek/rtw89",
            "drivers/net/wireless/virtual/mac80211_hwsim",
            "net/mac80211",
            "net/wireless",
        ],
        always: &[],
        bins: &[("WPA_SUPPLICANT", "usr/sbin/wpa_supplicant")],
        files: &[],
    },
    // The file browser in the Advanced menu: a plugin (crates/psboot-files).
    Set {
        name: "files",
        dirs: &[],
        always: &[],
        bins: &[("PSBOOT_FILES", "usr/lib/psboot/plugins/files.so")],
        files: &[],
    },
    // https:// for network boot: a plugin (plugins/https).
    Set {
        name: "https",
        dirs: &[],
        always: &[],
        bins: &[("PSBOOT_HTTPS", "usr/lib/psboot/plugins/https.so")],
        files: &[],
    },
    // UEFI for kernels started without it: U-Boot behind a bzImage header (uefi/build.sh).
    Set {
        name: "uefi",
        dirs: &[],
        always: &[],
        bins: &[("UBOOT_SHIM", "usr/lib/psboot/uboot-shim")],
        files: &[("usr/lib/psboot/efivars", include_bytes!("efivars.sh"))],
    },
];

/// Base modules by name: SCSI's own (not its many host drivers) and the
/// firmware's framebuffer for the menu.
fn base_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    let scsi = path.strip_prefix("kernel/drivers/scsi/").is_some_and(|r| !r.contains('/'));
    let fb = path.starts_with("kernel/drivers/gpu/drm/")
        && ["efidrm.", "simpledrm.", "vesadrm.", "ofdrm."].iter().any(|p| name.starts_with(p));
    scsi || fb
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["kernel", vmlinuz, out] => plain(Path::new(vmlinuz), Path::new(out)),
        ["bios", disk, shim] => bios(disk, shim, ""),
        ["bios", disk, shim, cmdline] => bios(disk, shim, cmdline),
        ["sign", key, ref files @ ..] if !files.is_empty() => files.iter().try_for_each(|f| sign(key, Path::new(f))),
        [psboot, tree, out] => build(psboot, tree, out, ""),
        [psboot, tree, out, cmdline] => build(psboot, tree, out, cmdline),
        _ => Err("usage: psboot-build <psboot> <tree> <out> [<kernel arguments>] | kernel <vmlinuz> <out> | bios <disk> <uboot-shim> [<kernel arguments>] | sign <key.pem> <plugin.psb>...".into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("psboot-build: {e}");
            ExitCode::FAILURE
        }
    }
}

fn copy(from: &Path, to: &Path) -> Result {
    fs::copy(from, to).map(|_| ()).map_err(|e| format!("{}: {e}", to.display()))
}

fn run(c: &mut Command) -> Result {
    let s = c.status().map_err(|e| format!("{c:?}: {e}"))?;
    if s.success() { Ok(()) } else { Err(format!("{c:?}: {s}")) }
}

/// A new directory under the temporary one, this user's alone: no one else can have made it or guessed its name.
fn scratch() -> Result<PathBuf> {
    let mut r = [0u8; 8];
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut r)).map_err(|e| format!("/dev/urandom: {e}"))?;
    let dir = std::env::temp_dir().join(format!("psboot-build-{:016x}", u64::from_ne_bytes(r)));
    fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// arm64's Image at `to`: unpacked from Image.gz or an EFI zboot image; other kernels as they are.
fn plain(vmlinuz: &Path, to: &Path) -> Result {
    let dir = scratch()?;
    let r = psboot_core::image::plain(vmlinuz, &dir)
        .map_err(|e| format!("{}: {e}", vmlinuz.display()))
        .and_then(|k| copy(&k, to));
    let _ = fs::remove_dir_all(&dir);
    r
}

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

fn build(psboot: &str, tree: &str, out: &str, cmdline: &str) -> Result {
    let arch = Some(env("ARCH")).filter(|a| !a.is_empty()).unwrap_or_else(|| std::env::consts::ARCH.into());
    let (base_arch, efi) = match arch.as_str() {
        "x86_64" => (BASE_X86, "x64"),
        "aarch64" => (BASE_ARM, "aa64"),
        a => return Err(format!("no {a}")),
    };
    let tree = Path::new(tree);
    let mods_root = ["usr/lib/modules", "lib/modules"]
        .iter()
        .map(|d| tree.join(d))
        .find(|d| d.is_dir())
        .ok_or("no (usr/)lib/modules in the tree")?;
    let kdir = fs::read_dir(&mods_root).map_err(|e| e.to_string())?.flatten().next().ok_or("no kernel")?.path();
    let kver = kdir.file_name().unwrap().to_string_lossy().into_owned();
    let out = Path::new(out);
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let with: Vec<String> = env("WITH").split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    if let Some(w) = with.iter().find(|w| !FEATURES.iter().any(|f| f.name == *w)) {
        return Err(format!("no feature {w}"));
    }

    if !kdir.join("modules.dep").exists() {
        run(Command::new("depmod").arg("-b").arg(mods_root.parent().unwrap().parent().unwrap()).arg(&kver))?;
    }
    let dep = fs::read_to_string(kdir.join("modules.dep")).map_err(|e| e.to_string())?;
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
    let under = |dirs: &[&str], m: &str| {
        dirs.iter().any(|d| m.starts_with(&format!("kernel/{d}/")) || m.starts_with(&format!("kernel/{d}.ko")))
    };
    // A plugin's own are not the base's, though in one of its directories.
    let plugins = |m: &str| FEATURES.iter().any(|s| under(s.dirs, m));
    let base = closure(&|m| (under(BASE, m) || under(base_arch, m) || base_file(m)) && !plugins(m));

    let w = scratch()?;
    let m = w.join("lib/modules").join(&kver);
    // Each file of the image: in the base, or in a plugin.
    let mut files: BTreeMap<PathBuf, Option<&str>> = BTreeMap::new();
    let mut add = |rel: &str, what: Option<&'static str>, b: &[u8]| -> Result {
        let p = w.join(rel);
        fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&p, b).map_err(|e| format!("{}: {e}", p.display()))?;
        files.insert(p, what);
        Ok(())
    };
    let firmware = env("FIRMWARE") == "1";
    let fw_dir = ["usr/lib/firmware", "lib/firmware"].iter().map(|d| tree.join(d)).find(|d| d.is_dir());
    let mut sizes = vec![];
    for set in [None].into_iter().chain(FEATURES.iter().map(Some)) {
        let (mods, what) = match set {
            None => (base.clone(), None),
            Some(s) => {
                let mut c = closure(&|m| under(s.dirs, m));
                c.retain(|m| !base.contains(m));
                (c, Some(s.name))
            }
        };
        let mut wanted_fw = BTreeSet::new();
        for rel in &mods {
            let ko = unpack(&kdir.join(rel))?;
            let name = rel.trim_end_matches(".zst").trim_end_matches(".xz").trim_end_matches(".gz");
            add(&format!("lib/modules/{kver}/{name}"), what, &ko)?;
            wanted_fw.extend(firmware_names(&ko));
        }
        if let (Some(s), true, Some(fw)) = (set, firmware, &fw_dir) {
            for f in &wanted_fw {
                for ext in ["", ".zst", ".xz"] {
                    if let Ok(b) = fs::read(fw.join(format!("{f}{ext}"))) {
                        add(&format!("lib/firmware/{f}{ext}"), Some(s.name), &b)?;
                        break;
                    }
                }
            }
        }
        // One that is only a program, without it.
        if let Some(s) = set.filter(|s| s.dirs.is_empty() && s.bins.iter().all(|(v, _)| env(v).is_empty())) {
            eprintln!("{}: no {}, no plugin", s.name, s.bins.iter().map(|b| b.0).collect::<Vec<_>>().join(", "));
            continue;
        }
        if let Some(s) = set {
            add(&format!("etc/psboot/features/{}", s.name), Some(s.name), (s.always.join("\n") + "\n").as_bytes())?;
            for (var, to) in s.bins {
                match env(var) {
                    f if f.is_empty() => eprintln!("{}: no {var}, no {to}", s.name),
                    f => add(to, Some(s.name), &fs::read(&f).map_err(|e| format!("{f}: {e}"))?)?,
                }
            }
            for (to, b) in s.files {
                add(to, Some(s.name), b)?;
            }
        }
        sizes.push((what.unwrap_or("base"), mods.len()));
    }
    for f in ["modules.builtin", "modules.builtin.modinfo", "modules.order"] {
        if let Ok(b) = fs::read(kdir.join(f)) {
            add(&format!("lib/modules/{kver}/{f}"), None, &b)?;
        }
    }
    run(Command::new("depmod").arg("-b").arg(&w).arg(&kver))?;
    for e in fs::read_dir(&m).map_err(|e| e.to_string())?.flatten() {
        if e.file_name().to_string_lossy().starts_with("modules.") {
            files.insert(e.path(), None);
        }
    }

    // The base: busybox, psboot, init, the base's modules and every module's index.
    let busybox = Some(env("BUSYBOX")).filter(|b| !b.is_empty()).or_else(|| {
        std::env::split_paths(&env("PATH"))
            .map(|d| d.join("busybox"))
            .find(|p| p.exists())
            .map(|p| p.display().to_string())
    });
    let busybox = busybox.ok_or("no busybox")?;
    let read = |p: &str| fs::read(p).map_err(|e| format!("{p}: {e}"));
    let (bb, ps) = (read(&busybox)?, read(psboot)?);
    let mut entries: Files = ["bin", "dev", "proc", "sys", "mnt", "tmp", "lib", "lib/modules"]
        .iter()
        .map(|d| (d.to_string(), cpio::DIR | 0o755, vec![]))
        .collect();
    entries.push(("sbin".into(), cpio::LINK | 0o777, b"bin".to_vec()));
    entries.push(("bin/busybox".into(), cpio::FILE | 0o755, bb));
    entries.push(("bin/psboot".into(), cpio::FILE | 0o755, ps));
    entries.push(("init".into(), cpio::FILE | 0o755, INIT.as_bytes().to_vec()));
    let mut plugins: BTreeMap<&str, Files> = BTreeMap::new();
    for (p, what) in &files {
        let rel = p.strip_prefix(&w).unwrap().to_string_lossy().into_owned();
        let b = fs::read(p).map_err(|e| e.to_string())?;
        let mut dirs = vec![];
        let mut d = Path::new(&rel).parent();
        while let Some(x) = d.filter(|x| !x.as_os_str().is_empty()) {
            dirs.push((x.to_string_lossy().into_owned(), cpio::DIR | 0o755, vec![]));
            d = x.parent();
        }
        let list = match what {
            Some(f) if !with.iter().any(|x| x == f) => plugins.entry(f).or_default(),
            _ => &mut entries,
        };
        for x in dirs.into_iter().rev() {
            if !list.iter().any(|e| e.0 == x.0) {
                list.push(x);
            }
        }
        let mode = if rel.starts_with("usr/sbin/") { 0o755 } else { 0o644 };
        list.push((rel, cpio::FILE | mode, b));
    }
    let pack = |list: &Files, to: &Path| -> Result {
        let c = cpio::write(list.iter().map(|(n, m, b)| Entry::new(n, *m, b)));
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
    };
    let name = Some(env("NAME")).filter(|n| !n.is_empty()).unwrap_or(format!("psboot-{arch}"));
    let initrd = out.join(format!("{name}.initrd"));
    pack(&entries, &initrd)?;
    // Signed with the UKI's key, Secure Boot lets them bring programs.
    let ukify_args = env("UKIFY_ARGS");
    let key = ukify_args.split_whitespace().scan(false, |next, a| {
        let k = if *next { Some(a) } else { a.strip_prefix("--secureboot-private-key=") };
        *next = a == "--secureboot-private-key";
        Some(k)
    });
    let key = key.flatten().next();
    for (f, list) in &plugins {
        let to = out.join(format!("psboot-{arch}-{f}.psb"));
        pack(list, &to)?;
        key.map_or(Ok(()), |k| sign(k, &to))?;
    }
    for (what, n) in sizes {
        println!("{what}: {n} modules{}", if with.iter().any(|w| w == what) { ", in the initramfs" } else { "" });
    }
    let _ = fs::remove_dir_all(&w);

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
    let pe = if &head[4..8] == b"zimg" { vmlinuz } else { linux };
    // Under Secure Boot, the stub ignores load options when the UKI has a command line; a signed one needs its own,
    // locked down: psboot's kernel has no distribution's patch that does it under Secure Boot.
    let cmdline = match (ukify_args.contains("--secureboot-"), cmdline) {
        (false, c) => c.to_string(),
        (true, "") => "psboot.menu=8 lockdown=integrity".into(),
        (true, c) => format!("{c} lockdown=integrity"),
    };
    let cmdline = cmdline.as_str();
    let osrel = format!("ID=psboot\nNAME=psboot\nPRETTY_NAME=\"psboot ({kver})\"\n");
    let (stub, uki) = (env("STUB"), out.join(format!("{name}.efi")));
    if !stub.is_empty() && ukify_args.is_empty() {
        let read = |p: &Path| fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
        let (linux, initrd) = (read(&pe)?, read(&initrd)?);
        let mut parts = vec![(".osrel", osrel.as_bytes())];
        if !cmdline.is_empty() {
            parts.push((".cmdline", cmdline.as_bytes()));
        }
        parts.extend([(".initrd", &initrd[..]), (".linux", &linux[..])]);
        let b = psboot_core::uki::build(&read(Path::new(&stub))?, &parts).map_err(|e| format!("{stub}: {e}"))?;
        return fs::write(&uki, b).map_err(|e| format!("{}: {e}", uki.display()));
    }
    let mut u = Command::new("ukify");
    u.args(["build", "--efi-arch", efi, "--linux"]).arg(&pe).arg("--initrd").arg(&initrd);
    if !stub.is_empty() {
        u.args(["--stub", &stub]);
    }
    if !cmdline.is_empty() {
        u.args(["--cmdline", cmdline]);
    }
    // A kernel signed on its own would start without the UKI's command line, not locked down.
    u.arg("--os-release").arg(osrel).arg("--no-sign-kernel");
    u.args(ukify_args.split_whitespace()).arg("--output").arg(uki);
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
    c.stdin.take().unwrap().write_all(data).map_err(|e| e.to_string())?;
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
    let b = fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or_default();
    if ext == "ko" {
        return Ok(b);
    }
    let tool = match ext {
        "zst" => "zstd",
        "xz" => "xz",
        "gz" => "gzip",
        _ => return Err(format!("{}: unknown compression", p.display())),
    };
    let o = Command::new(tool).args(["-d", "-c"]).arg(p).output().map_err(|e| format!("{tool}: {e}"))?;
    if !o.status.success() {
        return Err(format!("{tool} -d {}: {}", p.display(), o.status));
    }
    Ok(o.stdout)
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
export PATH=/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
exec </dev/console >/dev/console 2>&1
# Leaving the shell goes back to the menu.
while :; do
    psboot
    echo "psboot: dropping to a shell; exit goes back to the menu"
    setsid cttyhack sh
    killall wpa_supplicant 2>/dev/null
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads() {
        let pad = FEATURES.iter().find(|s| s.name == "pad").unwrap();
        for (to, b) in pad.files {
            assert!(psboot_ui::pad::add(std::str::from_utf8(b).unwrap()), "{to}");
        }
    }

    #[test]
    fn modinfo() {
        assert_eq!(firmware_names(b"\0license=GPL\0firmware=rtl_bt/a.bin\0firmware=b\0x"), ["rtl_bt/a.bin", "b"]);
        assert!(base_file("kernel/drivers/scsi/sd_mod.ko.xz"));
        assert!(!base_file("kernel/drivers/scsi/qla2xxx/qla2xxx.ko.xz"));
        assert!(base_file("kernel/drivers/gpu/drm/tiny/simpledrm.ko.zst"));
        assert!(!base_file("kernel/drivers/gpu/drm/amd/amdgpu/amdgpu.ko.zst"));
    }

    #[test]
    fn scratch_is_private() {
        let (a, b) = (scratch().unwrap(), scratch().unwrap());
        assert_ne!(a, b);
        assert_eq!(fs::metadata(&a).unwrap().permissions().mode() & 0o7777, 0o700);
        [a, b].iter().for_each(|d| fs::remove_dir_all(d).unwrap());
    }
}
