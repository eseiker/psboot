//! What the loader put into the initramfs, kept in the deployment's /var:
//! Linux cannot read /data. The Viola GPU firmware goes on to amdgpu too.
use crate::disk::remount_rw;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const VIOLA: [&str; 8] = ["ce", "me", "mec", "mec2", "pfp", "rlc", "sdma", "sdma1"];
const IW620: &str = "nxp/pcieuartiw620_combo_v1.bin";

fn copy(from: &Path, to: &Path, mode: u32) -> io::Result<()> {
    fs::create_dir_all(to.parent().unwrap())?;
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(to)?;
    io::copy(&mut File::open(from)?, &mut out)?;
    out.set_permissions(fs::Permissions::from_mode(mode))
}

fn same(a: &Path, b: &Path) -> bool {
    matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

pub fn keep(var: Option<&Path>, what: &str, from: &Path, to: &str, mode: u32) {
    let ok = var.is_some_and(|v| remount_rw() && copy(from, &v.join(to), mode).is_ok());
    log!(
        "{} {what} in /var",
        if ok { "kept" } else { "could not keep" }
    );
}

fn is_pro() -> bool {
    let dir = std::env::var("PS5BOOT_PCI").unwrap_or_else(|_| "/sys/bus/pci/devices".into());
    let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    fs::read_dir(dir).into_iter().flatten().flatten().any(|d| {
        read(d.path().join("vendor")) == "0x1002"
            && matches!(read(d.path().join("device")).as_str(), "0x13da" | "0x13dc")
    })
}

fn has_viola(dir: &Path, like: Option<&Path>) -> bool {
    VIOLA.iter().all(|n| {
        let f = dir.join(format!("viola_{n}.bin"));
        f.metadata().is_ok_and(|m| m.len() > 0)
            && like.is_none_or(|l| same(&f, &l.join(format!("viola_{n}.bin"))))
    })
}

fn viola_initrd(fw: &Path, initrd: &Path, out: &Path) -> io::Result<()> {
    let mut items = vec![];
    for d in [
        "usr",
        "usr/lib",
        "usr/lib/firmware",
        "usr/lib/firmware/amdgpu",
    ] {
        items.push((
            cpio::newc::Builder::new(d).mode(0o040755),
            io::Cursor::new(vec![]),
        ));
    }
    for n in VIOLA {
        let name = format!("viola_{n}.bin");
        let b = cpio::newc::Builder::new(&format!("usr/lib/firmware/amdgpu/{name}")).mode(0o100644);
        items.push((b, io::Cursor::new(fs::read(fw.join(name))?)));
    }
    let mut f = cpio::write_cpio(items.into_iter(), File::create(out)?)?;
    let len = f.metadata()?.len() as usize;
    f.write_all(&vec![0; (512 - len % 512) % 512])?;
    io::copy(&mut File::open(initrd)?, &mut f)?;
    Ok(())
}

/// On a PS5 Pro, the initrd with the Viola GPU firmware in front: amdgpu loads it
/// from the initramfs. /var keeps a copy for warm reboots.
pub fn viola(var: Option<&Path>, initrd: &Path) -> Option<PathBuf> {
    if !is_pro() {
        return None;
    }
    let fw = Path::new("/lib/firmware/amdgpu");
    let kept = var.map(|v| v.join("lib/ps5-bootc/firmware/amdgpu"));
    let src = if has_viola(fw, None) {
        if let Some(k) = kept.as_ref().filter(|k| !has_viola(k, Some(fw))) {
            let ok = remount_rw()
                && VIOLA.iter().all(|n| {
                    copy(
                        &fw.join(format!("viola_{n}.bin")),
                        &k.join(format!("viola_{n}.bin")),
                        0o644,
                    )
                    .is_ok()
                });
            log!(
                "{} the Viola GPU firmware in /var",
                if ok { "kept" } else { "could not keep" }
            );
        }
        Some(fw.to_path_buf())
    } else {
        kept.filter(|k| has_viola(k, None))
    };
    let Some(fw) = src else {
        log!("PS5 Pro without the Viola GPU firmware; amdgpu uses the Cyan Skillfish one");
        return None;
    };
    match viola_initrd(&fw, initrd, Path::new("/initrd.img")) {
        Ok(()) => {
            log!("passing the Viola GPU firmware to amdgpu");
            Some("/initrd.img".into())
        }
        Err(e) => {
            log!("could not pass the Viola GPU firmware to amdgpu: {e}");
            None
        }
    }
}

pub fn keep_wifi(var: Option<&Path>) {
    let iw = Path::new("/lib/firmware").join(IW620);
    let to = format!("lib/ps5-bootc/firmware/{IW620}");
    if iw.metadata().is_ok_and(|m| m.len() > 0) && var.is_some_and(|v| !same(&iw, &v.join(&to))) {
        keep(var, "the Wi-Fi firmware", &iw, &to, 0o644);
    }
}
